//! The Start panel: the view that opens above the left island when its logo (or its search field) is clicked. 642 x 720 logical px at
//! most (never taller than the room above the island), on HyperGlass (`panel.rs` opens, places and closes it; this is what is inside).
//! The numbers and the decisions are `rf_win::dock::startpage`; the drawing of the pages is `start_home.rs`.
//!
//! * Top: a search field (a pill) with the keyboard in it. Typing is the search from either page. (While the left island's glass has
//!   grown into the panel the field stands in the island's row at the bottom of the glass, exactly where the island's own field is, and
//!   the top holds a header with the account, the gear and the power button instead: `start_row.rs`, `grow_head.rs`.)
//! * Two pages, and the panel always opens on the first. HOME: "Sabitlenenler" (the user's pinned apps, six columns of tiles, three
//!   rows, more of them on pages with dots at the grid's right edge; right click any app to pin or unpin it) with a "Tümü" button, and
//!   "Önerilenler" (the documents opened most recently, two columns; the setting `dock_start_recommended`). ALL APPS ("Tümü" opens it,
//!   "Geri" and Escape and Backspace on an empty search lead back): "Tüm uygulamalar", every installed app in the alphabet of the
//!   user's language with letter headers, in the app's virtual list: only the rows in view are built and only they ask for an icon.
//! * With a query: the result list of the quick search (`quick_search::search_local`, and the files the running rustyfiles answers
//!   over a pipe: `search_pipe`). Local rows appear within a frame of the keystroke; the files arrive after them without moving the row
//!   the user is on (`search.rs`).
//! * Bottom: the user's account picture and name, the gear (Windows' Settings) and the power button (Kilitle, Uyku, Oturumu kapat,
//!   Yeniden başlat, Bilgisayarı kapat; the last two ask "Emin misiniz?" first, in the panel). (In the grown panel they are the header.)
//!
//! Keyboard: typing goes to the field wherever the pointer was last clicked; the arrows move through the grid, the recommended entries
//! and the list (or the results), Page Up and Page Down turn the grid's pages, Tab goes field, Tümü (Geri), gear, power; Enter starts
//! the one under the cursor, Ctrl+Enter shows it in its folder in rustyfiles, Escape steps back (query, all apps, then the panel).
//! With the field in the island's row under the content the way to the content is Up and the way back Down, and Tab follows the order on
//! the screen (`rf_win::dock::startkeys`). The result list reads top down with the best match first, selected and marked "Enter".
//!
//! Beside the result list stands the DETAIL PANE of the selected result (`start_pane.rs`): what it is, what can be done with it, an
//! app's jump list. Tab leads into it, and Ctrl+Shift+Enter starts the selected app as administrator.
//!
//! Menus (right click on an app, the power button) are drawn inside this window: a separate menu window would take the activation and
//! the panel would close under it.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::future::{Either, select};
use rf_ui::input::{InputEvent, InputState};
use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};
use rf_win::apps::App as AppEntry;
use rf_win::dock::IconSource;
use rf_win::dock::panel::{self as geo, CloseCause, PanelId};
use rf_win::dock::power::{self, Action as PowerAction, Menu as PowerMenu, Step as PowerStep};
use rf_win::dock::startapps;
use rf_win::dock::startkeys::{self, FieldAt};
use rf_win::dock::startlist::{self, Cursor, Move, Row};
use rf_win::dock::startpage::{self as page, Page, Spot};
use rf_win::dock::startpins::{self, Loaded, PinFile, Plan};

use super::icons::{self, IconCache};
use super::look::{Env, Palette};
use super::search::{self, Entry, Files, Note, Selection};
use crate::glass_watch::{self, PopupGlass};
use crate::quick_search::{self, Item, Section, Target};
use crate::search_pipe::{self, Reply};
use crate::settings::Settings;
use crate::t;
use crate::theme::{self, Palette as ThemePalette};

const PAD: f32 = page::SIDE_PAD;
const BOTTOM_H: f32 = page::FOOTER_H;
/// A pinned tile's width: the grid's six tiles share the width inside the side padding.
const CELL_W: f32 = page::CELL_W;
/// Where the list of results begins, from the panel's top.
const RESULTS_TOP: f32 = page::TOP_PAD + page::SEARCH_H + page::SECTION_GAP;
/// A start, a sign-out or a lock is waited for this long before the panel closes without knowing how it went; an answer that comes
/// sooner and says "failed" keeps the panel open with a note (a sleep call returns only when the PC wakes: it is never waited for).
const OUTCOME_WAIT: Duration = Duration::from_millis(300);
/// How long clicks and Enter are ignored after a click removed a menu or answered the question.
const QUIET: Duration = Duration::from_millis(350);
/// A row of "Tüm uygulamalar" and a letter header have the same height (the virtual list needs equal rows).
const INDEX_COLS: usize = 4;
const ROW_H: f32 = 40.0;
const RESULT_H: f32 = 46.0;
const MENU_W: f32 = 236.0;
const MENU_ROW: f32 = super::start_menu::ROW;
#[cfg(test)]
const PANEL_W: f32 = super::panel::START_SIZE.0;
const PANEL_H: f32 = super::panel::START_SIZE.1;
/// The main app is waited for this long (and asked every 1.5 s) after the user chose to start it.
const MAIN_WAIT_TRIES: usize = 16;
/// A file answer later than this is given up on: the rows are shown without files.
const FILES_PATIENCE: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy, PartialEq, Eq)]
enum How {
    Open,
    ShowInFolder,
}

/// The menu of an app (right click).
struct AppMenu {
    app: AppEntry,
    /// Where it was asked for, in the panel's coordinates.
    at: Point<Pixels>,
    /// The program the app starts, once the shell has said (the item is shown only when there is one).
    location: Option<PathBuf>,
    /// Whether the app can be pinned to the dock (starts true until the background check says otherwise).
    can_pin_dock: bool,
    /// Whether the app can be started as administrator (starts true, as above; issue 8108).
    can_admin: bool,
    /// Whether the app is currently pinned on the dock (middle island or left island launchers).
    pinned_dock: bool,
    /// The menu of an app in the open folder (it can be taken out of it).
    in_folder: bool,
    /// The menu of a recommended document, not of an app: its path (`app` then carries only the name).
    file: Option<PathBuf>,
}

/// The rows of the app menu, top to bottom.
/// Whether a click or Enter does anything: the panel is shown, it is not on its way out (a choice was made: a double click or a held
/// Enter must not choose twice) and no menu was dismissed a moment ago (the second click of a double click on a menu item must not
/// fall through to what lies under the place the menu was).
/// Whether the dock may start a window-less rustyfiles by itself now, `last` being when it last did.
fn auto_start_due(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|t| now.duration_since(t) >= AUTO_START_EVERY)
}

const AUTO_START_EVERY: Duration = Duration::from_secs(60);

fn acts(shown: bool, closing: bool, now: Instant, quiet_until: Instant) -> bool {
    shown && !closing && now >= quiet_until
}

fn alphabet_step(cells: &[(char, Option<usize>)], at: usize, step: isize) -> usize {
    let next_in = |delta: isize| {
        // Count the empty places on the last row so Up and Down wrap in the same column.
        let len = cells.len().next_multiple_of(delta.unsigned_abs()) as isize;
        (1..len / delta.abs()).map(|i| (at as isize + i * delta).rem_euclid(len) as usize)
            .find(|&i| cells.get(i).is_some_and(|(_, row)| row.is_some()))
    };
    // If this column has no other letters, take the next available one as Tab would.
    next_in(step).or_else(|| next_in(step.signum())).unwrap_or(at)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppMenuItem {
    Pin,
    /// Onto the dock's own pin list (issue 2684: the menu had no such row while the search pane and the drag onto the dock both pin).
    PinDock,
    Admin,
    Location,
    /// Out of the folder it is in (issue 88).
    OutOfFolder,
    /// A shortcut on the user's desktop, for a packaged app too (it has no file of its own to drag: Claude, reported on Discord on
    /// 2026-12-13).
    DesktopShortcut,
    // the rows of a recommended document (with `Location`)
    Open,
    OpenWith,
    CopyPath,
    /// Off the recent items, as on Home.
    Forget,
    Properties,
}

/// Where the shortcuts made for packaged apps are kept (`startdrag::link_for`): made once, read after that, made again if gone.
pub(super) fn app_link_cache() -> PathBuf {
    std::env::temp_dir().join("rustyfiles-app-links")
}

/// `<dir>\<name>.lnk`, or `<name> (2).lnk` and so on when that is taken: a new shortcut never replaces a file. Reads the disk.
fn free_link_path(dir: &std::path::Path, name: &str) -> PathBuf {
    let first = dir.join(format!("{name}.lnk"));
    if !first.exists() {
        return first;
    }
    (2..1000).map(|n| dir.join(format!("{name} ({n}).lnk"))).find(|p| !p.exists()).unwrap_or(first)
}

impl AppMenu {
    fn items(&self) -> Vec<AppMenuItem> {
        if self.file.is_some() {
            return vec![AppMenuItem::Open, AppMenuItem::OpenWith, AppMenuItem::Location, AppMenuItem::CopyPath, AppMenuItem::Forget, AppMenuItem::Properties];
        }
        let mut v = vec![AppMenuItem::Pin];
        if self.pinned_dock || self.can_pin_dock {
            v.push(AppMenuItem::PinDock);
        }
        if self.in_folder {
            v.push(AppMenuItem::OutOfFolder);
        }
        if self.can_admin {
            v.push(AppMenuItem::Admin);
        }
        if self.location.is_some() {
            v.push(AppMenuItem::Location);
        }
        v.push(AppMenuItem::DesktopShortcut);
        v
    }
}

/// The Start panel's measures at the size chosen in Settings (100 % where there are no settings: a test), a little narrower where the
/// next island stands close (`grow_host::start_room`).
pub(super) fn dims(cx: &App) -> page::Dims {
    let d = cx.try_global::<Settings>().map_or(page::DIMS, |s| page::dims(s.dock_start_size));
    super::grow_host::start_room(cx).map_or(d, |room| page::narrowed(d, room))
}

pub struct StartView {
    hwnd: isize,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    /// The panel is on the screen or easing out (false while it is hidden: nothing is built then).
    shown: bool,
    /// The panel is on its way out (a choice was made, or it is easing out): clicks and keys do nothing, so a double click or a held
    /// Enter cannot start a thing twice, and the second click of a double click on a menu item cannot fall through to whatever lies
    /// under the menu once it is gone.
    closing: bool,
    /// Started at the open or the close; `true` is opening.
    anim: Option<(Instant, bool)>,
    /// Said above the bottom row when something that was asked for did not work.
    notice: Option<SharedString>,
    /// Clicks and Enter do nothing before this moment (set when a click removed a menu or answered the question).
    quiet_until: Instant,

    // the data
    apps: Arc<Vec<AppEntry>>,
    pub(super) search_home: bool,
    suggestions: home::Suggestions,
    suggestion_cursor: Option<Spot>,
    suggestion_scroll: ScrollHandle,
    rows: Vec<Row>,
    /// The list `apps` was made from (a newer list from the shell is sorted again).
    source: Option<Arc<Vec<AppEntry>>>,
    apps_ready: bool,
    /// The last reading of the app list came back empty (the shell was busy or enumeration failed).
    apps_failed: bool,
    loading: bool,
    /// The user's name and picture are being read (`load_user`).
    loading_user: bool,
    turkish: bool,
    pins: PinFile,
    pins_loaded: bool,
    /// What the pinned grid shows: the pins' apps, and the pinned shortcuts, which are not in `apps` (issue 4730).
    pin_apps: Vec<AppEntry>,
    /// The tiles of the pinned grid: the app each shows (a folder's first app; a place in `pin_apps`), whether it is a folder (issue 88)
    /// and the positions of its pins in the pin file.
    pin_cells: Vec<usize>,
    pin_folders: Vec<Option<folder::PinFolder>>,
    pin_places: Vec<Vec<usize>>,
    /// The folder that is open over the grid.
    folder: Option<folder::OpenFolder>,
    user: String,
    /// The account picture (None: the initial is drawn), the size it was last asked for in device px, and whether a read is running.
    avatar: Option<Arc<RenderImage>>,
    avatar_px: u32,
    /// "Önerilenler": the entries with their second lines, whether the section is switched on (read from the settings at each opening)
    /// and whether this opening's reading has come.
    recs: Vec<home::RecEntry>,
    recs_wanted: bool,
    recs_loaded: bool,
    _recs_task: Option<Task<()>>,

    // the interface
    input: Entity<InputState>,
    /// Whether the field shows the short placeholder of the island's row (the field stands there) and not the panel's own sentence.
    placeholder_short: bool,
    query: String,
    /// What lifts an item for the current query, made once when the query changed and shared by the local rows and every rebuild
    /// of the entries: what the user opened most for these letters before being a file or a folder is in it too, and Enter waits
    /// for the files then, which arrive after the other rows.
    ranking: quick_search::Ranking,
    /// The page shown when nothing is typed; the panel opens on the home page every time.
    page: Page,
    /// The keyboard cursor on the home page (a pinned tile or a recommended entry) and on the all-apps page (an app).
    spot: Option<Spot>,
    cursor: Option<Cursor>,
    /// The pinned grid's page, how the home page was last fitted to the window's height, and the wheel's page turning.
    grid_page: usize,
    layout: page::HomeLayout,
    /// The panel's measures at the size chosen in Settings (`dock_start_size`): read when the panel opens.
    pub(super) dims: page::Dims,
    wheel: page::WheelPager,
    /// Whether the last frame drew the "Tümü" / "Geri" button (Tab only stops on what is drawn).
    page_button_drawn: bool,
    overview: bool,
    alphabet: Option<usize>,
    list_scroll: UniformListScrollHandle,
    results_scroll: ScrollHandle,
    reveal_results: bool,
    app_menu: Option<AppMenu>,
    /// The row of the app menu the keyboard is on.
    app_hi: usize,
    power: PowerMenu,
    power_hi: usize,
    /// The power menu's items on this PC (Hibernate where Windows offers it), read when the menu opens.
    power_items: Vec<PowerAction>,
    /// When the "Emin misiniz?" question appeared (an "Evet" in the first moments is not an answer: `power::yes_counts`).
    power_since: Option<Instant>,
    /// The keyboard is on "Evet" (it starts on "Hayır").
    confirm_yes: bool,
    _grace: Option<Task<()>>,
    /// The power menu is to open as soon as the panel is on the screen (asked for from the desktop's Alt+F4, issue 4166).
    power_on_shown: bool,
    /// Keyboard stops (Tab goes field, "Tümü" or "Geri", the gear, power).
    page_focus: FocusHandle,
    settings_focus: FocusHandle,
    power_focus: FocusHandle,

    // the search
    generation: u64,
    local_for: u64,
    local: Vec<Item>,
    files: Vec<Item>,
    files_state: Files,
    files_req: u64,
    /// Shared, so a frame of the results borrows the rows by reference instead of cloning them all.
    entries: std::rc::Rc<Vec<Entry>>,
    selection: Selection,
    sel_ix: usize,
    pending: Option<How>,
    _search: Option<Task<()>>,
    _files: Option<Task<()>>,
    _starter: Option<Task<()>>,
    /// Reads the list again while the panel is open when a program's shortcut comes or goes (issue 2662).
    _apps_changed: Task<()>,
    /// When the dock last started a window-less rustyfiles by itself for the file search (see [`auto_start_due`]).
    auto_started: Option<Instant>,

    icons: IconCache,
    icon_scale: f32,
    icon_dark: bool,
    _subs: Vec<Subscription>,

    /// Drag and drop: a press that may become a drag, the drag itself (`start_drag.rs`).
    drag: drag::DragState,

    /// The detail pane (`start_pane.rs`): what is known about the selected result, the reading that is under way, and the row the
    /// keyboard is on while it is in the pane (`None`: the keyboard is in the list).
    detail: detail::Detail,
    _detail: Option<Task<()>>,
    pane_cursor: Option<usize>,
}

use std::cell::RefCell;
use std::rc::Rc;

// The pages, drawn (a child module: they draw this view's own state).
#[path = "start_home.rs"]
mod home;
// The account, the gear and the power button, in the panel's own bottom row or in the island's (while the island has grown into it).
#[path = "start_row.rs"]
mod row;
// Dragging: pinned apps reordered, an app onto the dock, an app or a recommended file out of the panel as a file.
#[path = "start_drag.rs"]
mod drag;
// The detail pane beside the result list: the selected result's facts, actions and jump list.
#[path = "start_pane.rs"]
mod detail;
// Folders of the pinned grid: their tiles, the open folder, grouping and taking out.
#[path = "start_folder.rs"]
mod folder;

static WRITER: startpins::OrderedWriter = startpins::OrderedWriter::new();

fn pins_path() -> Option<PathBuf> {
    crate::settings::app_dir().map(|d| d.join(startpins::FILE))
}

/// Reads the pin file; the first time (no file, or one that was never seeded) the taskbar's pins are copied in. `None`: nothing can
/// be decided now (the app list is not known yet, the taskbar's pins could not be read in time, or the file cannot be read and could
/// not be set aside), so nothing is written and the next opening asks again. A file that exists and cannot be read is moved aside,
/// never written over. Blocks (disk, the shell): a worker thread.
fn load_or_seed_pins(apps: &[AppEntry]) -> Option<PinFile> {
    let path = pins_path();
    let loaded = path.as_ref().map_or(Loaded::Absent, |p| startpins::load_checked(p));
    match startpins::plan(loaded, !apps.is_empty()) {
        Plan::Use(f) => {
            // (copies of shortcuts that are pinned no more, issue 4730; an hour, because a new one's pin may still be on its way)
            if let Some(p) = &path {
                startpins::sweep_links(p, Duration::from_secs(3600));
            }
            Some(f)
        }
        Plan::Wait => None,
        Plan::Seed { base, set_aside } => {
            if set_aside && let Some(p) = &path {
                match startpins::set_aside(p) {
                    Ok(to) => log::warn!("start pins: {} could not be read, kept as {}", p.display(), to.display()),
                    Err(e) => {
                        log::warn!("start pins: {} could not be read nor set aside ({e}); left alone", p.display());
                        return None;
                    }
                }
            }
            let taskbar = rf_win::dock::pins::read_pins_checked();
            let f = startpins::seeded_file(base, taskbar.as_deref(), apps)?;
            save_pins(f.clone());
            Some(f)
        }
    }
}

/// Writes the pin file on a thread of its own, in the order the snapshots were taken (a stale one is dropped).
fn save_pins(file: PinFile) {
    save_unpinned(file, String::new());
}

/// [`save_pins`] after the app `gone` was unpinned: the copy of a pinned shortcut goes with its pin (issue 4730).
fn save_unpinned(file: PinFile, gone: String) {
    let Some(path) = pins_path() else { return };
    let ticket = WRITER.ticket();
    std::thread::spawn(move || {
        if let Err(e) = WRITER.write_unpinned(ticket, &path, &file, &gone) {
            log::warn!("start pins: cannot save {}: {e}", path.display());
        }
    });
}

/// Whether an app of the dock is pinned in this Start, for the dock's menu of the app (issue 174: "When I pin it from the
/// application icon in the middle dock, it does not appear" in Start). `None`: no row is offered (Windows' own Start is in use, the
/// app is not in "All apps", or "All apps" has not been read yet: it is read now, for the next menu). Quick: the pin file and the
/// list already read; never the shell's listing on the UI thread.
pub fn dock_pin_state(app: &rf_win::dock::DockApp, cx: &App) -> Option<bool> {
    if !cx.global::<Settings>().dock_own_start {
        return None;
    }
    if let Some(view) = super::panel::view(cx).filter(|v| v.read(cx).pins_loaded) {
        let s = view.read(cx);
        let i = startpins::app_for_dock(app, &s.apps)?;
        return Some(s.pins.is_pinned(&s.apps[i].id));
    }
    let Some(apps) = quick_search::apps_if_read() else {
        std::thread::spawn(|| {
            let _ = quick_search::apps();
        });
        return None;
    };
    let i = startpins::app_for_dock(app, &apps)?;
    let pinned = match pins_path().map(|p| startpins::load_checked(&p)) {
        Some(Loaded::Found(f)) => f.is_pinned(&apps[i].id),
        _ => false,
    };
    Some(pinned)
}

/// Pins (or unpins) an app of the dock in this Start: in the open view's list when it has read its pins, else in the file, which
/// the view reads when it opens.
pub fn pin_dock_app(app: rf_win::dock::DockApp, pin: bool, cx: &mut App) {
    // (an open view whose app list does not hold this app yet is no dead end: the fallback below re-reads the list and
    // the pin file, exactly as when no view is open)
    let mut done = false;
    if let Some(view) = super::panel::view(cx).filter(|v| v.read(cx).pins_loaded) {
        view.update(cx, |s, cx| {
            let Some(i) = startpins::app_for_dock(&app, &s.apps) else { return };
            let entry = s.apps[i].clone();
            if !set_pin(&mut s.pins, &entry, pin) {
                return;
            }
            s.rebuild_pin_cells();
            save_pins(s.pins.clone());
            done = true;
            cx.notify();
        });
        if done {
            return;
        }
    }
    std::thread::spawn(move || {
        let apps = quick_search::apps();
        let Some(i) = startpins::app_for_dock(&app, &apps) else {
            log::info!("start pins: the dock's app is not in All apps, so it cannot be pinned in Start");
            return;
        };
        let Some(mut pins) = load_or_seed_pins(&apps) else { return };
        if set_pin(&mut pins, &apps[i], pin) {
            save_pins(pins);
        }
    });
}

/// Pins a shortcut file in this Start ("Pin to Start" in a file window, which sends the path, and on the desktop: issue 4730). The file
/// is written on a worker, and an open view, which reads it only once, gets the new pin too.
pub(crate) fn pin_path(path: PathBuf, cx: &mut App) {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let Some(file) = pins_path() else { return };
    let open = super::panel::view(cx).filter(|v| v.read(cx).pins_loaded).map(|v| v.read(cx).pins.clone());
    cx.spawn(async move |cx| {
        let work = cx.background_executor().spawn(async move {
            // (one after the other: two at once could take the same free file name, or write the list without each other's pin)
            let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
            let Some(mut pins) = open.or_else(|| load_or_seed_pins(&quick_search::apps())) else {
                log::warn!("start pins: the list could not be read, nothing was pinned");
                return None;
            };
            let added = pins.add_path(&path, &file.with_file_name(startpins::LINKS)).and_then(|pin| {
                if pin.is_some() {
                    WRITER.write(WRITER.ticket(), &file, &pins)?;
                }
                Ok(pin)
            });
            added.inspect_err(|e| log::warn!("start pins: a shortcut could not be pinned: {e}")).ok().flatten()
        });
        let Some(pin) = work.await else { return };
        // (a view in its first reading may have read the list without this pin: it is waited for, five seconds at most)
        let reading = |cx: &mut App| super::panel::view(cx).is_some_and(|v| v.read(cx).loading && !v.read(cx).pins_loaded);
        for _ in (0..100).take_while(|_| cx.update(reading)) {
            cx.background_executor().timer(Duration::from_millis(50)).await;
        }
        cx.update(|cx| {
            let Some(view) = super::panel::view(cx) else { return };
            view.update(cx, |s, cx| {
                if s.pins_loaded && !s.pins.is_pinned(&pin.id) {
                    s.pins.pins.push(pin);
                    s.rebuild_pin_cells();
                    save_pins(s.pins.clone());
                    cx.notify();
                }
            });
        });
    })
    .detach();
}

/// True when the list changed.
fn set_pin(pins: &mut PinFile, app: &AppEntry, pin: bool) -> bool {
    if pin {
        pins.pin(app)
    } else if pins.unpin(&app.id) {
        // (a folder left with one app is no folder)
        rf_win::dock::startdrag::tidy_folders(&mut pins.pins);
        true
    } else {
        false
    }
}

/// Record only a choice, never each edit. As in Quick Search, keep web queries, addresses and calculations out of history.
fn keep_search(enabled: bool, query: &str, target: &Target) -> bool {
    let q = query.trim();
    enabled && !q.is_empty() && q.len() <= 256 && !q.contains(char::is_control)
        && matches!(target, Target::App { .. } | Target::Path { .. } | Target::Setting { .. } | Target::RecycleBin)
}

impl StartView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder_for(FieldAt::Top)));
        let subs = vec![cx.subscribe_in(&input, window, |this: &mut Self, _, ev: &InputEvent, _, cx| {
            if ev.changes_search() {
                this.on_query_changed(cx);
            }
        })];
        let me = StartView {
            hwnd: crate::look::window::hwnd_of(window),
            popup: None,
            _watch: None,
            shown: false,
            closing: false,
            anim: None,
            notice: None,
            quiet_until: Instant::now(),
            apps: Arc::new(Vec::new()),
            search_home: false,
            suggestions: home::Suggestions::default(),
            suggestion_cursor: None,
            suggestion_scroll: ScrollHandle::new(),
            rows: Vec::new(),
            source: None,
            apps_ready: false,
            apps_failed: false,
            loading: false,
            loading_user: false,
            turkish: rf_win::encoding::user_locale_is_turkish(),
            pins: PinFile::default(),
            pins_loaded: false,
            pin_apps: Vec::new(),
            pin_cells: Vec::new(),
            pin_folders: Vec::new(),
            pin_places: Vec::new(),
            folder: None,
            user: String::new(),
            avatar: None,
            avatar_px: 0,
            recs: Vec::new(),
            recs_wanted: true,
            recs_loaded: false,
            _recs_task: None,
            input,
            placeholder_short: false,
            query: String::new(),
            ranking: quick_search::Ranking::default(),
            page: Page::Home,
            spot: None,
            cursor: None,
            grid_page: 0,
            layout: page::home_layout_in(dims(cx), dims(cx).max_h, 0, page::REC_MAX),
            dims: dims(cx),
            wheel: page::WheelPager::default(),
            page_button_drawn: false,
            overview: false,
            alphabet: None,
            list_scroll: UniformListScrollHandle::new(),
            results_scroll: ScrollHandle::new(),
            reveal_results: false,
            app_menu: None,
            app_hi: 0,
            power: PowerMenu::Closed,
            power_hi: 0,
            power_items: power::items(false, false),
            power_since: None,
            confirm_yes: false,
            _grace: None,
            power_on_shown: false,
            page_focus: cx.focus_handle(),
            settings_focus: cx.focus_handle(),
            power_focus: cx.focus_handle(),
            generation: 0,
            local_for: 0,
            local: Vec::new(),
            files: Vec::new(),
            files_state: Files::Idle,
            files_req: 0,
            entries: std::rc::Rc::new(Vec::new()),
            selection: Selection::First,
            sel_ix: 0,
            pending: None,
            _search: None,
            _files: None,
            _starter: None,
            _apps_changed: Self::follow_apps(cx),
            auto_started: None,
            icons: IconCache::default(),
            icon_scale: 0.0,
            icon_dark: true,
            _subs: subs,
            drag: drag::DragState::default(),
            detail: detail::Detail::default(),
            _detail: None,
            pane_cursor: None,
        };
        // (the list of apps, the pins and the user's name are read when the panel opens, `on_open`: the view is made by the first click
        // on the Start button, so there is nothing to warm up before it, and a timer started here would only read it all a second time)
        me
    }

    /// Issue 2662: an app installed while the panel is open shows up in it, not only at the next opening (a closed panel reads the new
    /// list when it opens, `load_data`).
    fn follow_apps(cx: &mut Context<Self>) -> Task<()> {
        let mut changed = quick_search::apps_changed();
        cx.spawn(async move |this, cx| {
            while futures::StreamExt::next(&mut changed).await.is_some() {
                let alive = this.update(cx, |me, cx| {
                    if me.open() {
                        me.load_data(cx);
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
        })
    }

    // ------------------------------------------------------------------ opening and closing (called by panel.rs)

    /// The panel is about to be shown: start from a clean state and begin easing in.
    pub fn on_open(&mut self, _dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.shown = true;
        self.closing = false;
        self.notice = None;
        self.anim = Some((Instant::now(), true));
        self.app_menu = None;
        self.power = PowerMenu::Closed;
        self.power_since = None;
        self.confirm_yes = false;
        self._grace = None;
        // (the panel always opens on its home page, at the first page of the pins, with the keyboard nowhere in particular)
        self.page = Page::Home;
        self.overview = cx.global::<Settings>().dock_start_app_overview;
        self.search_home = super::panel::search_requested(cx);
        self.suggestion_cursor = None;
        self.suggestion_scroll.set_offset(point(px(0.), px(0.)));
        self.dims = dims(cx);
        self.alphabet = None;
        self.spot = None;
        self.cursor = None;
        self.grid_page = 0;
        self.wheel = page::WheelPager::default();
        self.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.pending = None;
        self.reset_drag(cx);
        self.reset_query(window, cx);
        // what was opened since this dock started is in the file now
        quick_search::reload_usage();
        self.load_data(cx);
        self.load_recs(cx);
        cx.notify();
    }

    /// The button was pressed again while the panel was shrinking back into its island (`grow_host.rs`): the motion turns round and the
    /// panel is open again AS IT WAS, not as a new one. The typed text, the results, the page and the selection stay; what `on_close`
    /// stopped (the searches for the text) is started again, and the keyboard goes to the field.
    pub fn on_reopen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shown = true;
        self.closing = false;
        self.anim = None;
        super::panel::set_typed(&self.query, cx);
        let search = super::panel::search_requested(cx);
        if search != self.search_home {
            self.switch_home(search, window, cx);
            return;
        }
        if search::wants_files(&self.query) {
            self.run_local(cx);
            self.request_files(cx);
        }
        self.focus_field(window, cx);
        cx.notify();
    }

    /// The field's placeholder follows where the field stands: in the island's row (the grown glass) it is the island's own word, which
    /// fits the 220 unit pill; the panel's sentence does not, and was cut mid-word there. Called whenever the growth starts, moves or
    /// ends (`panel.rs`'s redraw) and when the window is shown; nothing happens when it is already right.
    pub fn sync_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let short = field_at(cx) == FieldAt::Bottom;
        if short != self.placeholder_short {
            self.placeholder_short = short;
            // (in the island's row the word is drawn by the row itself, in the island's own colour and place: `render_row_field`)
            let text = if short { "" } else { placeholder_for(FieldAt::Top) };
            self.input.update(cx, |s, cx| s.set_placeholder(text, window, cx));
        }
    }

    /// The keyboard goes to the search field (a press on the island's field, which lies over the panel's in the grown panel).
    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open() && !self.search_home && self.query.is_empty() && super::panel::separate_search(cx) {
            self.switch_home(true, window, cx);
        } else if self.open() {
            self.focus_field(window, cx);
        }
    }

    pub fn switch_home(&mut self, search: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_drag(cx);
        self.power = PowerMenu::Closed;
        self.folder = None;
        self.app_menu = None;
        self.pending = None;
        self.notice = None;
        self.alphabet = None;
        self.page = Page::Home;
        self.grid_page = 0;
        self.spot = None;
        self.cursor = None;
        self.suggestion_cursor = None;
        self.suggestion_scroll.set_offset(point(px(0.), px(0.)));
        self.search_home = search;
        super::panel::switched_home(search, cx);
        self.reset_query(window, cx);
        self.focus_field(window, cx);
        self.load_data(cx);
        cx.notify();
    }

    /// The power menu opens as the panel does (the desktop's Alt+F4, issue 4166). Open already: it opens now; still coming up: it
    /// opens when the panel is on the screen (`on_shown`), because opening starts from a clean state.
    pub fn show_power_menu(&mut self, cx: &mut Context<Self>) {
        if self.open() && self.shown {
            self.app_menu = None;
            self.open_power_at_shut_down(cx);
        } else {
            self.power_on_shown = true;
        }
    }

    /// The power menu as Alt+F4 opens it: "Shut down" is the row Enter takes, as in the box Windows shows for these keys. (Opened with
    /// its button, the menu begins at the top.)
    fn open_power_at_shut_down(&mut self, cx: &mut Context<Self>) {
        self.set_power(PowerMenu::Open, cx);
        self.power_hi = power::shut_down_row(&self.power_items);
        cx.notify();
    }

    /// Opens the text-box right-click menu for the search field at `screen_pos` (logical screen coords).
    pub fn open_field_menu(&mut self, screen_pos: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if self.open() {
            self.focus_field(window, cx);
            let at = screen_pos - window.bounds().origin;
            crate::text_menu::show_at(&self.input, at, window, cx);
        }
    }

    /// The window is on the screen: the glass goes on, the keyboard goes to the field.
    pub fn on_shown(&mut self, dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.popup.is_none() && self.shown {
            // an island growing into this panel: its glass is a shape in the window that the growth moves (grow_host.rs)
            self.popup = Some(match super::grow_host::shape_for_attach(PanelId::START, cx) {
                Some((shape, radius)) => PopupGlass::start_dock_panel_shaped(self.hwnd, dark, shape, radius),
                None => PopupGlass::start_island_panel(self.hwnd, dark),
            });
            self._watch = Some(glass_watch::watch(cx, |this: &mut Self| this.popup.as_mut()));
        }
        self.sync_placeholder(window, cx);
        self.focus_field(window, cx);
        if std::mem::take(&mut self.power_on_shown) {
            self.open_power_at_shut_down(cx);
        }
        cx.notify();
    }

    /// The panel is being put away: ease out, stop what was running for it.
    pub fn on_close(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        // (a drag in the window is put back; one that is in the system's loop goes on: it is the system's, and its end closes the panel)
        self.cancel_drag(cx);
        self.closing = true;
        self.anim = Some((Instant::now(), false));
        self._search = None;
        self._files = None;
        self._starter = None;
        self._grace = None;
        self.pending = None;
        self.files_req = 0;
        self.app_menu = None;
        self.folder = None;
        self.power = PowerMenu::Closed;
        self.power_on_shown = false;
        cx.notify();
    }

    /// The window is hidden: the glass comes off, the field is emptied, nothing is kept alive. The pictures of files that were found
    /// are let go (they would pile up over weeks of searches); the apps' own pictures stay.
    pub fn on_hidden(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_drag(cx);
        super::start_menu::put_away(cx);
        self.shown = false;
        self.closing = false;
        self.anim = None;
        self.popup = None;
        self._watch = None;
        // (the pictures of the entries recommended now stay too: at most six, and the next opening shows them at once)
        self.trim_icons_on_hide(cx);
        self._recs_task = None;
        self.reset_query(window, cx);
        cx.notify();
    }

    /// The panel is open and not on its way out.
    fn open(&self) -> bool {
        self.shown && !self.closing
    }

    /// Whether a click or a key may DO something now: the panel is open, and no menu has just been dismissed by a click (see `quiet`).
    fn live(&self) -> bool {
        acts(self.shown, self.closing, Instant::now(), self.quiet_until)
    }

    fn say(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.notice = Some(text.into());
        cx.notify();
    }

    fn reset_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query.clear();
        self.generation += 1;
        self.local.clear();
        self.files.clear();
        self.files_state = Files::Idle;
        self.entries = std::rc::Rc::new(Vec::new());
        self.selection = Selection::First;
        self.sel_ix = 0;
        self.detail = detail::Detail::default();
        self._detail = None;
        self.pane_cursor = None;
        self.input.update(cx, |s, cx| s.set_value("", window, cx));
        super::panel::set_typed("", cx);
    }

    fn focus_field(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |s, cx| s.focus(window, cx));
    }

    // ------------------------------------------------------------------ the data

    /// Reads the app list (cached by the quick search after the first time) and the pins in the background; sorts again only when the
    /// list is a new one.
    fn load_data(&mut self, cx: &mut Context<Self>) {
        // (Windows' settings catalogue too, so that the first search has its rows)
        crate::settings_rows::warm();
        self.load_user(cx);
        if self.loading {
            return;
        }
        self.loading = true;
        let turkish = self.turkish;
        let have_pins = self.pins_loaded;
        let last = self.source.clone();
        let separate = super::panel::separate_search(cx);
        let show_recent = cx.global::<Settings>().quick_search_recent;
        cx.spawn(async move |this, cx| {
            let work = cx.background_executor().spawn(async move {
                let list = quick_search::apps();
                let fresh = last.as_ref().is_none_or(|l| !Arc::ptr_eq(l, &list));
                let sorted = fresh.then(|| {
                    startlist::sort_and_rows((*list).clone(), turkish)
                });
                let pins = if have_pins { None } else { load_or_seed_pins(&list) };
                let suggestions = separate.then(|| home::Suggestions::read(&list, show_recent));
                (list, sorted, pins, suggestions)
            });
            let (list, sorted, pins, suggestions) = work.await;
            let _ = this.update(cx, |me, cx| {
                me.loading = false;
                // (the list of the last run was shown, and the shell's own came while this one was being sorted)
                let newer = quick_search::apps_if_read().is_some_and(|l| !Arc::ptr_eq(&l, &list));
                me.source = Some(list);
                if let Some(suggestions) = suggestions {
                    me.suggestions = suggestions;
                }
                if let Some((v, rows)) = sorted {
                    me.apps_ready = !v.is_empty();
                    me.apps_failed = v.is_empty();
                    me.apps = Arc::new(v);
                    me.rows = rows;
                }
                let first = pins.is_some();
                if let Some(p) = pins {
                    me.pins = p;
                    me.pins_loaded = true;
                }
                me.rebuild_pin_cells();
                // (typed before the pins were there: searched again, with them)
                if first && !me.query.trim().is_empty() {
                    me.run_local(cx);
                }
                cx.notify();
                if newer && me.open() {
                    me.load_data(cx);
                }
            });
        })
        .detach();
    }

    /// The user's name and picture, on their own: a domain account's display name can take long to come from the server, and the
    /// list of apps stood at "Loading apps…" until it was there.
    fn load_user(&mut self, cx: &mut Context<Self>) {
        let want_user = self.user.is_empty();
        // the account picture is read once for each size it is drawn at (the registry, a small file: off the UI thread)
        let avatar_px = home::avatar_px(cx.global::<Env>().scale);
        let want_avatar = self.avatar_px != avatar_px;
        if self.loading_user || !(want_user || want_avatar) {
            return;
        }
        self.loading_user = true;
        cx.spawn(async move |this, cx| {
            let work = cx.background_executor().spawn(async move {
                let user = want_user.then(rf_win::dock::power::display_name);
                let avatar = want_avatar.then(|| rf_win::dock::startuser::account_picture(avatar_px));
                (user, avatar)
            });
            let (user, avatar) = work.await;
            let _ = this.update(cx, |me, cx| {
                me.loading_user = false;
                if let Some(u) = user {
                    me.user = u;
                }
                if let Some(picture) = avatar {
                    // (also when there is none: the registry is not asked again at every opening)
                    me.avatar_px = avatar_px;
                    let old = std::mem::replace(&mut me.avatar, picture.and_then(icons::to_image));
                    super::tray_strip::retire(old.into_iter().collect(), cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn rebuild_pin_cells(&mut self) {
        // (`resolve` and `shown_in` choose the same pins in the same order: a shown pin's file position and its app go together)
        self.pin_apps = self.pins.shown_apps(&self.apps);
        let shown = rf_win::dock::startdrag::shown_in(&self.pins, &self.pin_apps);
        let app_of: std::collections::HashMap<usize, usize> = shown.iter().copied().zip(self.pins.resolve(&self.pin_apps).into_iter().map(|(i, _)| i)).collect();
        self.pin_places = rf_win::dock::startdrag::tiles(&self.pins.pins, &shown);
        self.pin_cells.clear();
        self.pin_folders.clear();
        for tile in &self.pin_places {
            let apps: Vec<usize> = tile.iter().filter_map(|p| app_of.get(p).copied()).collect();
            self.pin_cells.push(apps.first().copied().unwrap_or(0));
            let name = self.pins.pins.get(tile[0]).and_then(|p| p.folder.clone());
            self.pin_folders.push(name.filter(|_| apps.len() > 1).map(|name| folder::PinFolder { name, apps }));
        }
        // (an open folder that is no folder any more, or another one now, closes)
        if self.folder.as_ref().is_some_and(|f| self.pin_folders.get(f.tile).and_then(Option::as_ref).is_none_or(|g| g.name != f.name)) {
            self.folder = None;
        }
        if let Some(Spot::Pin(i)) = self.spot
            && i >= self.pin_cells.len()
        {
            self.spot = None;
        }
        self.grid_page = page::clamp_page(self.grid_page, self.layout.pages);
    }

    // ------------------------------------------------------------------ the search

    fn on_query_changed(&mut self, cx: &mut Context<Self>) {
        let q = self.input.read(cx).search_text().to_string();
        if q == self.query {
            return;
        }
        self.query = q.clone();
        self.alphabet = None;
        self.suggestion_cursor = None;
        self.ranking = quick_search::Ranking::for_query(&q);
        super::panel::set_typed(&q, cx);
        self.cursor = None;
        self.spot = None;
        self.generation += 1;
        self.selection = Selection::First;
        self.sel_ix = 0;
        self.pending = None;
        self.app_menu = None;
        if !search::wants_files(&q) {
            self._search = None;
            self._files = None;
            self.local.clear();
            self.files.clear();
            self.files_state = Files::Idle;
            self.entries = std::rc::Rc::new(Vec::new());
            cx.notify();
            return;
        }
        self.reveal_results = true;
        self.run_local(cx);
        self.request_files(cx);
        cx.notify();
    }

    /// Apps, bookmarks and the web: on a worker thread, back within a frame or two. The rows of the previous query stay until then.
    fn run_local(&mut self, cx: &mut Context<Self>) {
        let generation = self.generation;
        let query = self.query.clone();
        let s = cx.global::<Settings>();
        let (engine, bookmarks) = (s.web_search, s.quick_search_bookmarks);
        // (the pinned shortcuts are in no app list: they are looked through beside it, issue 4730)
        let pinned: Vec<AppEntry> = self.pin_apps.iter().filter(|a| startpins::own_link(&a.id).is_some()).cloned().collect();
        let ranking = self.ranking.clone();
        let work = cx.background_spawn(async move { quick_search::search_start(&query, engine, bookmarks, &pinned, &ranking) });
        self._search = Some(cx.spawn(async move |this, cx| {
            let local = work.await;
            let _ = this.update(cx, |me, cx| {
                if me.generation != generation {
                    return;
                }
                me.local = local;
                me.local_for = generation;
                me.rebuild_entries();
                me.reveal_results = true;
                cx.notify();
                me.run_pending(cx);
            });
        }));
    }

    /// Asks the running rustyfiles for files; its answer comes to `on_files_reply`. No answer to the pipe write means no rustyfiles.
    fn request_files(&mut self, cx: &mut Context<Self>) {
        let id = search_pipe::next_id();
        self.files_req = id;
        // (the rows of the previous query's files stay until this query's answer replaces them: files that vanish at every
        // keystroke and come back a moment later make the list jump under the user's hand)
        if self.files_state != Files::Starting {
            self.files_state = Files::Pending;
        }
        let req = search_pipe::Request { id, query: self.query.clone() };
        let ask = cx.background_spawn(async move { search_pipe::ask(&req) });
        self._files = Some(cx.spawn(async move |this, cx| {
            let sent = ask.await;
            let waiting = this.update(cx, |me, cx| {
                if me.files_req != id {
                    return false;
                }
                if sent {
                    me.files_state = Files::Pending;
                    return true;
                }
                // nobody is listening: no rustyfiles is running (unless one is already on its way). The files need its index, so one is
                // started without a window, as if the user had chosen the row that offers it: typing in Start is asking for them. (A user
                // with "run in the background" off saw no files at all and did not notice the row.) Not more than once a minute, so a
                // rustyfiles that cannot start is not started again at every keystroke; then the row stays the way.
                if me.files_state != Files::Starting {
                    let now = Instant::now();
                    if auto_start_due(me.auto_started, now) {
                        me.auto_started = Some(now);
                        me.start_main(cx);
                        return false;
                    }
                    me.files_state = Files::NoMain;
                }
                me.rebuild_entries();
                cx.notify();
                me.run_pending(cx);
                false
            });
            if !matches!(waiting, Ok(true)) {
                return;
            }
            cx.background_executor().timer(FILES_PATIENCE).await;
            let _ = this.update(cx, |me, cx| {
                if me.files_req == id && me.files_state == Files::Pending {
                    me.files_state = Files::Silent;
                    me.rebuild_entries();
                    cx.notify();
                    me.run_pending(cx);
                }
            });
        }));
    }

    /// The main app answered.
    pub fn files_arrived(&mut self, reply: Reply, cx: &mut Context<Self>) {
        if reply.id != self.files_req || !self.shown {
            return;
        }
        // (our own copies of pinned shortcuts are no files of the user's: with hidden items shown, the index has them)
        self.files = reply.hits.iter().filter(|h| startpins::own_link(&h.path.to_string_lossy()).is_none()).map(search::item_of).collect();
        self.files_state = Files::Done(reply.index);
        self.rebuild_entries();
        cx.notify();
        self.run_pending(cx);
    }

    fn rebuild_entries(&mut self) {
        if !self.files_state.keeps_earlier_rows() {
            self.files.clear();
        }
        self.entries = std::rc::Rc::new(search::entries(&self.query, &self.ranking, &self.local, &self.files, self.files_state));
        self.sel_ix = self.selection.index(&self.entries);
    }

    /// An Enter that had to wait for the files (or the local rows) goes ahead when it no longer has to.
    fn run_pending(&mut self, cx: &mut Context<Self>) {
        if self.pending.is_some() && !self.must_wait() {
            let how = self.pending.take().unwrap_or(How::Open);
            self.activate(how, cx);
        }
    }

    fn must_wait(&self) -> bool {
        self.local_for != self.generation || search::enter_must_wait(&self.selection, &self.entries, self.files_state, self.ranking.best_is_a_file())
    }

    fn move_selection(&mut self, up: bool) {
        let n = self.entries.len();
        if n == 0 {
            return;
        }
        let ix = startkeys::results_step(self.sel_ix, up, n);
        self.selection = Selection::at(&self.entries, ix);
        self.sel_ix = ix;
        self.reveal_results = true;
    }

    // ------------------------------------------------------------------ doing things

    fn finish(&mut self, cx: &mut Context<Self>) {
        // (at once, not when the deferred close runs: a second click in the same frame must find the panel already closing)
        self.closing = true;
        cx.defer(|cx| super::panel::close(CloseCause::Chosen, cx));
    }

    /// After a click that removed a menu or answered a question, the next moments' clicks are not the user's: the second click of a
    /// double click would land on whatever lies under the place the menu was.
    fn quiet(&mut self) {
        self.quiet_until = Instant::now() + QUIET;
    }

    /// What is started from the panel may take the foreground, whichever process ends up showing its window. Called on the user's
    /// click or Enter, while the panel is the window in front (only then may this process give the right away).
    ///
    /// WHY (an app started from Start opened behind a full-screen window).
    /// An entry of "All apps" is started by the shell's "open" of its AppsFolder item, and that verb is carried out by Explorer, not
    /// by this process (with no Explorer running it answers "class not registered": `rf_win::apps::launch`). So the program is a child
    /// of Explorer, which is not the process in front, and Windows' foreground lock applies to it: when the panel goes, the window
    /// that was in front before it (a maximised browser) is in front again, and the new window opens behind it. The same holds for
    /// an app that is running already and only shows its window, and for Windows' Settings. A program this process starts itself (the
    /// dock's icons: a shortcut or a program file) inherits the right and never had the problem.
    fn let_it_come_forward() {
        rf_win::look::win::allow_any_foreground();
    }

    /// Runs a start, a sign-out or the like off the UI thread and closes the panel when it went through. A failure that is reported
    /// within `OUTCOME_WAIT` keeps the panel open with `failure` said in it; a call that takes longer (a sleep returns only when the PC
    /// wakes, Windows' consent prompt waits for the user) is not waited for. Declining the consent prompt is not a failure.
    fn run_then_close(&mut self, failure: impl FnOnce(&anyhow::Error) -> String + 'static, job: impl FnOnce() -> anyhow::Result<()> + Send + 'static, cx: &mut Context<Self>) {
        Self::let_it_come_forward();
        self.closing = true;
        self.notice = None;
        let work = cx.background_spawn(async move { job() });
        let timer = cx.background_executor().timer(OUTCOME_WAIT);
        cx.spawn(async move |this, cx| {
            let result = match select(work, timer).await {
                Either::Left((result, _)) => Some(result),
                // still going: it goes on without us, and the panel closes
                Either::Right((_, work)) => {
                    work.detach();
                    None
                }
            };
            let _ = this.update(cx, |me, cx| match result {
                Some(Err(e)) if !startapps::is_cancelled(&e) => {
                    // (what the notice says depends on what failed: see `shellless`)
                    let text = failure(&e);
                    log::warn!("start: {text}: {e:#}");
                    me.closing = false;
                    me.say(text, cx);
                }
                Some(Err(_)) => {
                    me.closing = false;
                    cx.notify();
                }
                _ => me.finish(cx),
            });
        })
        .detach();
        cx.notify();
    }

    fn launch_app(&mut self, app: AppEntry, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        quick_search::remember(&Item { target: Target::App { id: app.id.clone(), name: app.name.clone() }, title: app.name.clone(), detail: String::new(), section: Section::Apps, score: 0 });
        self.run_then_close(crate::shellless::start_failure_text, move || startapps::launch(&app), cx);
    }

    fn launch_app_as_admin(&mut self, app: AppEntry, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        // Windows shows its consent prompt: the user asked for it with this click
        self.run_then_close(crate::shellless::start_failure_text, move || startapps::launch_as_admin(&app), cx);
    }

    /// Puts a shortcut of `app` on the user's desktop, under a free name: a copy of the Start menu's shortcut for a classic app, one made
    /// from its AppsFolder item for a packaged app (`startdrag::link_for`). The panel stays open; the desktop shows the new icon.
    fn desktop_shortcut(app: AppEntry) {
        std::thread::spawn(move || {
            let made = rf_win::sta::call(Duration::from_secs(15), move || {
                let link = rf_win::dock::startdrag::link_for(&app, &app_link_cache())?;
                let desktop = rf_win::desktop::items::user_desktop_dir()?;
                let to = free_link_path(&desktop, &rf_win::dock::startdrag::link_file_name(&app.name, &app.id));
                std::fs::copy(&link, &to).ok().map(|_| to)
            });
            if made.flatten().is_none() {
                log::warn!("start: no desktop shortcut could be made for an app");
            }
        });
    }

    fn show_app_location(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        Self::let_it_come_forward();
        super::actions::run_rustyfiles(super::actions::show_in_folder_args(&path));
        self.finish(cx);
    }

    fn open_in_shell(path: PathBuf) {
        Self::let_it_come_forward();
        std::thread::spawn(move || {
            // (the path is not logged: it can be a document from the user's recent files)
            super::panel_parts::open_now("start: a file or folder could not be opened", move || rf_win::openrules::open_and_note(&path));
        });
    }

    fn toggle_pin(&mut self, app: &AppEntry, cx: &mut Context<Self>) {
        // (before the file has been read, a write would replace a list that is still to be loaded)
        if !self.live() || !self.pins_loaded {
            return;
        }
        if self.pins.unpin(&app.id) {
            // (a folder left with one app is no folder)
            rf_win::dock::startdrag::tidy_folders(&mut self.pins.pins);
            // (the next shortcut may get the file name that is free now: not with this one's picture)
            if startpins::own_link(&app.id).is_some() {
                let key = format!("app:{}@", app.id);
                super::tray_strip::retire(self.icons.retain_returning(|k| !k.starts_with(&key)), cx);
            }
        } else {
            self.pins.pin(app);
        }
        self.rebuild_pin_cells();
        // (a shortcut unpinned from its search result starts nothing any more: its row goes)
        if startpins::own_link(&app.id).is_some() && !self.query.trim().is_empty() {
            self.run_local(cx);
        }
        save_unpinned(self.pins.clone(), app.id.clone());
        cx.notify();
    }

    fn open_menu(&mut self, app: AppEntry, at: Point<Pixels>, cx: &mut Context<Self>) {
        self.open_menu_with(app, at, false, cx);
    }

    /// The menu of an app in the open folder: it has "Klasörden çıkar".
    fn open_menu_in_folder(&mut self, app: AppEntry, at: Point<Pixels>, cx: &mut Context<Self>) {
        self.open_menu_with(app, at, true, cx);
    }

    fn open_menu_with(&mut self, app: AppEntry, at: Point<Pixels>, in_folder: bool, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        self.power = PowerMenu::Closed;
        self.app_hi = 0;
        let id = app.id.clone();
        let a = app.clone();
        let pinned_dock = self.detail.loaded
            && matches!(
                self.entries.get(self.sel_ix),
                Some(Entry::Item(Item { target: Target::App { id: sel, .. }, .. })) if sel.eq_ignore_ascii_case(&id)
            )
            && self.detail.pinned_dock;
        self.app_menu = Some(AppMenu { app, at, location: None, can_pin_dock: true, can_admin: true, pinned_dock, in_folder, file: None });
        cx.spawn(async move |this, cx| {
            let (loc, (can_pin_dock, pinned_dock), can_admin) = cx
                .background_executor()
                .spawn(async move { (startapps::location(&a), crate::dock::own_pins::start_app_dock_state(&a), startapps::can_run_as_admin(&a.id)) })
                .await;
            let _ = this.update(cx, |me, cx| {
                if let Some(m) = me.app_menu.as_mut()
                    && m.app.id == id
                {
                    m.location = loc;
                    m.can_pin_dock = can_pin_dock;
                    m.can_admin = can_admin;
                    m.pinned_dock = pinned_dock;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// A row of the app menu was chosen (clicked, or Enter on it).
    /// A row of the menu in its own window was clicked (`start_menu`): the menu open now says what it does.
    pub(super) fn menu_row(&mut self, row: usize, cx: &mut Context<Self>) {
        if let Some(item) = self.app_menu.as_ref().and_then(|m| m.items().get(row).copied()) {
            self.app_menu_do(item, cx);
        } else if self.power == PowerMenu::Open && let Some(&action) = self.power_items.get(row) {
            self.choose_power(action, cx);
        }
    }

    fn app_menu_do(&mut self, item: AppMenuItem, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        let Some(m) = self.app_menu.take() else { return };
        if let Some(path) = m.file {
            self.file_menu_do(item, path, cx);
            self.quiet();
            cx.notify();
            return;
        }
        // The quiet time starts AFTER the row's work: each of these checks `live()` itself, and with the quiet time set first that
        // check said no, so the menu's rows did nothing at all (issue 76: "when I try to pin an application in the start menu,
        // nothing happens").
        match item {
            AppMenuItem::Pin => self.toggle_pin(&m.app, cx),
            AppMenuItem::PinDock if m.pinned_dock => {
                if let Some(Entry::Item(Item { target: Target::App { id, .. }, .. })) = self.entries.get(self.sel_ix)
                    && id.eq_ignore_ascii_case(&m.app.id)
                {
                    self.detail.pinned_dock = false;
                }
                crate::dock::own_pins::unpin_start_app(m.app, cx);
            }
            AppMenuItem::PinDock => {
                let id = m.app.id.clone();
                let this = cx.entity().downgrade();
                crate::dock::own_pins::pin_start_app_then(m.app, cx, move |pinned, cx| {
                    if !pinned {
                        return;
                    }
                    let _ = this.update(cx, |me, cx| {
                        if let Some(Entry::Item(Item { target: Target::App { id: sel, .. }, .. })) = me.entries.get(me.sel_ix)
                            && sel.eq_ignore_ascii_case(&id)
                        {
                            me.detail.pinned_dock = true;
                        }
                        me.say(t!("Dock'a sabitlendi"), cx);
                        cx.notify();
                    });
                });
            }
            AppMenuItem::Admin => self.launch_app_as_admin(m.app, cx),
            AppMenuItem::OutOfFolder => self.take_out_of_folder(&m.app, cx),
            AppMenuItem::Location => {
                if let Some(p) = m.location {
                    self.show_app_location(p, cx);
                }
            }
            AppMenuItem::DesktopShortcut => Self::desktop_shortcut(m.app),
            // (a document's rows: `file_menu_do`)
            AppMenuItem::Open | AppMenuItem::OpenWith | AppMenuItem::CopyPath | AppMenuItem::Forget | AppMenuItem::Properties => {}
        }
        self.quiet();
        cx.notify();
    }

    /// Where the app menu opens for the keyboard (Menu key, Shift+F10): by the thing the cursor is on, in the panel's coordinates.
    /// Roughly: the menu clamps itself inside the panel.
    fn keyboard_menu_target(&self) -> Option<(AppEntry, Point<Pixels>)> {
        if !self.query.trim().is_empty() {
            return match self.entries.get(self.sel_ix) {
                Some(Entry::Item(Item { target: Target::App { id, name }, .. })) => {
                    Some((AppEntry { id: id.clone(), name: name.clone() }, point(px(PAD + 60.0), px(RESULTS_TOP + 24.0 + self.sel_ix.min(8) as f32 * RESULT_H))))
                }
                _ => None,
            };
        }
        if self.search_home && self.page == Page::Home {
            return self.suggestions.get(self.suggestion_cursor).cloned()
                .map(|app| (app, point(px(PAD + 60.), px(RESULTS_TOP + 60.))));
        }
        match (self.page, self.spot, self.cursor) {
            (Page::Home, Some(Spot::Pin(i)), _) => {
                if self.folder_at(i).is_some() {
                    return None;
                }
                let app = self.pin_cells.get(i).and_then(|&a| self.pin_apps.get(a)).cloned()?;
                let (col, row) = (i % self.dims.cols, (i % self.layout.per_page.max(1)) / self.dims.cols);
                let top = RESULTS_TOP + page::HEAD_H;
                Some((app, point(px(PAD + col as f32 * self.dims.cell + self.dims.cell / 2.0), px(top + row as f32 * page::TILE_H + page::TILE_H / 2.0))))
            }
            (_, _, Some(Cursor::App(j))) => {
                let app = self.apps.get(j).cloned()?;
                Some((app, point(px(PAD + 80.0), px(RESULTS_TOP + page::HEAD_H + PANEL_H / 4.0))))
            }
            _ => None,
        }
    }

    /// Enter (`Open`) or Ctrl+Enter (`ShowInFolder`) on what the cursor or the selection is on.
    fn activate(&mut self, how: How, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        if self.query.trim().is_empty() {
            if self.search_home && self.page == Page::Home {
                if let Some(app) = self.suggestions.get(self.suggestion_cursor).cloned() {
                    self.activate_app(app, how, cx);
                }
                return;
            }
            let app = match (self.page, self.spot, self.cursor) {
                (Page::Home, Some(Spot::Pin(i)), _) if self.folder_at(i).is_some() => {
                    self.open_folder(i, cx);
                    None
                }
                (Page::Home, Some(Spot::Pin(i)), _) => self.pin_cells.get(i).and_then(|&a| self.pin_apps.get(a)).cloned(),
                (Page::Home, Some(Spot::Rec(j)), _) => {
                    self.activate_rec(j, how, cx);
                    None
                }
                (_, _, Some(Cursor::App(j))) => self.apps.get(j).cloned(),
                _ => None,
            };
            if let Some(app) = app {
                self.activate_app(app, how, cx);
            }
            return;
        }
        if self.must_wait() {
            self.pending = Some(how);
            return;
        }
        let Some(entry) = self.entries.get(self.sel_ix).cloned() else { return };
        match entry {
            Entry::StartMain => self.start_main(cx),
            Entry::Item(item) => {
                let engine = cx.global::<Settings>().web_search;
                if keep_search(cx.global::<Settings>().dock_search_history, &self.query, &item.target) {
                    crate::settings::update(cx, |s| crate::workspace::remember_search(&mut s.start_search_history, &self.query));
                }
                match (&item.target, how) {
                    (Target::App { id, name }, how) => {
                        // (the app's use is counted where it is started; the choice for these letters is kept here)
                        if matches!(how, How::Open) {
                            quick_search::remember_pick(&self.query, &item.target);
                        }
                        self.activate_app(AppEntry { id: id.clone(), name: name.clone() }, how, cx);
                        return;
                    }
                    (Target::Path { path, .. }, How::ShowInFolder) => self.show_app_location(path.clone(), cx),
                    (Target::Path { path, dir: true }, How::Open) => {
                        Self::let_it_come_forward();
                        super::actions::run_rustyfiles(vec![path.display().to_string()]);
                        self.finish(cx);
                    }
                    (Target::Path { path, dir: false }, How::Open) => {
                        Self::open_in_shell(path.clone());
                        self.finish(cx);
                    }
                    (Target::Url { url }, _) => {
                        Self::open_in_shell(PathBuf::from(url));
                        self.finish(cx);
                    }
                    (Target::Web { query }, _) => {
                        Self::open_in_shell(PathBuf::from(quick_search::web_url(engine, query)));
                        self.finish(cx);
                    }
                    (Target::Setting { launch, .. }, _) => {
                        // (on the shell thread, as every start from the dock: a worker thread of its own would become an apartment
                        // that never pumps)
                        let launch = launch.clone();
                        Self::let_it_come_forward();
                        std::thread::spawn(move || {
                            super::panel_parts::open_now("start: a settings page could not be opened", move || crate::settings_rows::open(&launch));
                        });
                        self.finish(cx);
                    }
                    (Target::Calc { result }, _) => {
                        cx.write_to_clipboard(ClipboardItem::new_string(result.clone()));
                        self.finish(cx);
                    }
                    // (only the search window offers them)
                    (Target::Command { .. }, _) => {}
                    (Target::RecycleBin, _) => {
                        Self::let_it_come_forward();
                        super::actions::run_rustyfiles(vec!["shell:RecycleBinFolder".to_string()]);
                        self.finish(cx);
                    }
                }
                quick_search::remember_for(&self.query, &item);
            }
        }
    }

    fn activate_app(&mut self, app: AppEntry, how: How, cx: &mut Context<Self>) {
        match how {
            How::Open => self.launch_app(app, cx),
            How::ShowInFolder => {
                // the program's place is found on the shell thread; the panel closes when it is known
                cx.spawn(async move |this, cx| {
                    let a = app.clone();
                    let loc = cx.background_executor().spawn(async move { startapps::location(&a) }).await;
                    let _ = this.update(cx, |me, cx| match loc {
                        Some(p) => me.show_app_location(p, cx),
                        // (a Store app has no program to show; starting it would not be what was asked)
                        None => me.say(t!("Bu uygulamanın klasörü yok"), cx),
                    });
                })
                .detach();
            }
        }
    }

    /// The row "start rustyfiles in the background" was chosen: start it and ask again when it answers on its pipe.
    fn start_main(&mut self, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        super::actions::start_main_in_background();
        self.files_state = Files::Starting;
        self.rebuild_entries();
        self._starter = Some(cx.spawn(async move |this, cx| {
            for _ in 0..MAIN_WAIT_TRIES {
                cx.background_executor().timer(Duration::from_millis(1500)).await;
                let up = cx.background_executor().spawn(async { search_pipe::main_is_running() }).await;
                if up {
                    let _ = this.update(cx, |me, cx| {
                        if me.shown && !me.query.trim().is_empty() {
                            me.request_files(cx);
                            cx.notify();
                        }
                    });
                    return;
                }
            }
            let _ = this.update(cx, |me, cx| {
                if me.files_state == Files::Starting {
                    me.files_state = Files::NoMain;
                    me.rebuild_entries();
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    // ------------------------------------------------------------------ the power menu

    /// Moves the menu to a new state; a question that has just appeared starts its grace period (see `power::yes_counts`).
    fn set_power(&mut self, menu: PowerMenu, cx: &mut Context<Self>) {
        let before = self.power;
        self.power = menu;
        if menu == PowerMenu::Open && before == PowerMenu::Closed {
            self.power_items = power::items(power::hibernate_offered(), power::switch_user_offered());
        }
        if matches!(menu, PowerMenu::Confirming(_)) {
            if before != menu {
                self.power_since = Some(Instant::now());
                self.confirm_yes = false;
                // "Evet" is drawn faint until it counts: drawn again when it starts to
                self._grace = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_millis(power::CONFIRM_GRACE_MS + 20)).await;
                    let _ = this.update(cx, |_, cx| cx.notify());
                }));
            }
        } else {
            self.power_since = None;
            self._grace = None;
        }
        cx.notify();
    }

    /// Whether an "Evet" counts yet.
    fn yes_counts(&self) -> bool {
        self.power_since.is_some_and(|t| power::yes_counts(t.elapsed().as_millis() as u64))
    }

    fn choose_power(&mut self, action: PowerAction, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        let (menu, step) = self.power.choose(action, super::skip_power_confirmation(cx));
        self.quiet();
        self.set_power(menu, cx);
        self.run_power(step, cx);
    }

    fn answer_power(&mut self, yes: bool, cx: &mut Context<Self>) {
        if !self.live() || (yes && !self.yes_counts()) {
            return;
        }
        let (menu, step) = self.power.answer(yes);
        self.quiet();
        self.set_power(menu, cx);
        self.run_power(step, cx);
    }

    fn run_power(&mut self, step: PowerStep, cx: &mut Context<Self>) {
        if let PowerStep::Run(action) = step {
            // the real call, and only here: the user's click (or Enter) on the item, after the question where it has one
            self.run_then_close(|_| t!("Bu işlem yapılamadı. Yeniden deneyin.").to_string(), move || power::perform(action), cx);
        }
        cx.notify();
    }

    // ------------------------------------------------------------------ keys

    /// Tab: the field, then the page button ("Tümü" or "Geri"), then the gear, then the power button; with the field in the island's row
    /// under the content: the gear, the power button, the page button, the field (the order on the screen).
    fn tab(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        use page::TabStop;
        let field_at = field_at(cx);
        let at = if self.page_focus.is_focused(window) {
            TabStop::PageButton
        } else if self.settings_focus.is_focused(window) {
            TabStop::Gear
        } else if self.power_focus.is_focused(window) {
            TabStop::Power
        } else {
            TabStop::Field
        };
        match startkeys::tab_stop(field_at, at, back, self.page_button_drawn) {
            TabStop::Field => self.focus_field(window, cx),
            TabStop::PageButton => window.focus(&self.page_focus, cx),
            TabStop::Gear => window.focus(&self.settings_focus, cx),
            TabStop::Power => window.focus(&self.power_focus, cx),
        }
        cx.notify();
    }

    /// Left and Right belong to the panel and not to the search field: the power question, the letters, a cursor among the pinned apps or
    /// the recommended entries.
    fn takes_sideways(&self) -> bool {
        matches!(self.power, PowerMenu::Confirming(_))
            || self.alphabet.is_some()
            || (self.query.trim().is_empty() && self.page == Page::Home && self.spot.is_some())
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        if !self.open() {
            // a panel on its way out swallows its keys: a second Enter must not start a second thing, a letter must not be typed
            cx.stop_propagation();
            return;
        }
        let m = ev.keystroke.modifiers;
        if ev.is_held && key == "enter" {
            cx.stop_propagation();
            return;
        }
        // a drag is going on: Escape puts everything back, and no other key does anything meanwhile
        if self.drag_active() {
            if key == "escape" {
                self.cancel_drag(cx);
            }
            cx.stop_propagation();
            return;
        }
        self.notice = None;
        let footer = self.page_focus.is_focused(window) || self.settings_focus.is_focused(window) || self.power_focus.is_focused(window);

        // the power menu and the app menu take the keys while they are open
        if self.power != PowerMenu::Closed {
            match (self.power, key) {
                (_, "escape") => {
                    let (menu, _) = self.power.escape();
                    self.set_power(menu, cx);
                    cx.stop_propagation();
                }
                (PowerMenu::Open, "up" | "down") => {
                    self.power_hi = startlist::step_results(self.power_hi, key == "up", self.power_items.len());
                    cx.stop_propagation();
                    cx.notify();
                }
                (PowerMenu::Open, "enter") => {
                    cx.stop_propagation();
                    if let Some(&action) = self.power_items.get(self.power_hi).or(self.power_items.last()) {
                        self.choose_power(action, cx);
                    }
                }
                // the question: the keyboard starts on "Hayır"; Enter answers what it is on
                (PowerMenu::Confirming(_), "left" | "right" | "tab") => {
                    self.confirm_yes = !self.confirm_yes;
                    cx.stop_propagation();
                    cx.notify();
                }
                (PowerMenu::Confirming(_), "enter") => {
                    cx.stop_propagation();
                    self.answer_power(self.confirm_yes, cx);
                }
                _ => {}
            }
            return;
        }
        if let Some(menu) = &self.app_menu {
            let items = menu.items();
            let n = items.len();
            match key {
                "escape" => {
                    self.app_menu = None;
                    cx.stop_propagation();
                    cx.notify();
                }
                "up" | "down" => {
                    self.app_hi = startlist::step_results(self.app_hi.min(n - 1), key == "up", n);
                    cx.stop_propagation();
                    cx.notify();
                }
                "enter" => {
                    cx.stop_propagation();
                    let item = items[self.app_hi.min(n - 1)];
                    self.app_menu_do(item, cx);
                }
                _ => {}
            }
            return;
        }
        // an open folder: Escape closes it; its name field takes the keys while it has them; any other key closes it and does its work
        if let Some(f) = &self.folder {
            let naming = f.input.as_ref().is_some_and(|i| i.read(cx).focus_handle(cx).is_focused(window));
            if key == "escape" {
                cx.stop_propagation();
                self.close_folder(cx);
                if naming {
                    self.focus_field(window, cx);
                }
                return;
            }
            if naming {
                return;
            }
            self.close_folder(cx);
        }
        // the detail pane's keys, while results are shown (Tab into it, its rows, Ctrl+Shift+Enter)
        if !self.query.trim().is_empty() && !self.entries.is_empty() && self.pane_key(key, m, !footer, cx) {
            cx.stop_propagation();
            return;
        }
        if self.alphabet.is_some() && self.alphabet_key(key, m.shift, window, cx) {
            cx.stop_propagation();
            return;
        }
        if !m.control && !m.alt && !m.platform && key == "f4" && self.query.trim().is_empty() && page::letters_offered(self.page, self.overview && !self.search_home) && self.apps_ready {
            self.open_alphabet(window, cx);
            cx.stop_propagation();
            return;
        }
        if key == "tab" {
            cx.stop_propagation();
            self.tab(m.shift, window, cx);
            return;
        }
        // typing from the bottom row's buttons goes to the field: the field takes the focus, and the character that follows is typed
        if footer && ev.keystroke.key_char.is_some() && !m.control && !m.alt && !m.platform && key != "space" && key != "enter" {
            self.focus_field(window, cx);
        }
        let searching = !self.query.trim().is_empty();
        match key {
            "escape" => {
                cx.stop_propagation();
                match page::escape(self.page, self.query.is_empty()) {
                    page::Escape::ClearQuery => {
                        self.reset_query(window, cx);
                        cx.notify();
                    }
                    // (the all-apps page steps back to the home page first; only the home page closes the panel)
                    page::Escape::Back => self.set_page(Page::Home, window, cx),
                    page::Escape::Close => cx.defer(|cx| super::panel::close(CloseCause::Escape, cx)),
                }
            }
            // Backspace on an empty search has nothing to delete: on the all-apps page it goes back
            // (a held key that has just emptied the field does not go on to leave the page)
            "backspace" if !ev.is_held && page::backspace_goes_back(self.page, self.query.is_empty()) => {
                cx.stop_propagation();
                self.set_page(Page::Home, window, cx);
            }
            "menu" | "f10" if key == "menu" || m.shift => {
                cx.stop_propagation();
                if let (true, Page::Home, Some(Spot::Rec(j))) = (self.query.trim().is_empty(), self.page, self.spot) {
                    let top = RESULTS_TOP + 2.0 * page::HEAD_H + self.layout.rows as f32 * page::TILE_H + page::SECTION_GAP;
                    let (col, row) = (j % page::REC_COLS, j / page::REC_COLS);
                    let half = (self.dims.w - 2.0 * PAD) / page::REC_COLS as f32;
                    self.open_rec_menu(j, point(px(PAD + col as f32 * half + 60.0), px(top + (row as f32 + 0.5) * page::REC_ROW_H)), cx);
                } else if let Some((app, at)) = self.keyboard_menu_target() {
                    self.open_menu(app, at, cx);
                }
            }
            "down" | "up" => {
                cx.stop_propagation();
                if searching {
                    self.move_selection(key == "up");
                } else {
                    self.move_cursor(if key == "up" { Move::Up } else { Move::Down }, field_at(cx));
                }
                cx.notify();
            }
            "pagedown" | "pageup" if !searching => {
                cx.stop_propagation();
                self.move_cursor(if key == "pageup" { Move::PageUp } else { Move::PageDown }, field_at(cx));
                cx.notify();
            }
            // left and right are the text field's, except while the cursor is in the pinned grid or the recommended entries
            "left" | "right" if !searching && self.page == Page::Home && (self.spot.is_some() || self.suggestion_cursor.is_some()) => {
                cx.stop_propagation();
                self.move_cursor(if key == "left" { Move::Left } else { Move::Right }, field_at(cx));
                cx.notify();
            }
            // (on a button of the bottom row Enter is the button's: it is clicked by the key's release)
            "enter" if !footer => {
                cx.stop_propagation();
                self.activate(if m.control { How::ShowInFolder } else { How::Open }, cx);
            }
            _ => {}
        }
    }

    /// The keyboard cursor after an arrow or page key: on the home page through the grid and the recommended entries (the grid's page
    /// follows the cursor), on the all-apps page through the list. `field` is where the search field is: the way into the content and
    /// back to the field follows it (`startkeys`).
    fn move_cursor(&mut self, mv: Move, field: FieldAt) {
        if self.search_home && self.page == Page::Home {
            self.suggestion_cursor = self.suggestions.step(self.suggestion_cursor, mv, field);
            if let Some(row) = self.suggestions.row(self.suggestion_cursor) {
                self.suggestion_scroll.scroll_to_item(row);
            }
            return;
        }
        if self.overview && self.page == Page::Home {
            if self.cursor == Some(Cursor::App(0)) && mv == Move::Up && !self.pin_cells.is_empty() {
                let end = page::page_range(self.grid_page, self.layout.per_page, self.pin_cells.len()).end;
                self.spot = end.checked_sub(1).map(|j| Spot::Pin(j / self.dims.cols * self.dims.cols));
                self.cursor = None;
                return;
            }
            let last_pin_row = match self.spot {
                Some(Spot::Pin(i)) => i / self.dims.cols + 1 >= page::page_range(self.grid_page, self.layout.per_page, self.pin_cells.len()).end.div_ceil(self.dims.cols),
                _ => false,
            };
            let from_lower_field = field == FieldAt::Bottom && self.spot.is_none() && matches!(mv, Move::Up | Move::PageUp);
            if self.cursor.is_some() || self.pin_cells.is_empty() || (last_pin_row && mv == Move::Down) || from_lower_field {
                self.spot = None;
                self.move_list_cursor(mv, if last_pin_row { FieldAt::Top } else { field });
                return;
            }
        }
        match self.page {
            Page::Home => {
                let (per, shown) = (self.layout.per_page, self.rec_shown());
                self.spot = startkeys::home_step_in(self.dims.cols, field, self.spot, mv, self.grid_page, per, self.pin_cells.len(), shown);
                if let Some(Spot::Pin(i)) = self.spot {
                    self.grid_page = page::page_of(i, per);
                }
            }
            Page::All => self.move_list_cursor(mv, field),
        }
    }

    fn move_list_cursor(&mut self, mv: Move, field: FieldAt) {
        self.cursor = startkeys::list_step(field, self.cursor, mv, self.apps.len(), self.nearest_app_to_field());
        if let Some(Cursor::App(j)) = self.cursor
            && let Some(row) = startlist::row_of_app(&self.rows, j)
        {
            self.list_scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
    }

    /// The app on the last row of the all-apps list that is fully in view: where Up from a field below the list lands (`startkeys`).
    /// Measured from the list's own scroll state as of the last frame; `None` before the list has been laid out.
    fn nearest_app_to_field(&self) -> Option<usize> {
        let state = self.list_scroll.0.borrow();
        // (`last_item_size.item` is the list's own box as the last layout saw it)
        let viewport = state.last_item_size?.item.height;
        startlist::last_visible_app(&self.rows, -f32::from(state.base_handle.offset().y), f32::from(viewport), ROW_H)
    }

    /// Shows a page ("Tümü", "Geri", Escape, Backspace). The keyboard goes to the field; the all-apps list starts at its top.
    fn set_page(&mut self, to: Page, window: &mut Window, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        self.page = to;
        self.suggestion_cursor = None;
        self.alphabet = None;
        self.spot = None;
        self.cursor = None;
        self.app_menu = None;
        self.folder = None;
        if to == Page::All {
            self.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        self.focus_field(window, cx);
        cx.notify();
    }

    fn open_alphabet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !page::letters_offered(self.page, self.overview) || !self.live() || !self.apps_ready {
            return;
        }
        let cells = startlist::jump_index(&self.rows, self.turkish);
        self.alphabet = Some(cells.iter().position(|(_, row)| row.is_some()).unwrap_or(0));
        self.focus_field(window, cx);
        cx.notify();
    }

    fn close_alphabet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.alphabet = None;
        self.focus_field(window, cx);
        cx.notify();
    }

    fn jump_to_header(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.live() || !matches!(self.rows.get(row), Some(Row::Header(_))) {
            return;
        }
        self.spot = None;
        self.cursor = match self.rows.get(row + 1) { Some(Row::App(i)) => Some(Cursor::App(*i)), _ => None };
        self.close_alphabet(window, cx);
        self.list_scroll.scroll_to_item_strict(row, ScrollStrategy::Top);
    }

    fn alphabet_key(&mut self, key: &str, shift: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(at) = self.alphabet else { return false };
        let cells = startlist::jump_index(&self.rows, self.turkish);
        let step = match key {
            "escape" | "backspace" | "f4" => {
                self.close_alphabet(window, cx);
                return true;
            }
            "enter" | "space" => {
                if let Some((_, Some(row))) = cells.get(at) {
                    self.jump_to_header(*row, window, cx);
                }
                return true;
            }
            "tab" if shift => -1,
            "tab" | "right" => 1,
            "left" => -1,
            "down" => INDEX_COLS as isize,
            "up" => -(INDEX_COLS as isize),
            _ => return false,
        };
        self.alphabet = Some(alphabet_step(&cells, at, step));
        cx.notify();
        true
    }

    // ------------------------------------------------------------------ icons

    fn icon_px(&self, logical: f32) -> u32 {
        (logical * self.icon_scale.max(1.0)).ceil() as u32
    }

    /// The picture for `key` if it has arrived (a first-letter box until then); starts loading it when nobody has.
    fn picture(&mut self, key: String, src: IconSource, name: &str, logical: f32, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let px_size = self.icon_px(logical);
        // (the theme is in the key too: a load that ends after a theme change must not stand for the new theme's icon)
        let key = format!("{key}@{px_size}{}", if self.icon_dark { "" } else { "-light" });
        if let Some(img) = self.icons.get(&key) {
            return gpui::img(img).size(px(logical)).into_any_element();
        }
        if self.icons.start_loading(&key, Instant::now()) {
            let k = key.clone();
            cx.spawn(async move |this, cx| {
                let srcs = vec![src];
                let bgra = cx.background_executor().spawn(async move { icons::load_bgra(&srcs, px_size) }).await;
                let retry = this.update(cx, |me, cx| {
                    let retry = me.icons.finish(&k, bgra.and_then(icons::to_image), Instant::now());
                    cx.notify();
                    retry
                });
                if matches!(retry, Ok(true)) {
                    cx.background_executor().timer(icons::RETRY_AFTER).await;
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
            })
            .detach();
        }
        div()
            .size(px(logical))
            .rounded(px(logical * 0.24))
            .bg(pal.placeholder_fill().hsla())
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(logical * 0.45))
            .child(super::plan::initial(name))
            .into_any_element()
    }

    fn app_picture(&mut self, app: &AppEntry, logical: f32, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        self.picture(format!("app:{}", app.id), IconSource::Packaged(app.id.clone()), &app.name, logical, pal, cx)
    }
}

/// The answer of the main app, from the dock's pipe (called by the host's message loop).
pub fn on_files_reply(line: &str, cx: &mut App) {
    let Some(reply) = search_pipe::decode_reply(line) else { return };
    if let Some(view) = super::panel::view(cx) {
        view.update(cx, |v, cx| v.files_arrived(reply, cx));
    }
}

// ---------------------------------------------------------------------- drawing

impl Render for StartView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // hidden: nothing to build
        if !self.shown {
            return div().size_full().into_any_element();
        }
        let Env { scale, dark: system_dark, .. } = *cx.global::<Env>();
        if (scale - self.icon_scale).abs() > 0.001 || system_dark != self.icon_dark {
            self.icon_scale = scale;
            self.icon_dark = system_dark;
            let evicted = self.icons.clear_returning();
            super::tray_strip::retire(evicted, cx);
        }
        let pal = super::panel::palette(cx);
        let dark = pal.mix < 0.5;
        // The island's glass is growing into this panel (the setting "Paneller adalardan büyüyerek açılsın"): the motion decides what is seen
        // (the glass's shape, the content's opacity, the field's place) and the panel's own 120 ms easing stays out of it.
        let grown = super::grow_host::view_frame(PanelId::START, window, cx);
        // (whether the plain fill is whole: while the glass grows, the engine's own report at this frame decides, not this view's watch,
        // which is up to 50 ms late and used to paint one opaque dark frame at the start of the motion, see `Run::wash`)
        let plain = grown.map_or_else(|| self.popup.as_ref().is_none_or(|g| g.fallback()), |g| g.plain);
        let fill = glass_watch::dock_panel_fill(dark, plain);
        let frame = match (self.anim, grown) {
            (_, Some(_)) => geo::Frame { opacity: 1.0, drop_px: 0.0, done: true },
            (Some((t, opening)), None) => geo::frame(t.elapsed().as_millis() as u32, opening, crate::settings::animations()),
            (None, None) => geo::Frame { opacity: 1.0, drop_px: 0.0, done: true },
        };
        if !frame.done || grown.is_some_and(|g| g.moving) {
            window.request_animation_frame();
        }
        let searching = !self.query.trim().is_empty();
        let theme = theme_of(pal);
        self.page_button_drawn = page::page_button_shown(searching, self.apps_ready);

        let body = if searching {
            self.render_results(pal, theme, cx)
        } else if self.alphabet.is_some() {
            self.render_alphabet(pal, theme, cx)
        } else if self.page == Page::Home && self.search_home && self.apps_ready {
            self.render_suggestions(pal, theme, cx)
        } else if self.page == Page::Home {
            self.render_home(pal, theme, window, cx)
        } else {
            self.render_all(pal, theme, cx)
        };
        let notice = self.notice.clone();
        // While the island's glass has grown into the panel its row stays as it is and the panel's search field stands in it, where the
        // island's own field stands (`grow_head.rs`, drawn below). The room at the top that the field used to take holds a header with the
        // account, the gear and the power button, and the panel's own line and footer are not drawn: the content between the header and
        // the island's row keeps the height it had. The header fades in with the motion's second half (`grow_host.rs`).
        let grown_head = grown.and_then(|g| g.layout.map(|l| (l, g)));
        let top = match grown_head {
            Some((l, g)) => self.render_grown_head(l.head, g.content, pal, theme, cx),
            None => self.render_search_field(pal, crate::seasonal::on_dock(cx), cx).into_any_element(),
        };
        let own_row = grown_head.is_none().then(|| (div().h(px(page::DIVIDER_H)).w_full().bg(pal.separator().hsla()), self.render_footer(pal, theme, cx)));
        // (the grown panel's content stands in the rectangle `grow_head::layout` gives, 24 px under the header; the ordinary panel's
        // follows its field in the flow, with the same 24 px between)
        let rest = v_flex()
            .flex_1()
            .min_h_0()
            .when_some(grown, |d, g| d.opacity(g.content))
            .child(div().flex_1().min_h_0().when(grown_head.is_none(), |d| d.mt(px(page::SECTION_GAP))).child(body))
            .when_some(notice, |d, n| d.child(div().h(px(page::NOTICE_H)).flex_shrink_0().px(px(PAD)).flex().items_center().text_xs().text_color(pal.text_secondary().hsla()).truncate().child(n)))
            .when_some(own_row, |d, (line, footer)| d.child(line).child(footer));
        // the panel's search field in the island's row, and the hairline over the row (the right island's panels have the same)
        let row_field = grown_head.map(|(l, g)| {
            let scale = super::panel::left_view(cx).map_or(1.0, |left| left.read(cx).search_scale(window));
            self.render_row_field(l, g.field_alpha, g.grow, scale, pal, cx)
        });
        let row_line = grown.and_then(|g| super::grow_view::hairline(&g, pal));
        let content = match grown_head {
            Some((l, _)) => {
                let [x, y, w, h] = l.content;
                div().size_full().relative().child(top).child(rest.absolute().left(px(x)).top(px(y)).w(px(w)).h(px(h))).into_any_element()
            }
            None => v_flex().size_full().when(grown.is_none(), |d| d.opacity(frame.opacity).mt(px(frame.drop_px))).child(top).child(rest).into_any_element(),
        };
        // the plain fill: the whole window as an ordinary panel; the glass's own rectangle while it grows (the window is bigger than that)
        // (it comes in with the growth: the island's glass has none, so the first and the last frame carry no step in the tone)
        let wash = grown.map(|g| div().absolute().left(px(g.wash[0])).top(px(g.wash[1])).w(px(g.wash[2])).h(px(g.wash[3])).rounded(px(g.wash_radius)).bg(fill.opacity(g.wash_alpha)));
        // the panel's own part of the window: all of it, or, while the island's glass has grown into it, what is above the island's row
        let extra = grown.map_or(0.0, |g| g.extra_bottom);
        self.ensure_folder_field(window, cx);
        let overlays = self.render_overlays(pal, window, cx);
        // an app held for a drag follows the pointer, over everything
        let ghost = self.render_ghost(pal, cx);
        let drag_listeners = self.drag_listeners(cx);

        let font = super::host::dock_font(cx);
        div()
            .id("start-panel")
            .relative()
            .size_full()
            .when_some(font, |d, f| d.font_family(f))
            .when(grown.is_none(), |d| d.bg(fill))
            .text_color(pal.text().hsla())
            .text_size(px(13.))
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| this.on_key(ev, window, cx)))
            // The field binds Left and Right to its own caret, and a key that a binding took never reaches `capture_key_down`: with a pinned
            // app picked by Down, the two moved the caret of the empty field and the cursor stayed where it was.
            .capture_action(cx.listener(|this, edit: &rf_ui::input::Edit, window, cx| {
                let rf_ui::input::Edit::Move { key: key @ ("left" | "right"), extend: false } = *edit else { return };
                if this.takes_sideways() {
                    let keystroke = gpui::Keystroke { key: key.into(), ..Default::default() };
                    this.on_key(&KeyDownEvent { keystroke, is_held: false, prefer_character_input: false }, window, cx);
                }
            }))
            // a click anywhere in the panel leaves the keyboard in the field: typing goes there wherever the click was
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.focus_field(window, cx)))
            .children(wash)
            .child(div().absolute().top_0().left_0().right_0().bottom(px(extra)).child(content))
            // (the island's row is in the part the content leaves; the menus and their backdrops come after it, over all of it)
            .children(row_line)
            .children(row_field)
            .child(div().absolute().inset_0().children(overlays))
            .child(drag_listeners)
            .children(ghost)
            .into_any_element()
    }
}

/// Where the panel's search field is now: in the island's row under the content while the glass has grown out of the island, else at
/// the top of the panel.
fn field_at(cx: &App) -> FieldAt {
    startkeys::field_at(super::grow_host::field_in_row(cx))
}

/// The empty field's text: the panel's own sentence at the top; in the island's row the island's own word (that row reads "Ara" with
/// the panel closed, and the sentence is wider than the pill's room for text).
fn placeholder_for(field: FieldAt) -> &'static str {
    match field {
        FieldAt::Top => t!("Uygulama, dosya ya da web'de ara"),
        FieldAt::Bottom => t!("Ara"),
    }
}

/// The app's palette for the panel's tone (its selection fill, accent and accent pill are used for the keyboard cursor, like every list).
fn theme_of(pal: Palette) -> ThemePalette {
    let dark = pal.mix < 0.5;
    if super::look::follows_app_theme() {
        super::look::app_theme(dark)
    } else if dark {
        ThemePalette::dark()
    } else {
        ThemePalette::light()
    }
}

impl StartView {
    /// With a query: the rows of the quick search, sectioned.
    fn render_results(&mut self, pal: Palette, theme: ThemePalette, cx: &mut Context<Self>) -> AnyElement {
        let (hover, sel_fill) = (pal.hover_fill().hsla(), theme.selection);
        let (secondary, tertiary) = (pal.text_secondary().hsla(), pal.text_secondary().hsla());
        let entries = self.entries.clone();
        // (a row's own padding is 10 px: the text lines up with the pages' content; the pane stands at the list's right, so the list
        // keeps only a little room on that side)
        let mut list = v_flex().pl(px(PAD - 10.0)).pr(px(8.)).pb(px(8.));
        let mut last: Option<Section> = None;
        let (mut child, mut selected_child) = (0usize, 0usize);
        for (ix, entry) in entries.iter().enumerate() {
            let section = match entry {
                Entry::Item(i) => i.section,
                Entry::StartMain => Section::Files,
            };
            if section == Section::Calc {
                // (a sum's answer has no header, as in the quick search)
                list = list.pt(px(8.));
            } else if last != Some(section) {
                last = Some(section);
                list = list.child(div().px(px(10.)).pt(px(10.)).pb(px(4.)).text_xs().text_color(tertiary).child(quick_search::section_title(section)));
                child += 1;
            }
            if ix == self.sel_ix {
                selected_child = child;
            }
            child += 1;
            let sel = ix == self.sel_ix;
            let (title, detail, icon): (SharedString, String, AnyElement) = match entry {
                Entry::StartMain => (
                    t!("Dosyaları aramak için rustyfiles'ı arka planda başlat").into(),
                    t!("Dosya dizini ana uygulamada tutulur; 10 dakika aranmazsa kendiliğinden kapanır").to_string(),
                    Icon::new(L::HardDrive).size(icon::XL).text_color(secondary).into_any_element(),
                ),
                Entry::Item(item) => {
                    let title: SharedString = match &item.target {
                        Target::Web { query } => format!("\u{201c}{query}\u{201d} {}", t!("için webde ara")).into(),
                        _ => item.title.clone().into(),
                    };
                    let icon = match &item.target {
                        Target::App { id, name } => self.app_picture(&AppEntry { id: id.clone(), name: name.clone() }, 28.0, pal, cx),
                        Target::Path { path, .. } => self.picture(format!("file:{}", path.to_string_lossy().to_lowercase()), IconSource::File(path.clone()), &item.title, 28.0, pal, cx),
                        Target::Url { .. } => Icon::new(L::Globe).size(icon::XL).text_color(secondary).into_any_element(),
                        Target::Web { .. } => Icon::new(L::Search).size(icon::XL).text_color(secondary).into_any_element(),
                        Target::Setting { .. } => Icon::new(L::Settings).size(icon::XL).text_color(secondary).into_any_element(),
                        Target::Calc { .. } => Icon::new(L::Copy).size(icon::XL).text_color(secondary).into_any_element(),
                        Target::Command { does } => Icon::new(does.icon()).size(icon::XL).text_color(secondary).into_any_element(),
                        Target::RecycleBin => Icon::new(L::Trash).size(icon::XL).text_color(secondary).into_any_element(),
                    };
                    (title, item.detail.clone(), icon)
                }
            };
            let app_for_menu = match entry {
                Entry::Item(Item { target: Target::App { id, name }, .. }) => Some(AppEntry { id: id.clone(), name: name.clone() }),
                _ => None,
            };
            let mut row = rf_ui::a11y::option(h_flex().id(("start-result", ix)), title.clone(), sel)
                .group("start-result")
                .relative()
                .h(px(RESULT_H))
                .px(px(10.))
                .gap_3()
                .items_center()
                .rounded(px(8.))
                .cursor_pointer()
                .when(sel, |d| d.bg(sel_fill).child(theme::selection_pill(&theme)))
                .when(!sel, |d| d.hover(move |s| s.bg(hover)))
                .child(div().size(px(28.)).flex_shrink_0().flex().items_center().justify_center().child(icon))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_sm().truncate().child(title.clone()))
                        .when(!detail.is_empty(), |d| d.child(div().text_xs().text_color(tertiary).truncate().child(detail))),
                )
                // The small arrow at the row's end: this row's details beside the list, without opening it (a click on the row itself
                // opens it). It shows on the row under the pointer and stays on the selected one, pointing at the pane.
                .child(
                    rf_ui::a11y::button(div().id(("start-result-more", ix)), title.clone())
                        .size(px(24.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(6.))
                        .opacity(if sel { 1.0 } else { 0.0 })
                        .group_hover("start-result", |s| s.opacity(1.0))
                        .when(!sel, |d| d.hover(move |s| s.bg(hover)))
                        .child(Icon::new(L::ChevronRight).size(icon::SM).text_color(tertiary))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.selection = Selection::at(&this.entries, ix);
                            this.sel_ix = ix;
                            this.pending = None;
                            cx.notify();
                        })),
                )
                .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                    this.selection = Selection::at(&this.entries, ix);
                    this.sel_ix = ix;
                    this.pending = None;
                    this.activate(if ev.modifiers().control { How::ShowInFolder } else { How::Open }, cx);
                }));
            if let Some(app) = app_for_menu {
                row = row.on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| this.open_menu(app.clone(), ev.position, cx)));
            }
            list = list.child(row);
        }
        if std::mem::take(&mut self.reveal_results) {
            self.results_scroll.scroll_to_item(selected_child);
        }
        // Ctrl+Enter does something for a file or folder, and for an app that has a program to show; for the rest it is not offered
        let can_show = matches!(self.entries.get(self.sel_ix), Some(Entry::Item(Item { target: Target::Path { .. } | Target::App { .. }, .. })));
        let note = search::note(self.files_state).map(|n| match n {
            Note::IndexBuilding => t!("Dosya dizini hazırlanıyor: bazı dosyalar henüz çıkmayabilir"),
            Note::IndexOff => t!("Dosya araması kapalı: Ayarlar'da ad dizinini açın"),
            Note::MainStarting => t!("Ana uygulama başlatılıyor: dosyalar birazdan gelir"),
        });
        // the selected result's details beside the list (`start_pane.rs`); nothing beside an empty list
        let pane = (!entries.is_empty()).then(|| self.render_pane(pal, theme, cx));
        let has_pane = pane.is_some();
        v_flex()
            .size_full()
            .when_some(note, |d, n| d.child(div().px(px(PAD)).pt(px(8.)).text_xs().text_color(tertiary).child(n)))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .child(
                        div()
                            .id("start-results")
                            .h_full()
                            .when(has_pane, |d| d.w(px(rf_win::dock::startpane::list_w(self.dims.w))).flex_shrink_0())
                            .when(!has_pane, |d| d.flex_1())
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.results_scroll)
                            .child(list),
                    )
                    .when_some(pane, |d, pane| d.child(div().h_full().flex_1().min_w_0().border_l_1().border_color(pal.separator().hsla()).child(pane))),
            )
            .when(!entries.is_empty(), |d| {
                d.child(
                    h_flex()
                        .h(px(30.))
                        .px(px(PAD))
                        .gap_4()
                        .items_center()
                        .border_t_1()
                        .border_color(pal.separator().hsla())
                        .text_xs()
                        .text_color(tertiary)
                        .child(t!("Enter: aç"))
                        .child(t!("Tab: eylemler"))
                        .when(can_show, |d| d.child(t!("Ctrl+Enter: klasörde göster")))
                        .child(t!("Esc: temizle")),
                )
            })
            .into_any_element()
    }

    /// The power menu and the app menu, drawn over the panel with a backdrop that closes them. They are placed from the panel's real
    /// size (its window is shorter than the design size on a small screen), the power menu from the bottom edge.
    fn render_overlays(&mut self, pal: Palette, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = Vec::new();
        // (the menu that gets the window with a glass of its own; the panel then draws only what closes it)
        let (own_window, mut menu) = (super::start_menu::wanted(), None);
        let dark = pal.mix < 0.5;
        let menu_fill = glass_watch::dock_panel_fill(dark, true);
        let (hover, pressed) = (pal.hover_fill().hsla(), pal.pressed_fill().hsla());
        let text = pal.text().hsla();
        let border = pal.separator().hsla();
        let size = window.viewport_size();
        // (the window is taller than the panel by the gap and the island's row while the island's glass has grown into it)
        let extra_bottom = super::grow_host::extra_bottom(cx);
        let (view_w, view_h) = (f32::from(size.width), f32::from(size.height) - extra_bottom);
        // the power menu opens just over its button in the panel's own bottom row, or just under it in the header while the glass has grown
        let head = super::grow_host::head_layout(cx).map(|l| l.head);
        let power_right = head.map_or(PAD, |h| h.side);
        let item = move |id: (&'static str, usize), icon: L, label: &'static str, hot: bool| {
            rf_ui::a11y::menu_item(h_flex().id(id), label, true, None, None, hot)
                .h(px(MENU_ROW))
                .px(px(10.))
                .gap_3()
                .items_center()
                .rounded(theme::RADIUS_SM)
                .cursor_pointer()
                .text_sm()
                .when(hot, |d| d.bg(pressed))
                .when(!hot, |d| d.hover(move |s| s.bg(hover)))
                .child(Icon::new(icon).size(icon::MD).text_color(text))
                .child(label)
        };
        let dismiss = dismiss_listener;
        let backdrop = backdrop_of;
        // ---- the open folder (under the app menu, which an app in it opens)
        out.extend(self.render_folder(pal, view_w, view_h, window, cx));

        // A menu as wide as its longest row, never narrower than it was and never wider than the panel: a longer translation ran
        // out of the fixed width (Discord, 2026-12-09: Russian "Run as administrator" in a pinned app's menu).
        let (row_px, mut row_style) = (rems(0.875).to_pixels(window.rem_size()), window.text_style());
        if let Some(fam) = super::host::dock_font(cx) {
            row_style.font_family = fam.into();
        }
        let fit_w = |labels: &[&str], at_least: f32| -> f32 {
            let widest = labels
                .iter()
                .map(|l| f32::from(window.text_system().layout_line(*l, row_px, &[row_style.to_run(l.len())], None).width))
                .fold(0.0f32, f32::max);
            // the column's padding, the row's padding, the icon and the gap beside it
            (widest + 2.0 * 6.0 + 2.0 * 10.0 + 16.0 + 12.0 + 2.0).max(at_least).min((view_w - 16.0).max(at_least))
        };

        // ---- the app menu
        if let Some(m) = &self.app_menu {
            let pinned = self.pins.is_pinned(&m.app.id);
            let dock_pinned = m.pinned_dock;
            let items = m.items();
            let label_of = |it: AppMenuItem| match it {
                AppMenuItem::Pin if pinned => (L::PinOff, t!("Sabitlemeyi kaldır")),
                AppMenuItem::Pin => (L::Pin, t!("Başlat'a sabitle")),
                AppMenuItem::PinDock if dock_pinned => (L::PinOff, t!("Dock'tan kaldır")),
                AppMenuItem::PinDock => (L::Pin, t!("Dock'a sabitle")),
                AppMenuItem::Admin => (L::ShieldCheck, t!("Yönetici olarak çalıştır")),
                AppMenuItem::Location => (L::FolderOpen, t!("Dosya konumunu aç")),
                AppMenuItem::OutOfFolder => (L::LogOut, t!("Klasörden çıkar")),
                AppMenuItem::DesktopShortcut => (L::Link, t!("Masaüstünde kısayol oluştur")),
                AppMenuItem::Open => (L::SquareArrowOutUpRight, t!("Aç")),
                AppMenuItem::OpenWith => (L::AppWindow, t!("Birlikte aç…")),
                AppMenuItem::CopyPath => (L::ClipboardCopy, t!("Yolu kopyala")),
                AppMenuItem::Forget => (L::ListX, t!("Son kullanılanlardan kaldır")),
                AppMenuItem::Properties => (L::Info, t!("Özellikler")),
            };
            let menu_w = fit_w(&items.iter().map(|&it| label_of(it).1).collect::<Vec<_>>(), MENU_W);
            let h = items.len() as f32 * MENU_ROW + 12.0;
            let x = f32::from(m.at.x).min(view_w - menu_w - 8.0).max(8.0);
            let y = f32::from(m.at.y).min(view_h - h - 8.0).max(8.0);
            let hi = self.app_hi.min(items.len().saturating_sub(1));
            out.push(backdrop(cx).into_any_element());
            let mut col = v_flex()
                .id("start-app-menu")
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(menu_w))
                .p(px(6.))
                .rounded(theme::RADIUS)
                .bg(menu_fill)
                .border_1()
                .border_color(border)
                .shadow_lg()
                .occlude();
            if own_window {
                menu = Some(super::start_menu::Menu { rows: items.iter().map(|&it| label_of(it)).collect(), hot: hi, at: (x, y, menu_w) });
            } else {
                for (i, it) in items.into_iter().enumerate() {
                    let (icon, label) = label_of(it);
                    col = col.child(item(("m", i), icon, label, i == hi).on_click(cx.listener(move |this, _, _, cx| this.app_menu_do(it, cx))));
                }
                out.push(col.into_any_element());
            }
        }

        // ---- the power menu, above the power button at the bottom right
        match self.power {
            PowerMenu::Closed => {}
            PowerMenu::Confirming(action) => {
                // The question is in the middle of the panel, not where the menu's rows were: it appears under the pointer that chose
                // "Yeniden başlat" or "Bilgisayarı kapat", and a second click of a double click must not land on its "Evet".
                // (And "Evet" does not count for the first moments in any case: `power::yes_counts`.)
                let counts = self.yes_counts();
                let yes_on = self.confirm_yes;
                let field = pal.field_fill().hsla();
                let answer = |id: &'static str, label: &'static str, yes: bool, hot: bool, faint: bool, cx: &mut Context<Self>| {
                    rf_ui::a11y::menu_button(div().id(id), label, !faint)
                        .flex_1()
                        .h(px(34.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(theme::RADIUS_SM)
                        .bg(if hot { pressed } else { field })
                        .when(faint, |d| d.opacity(0.45))
                        .when(!faint, |d| d.cursor_pointer().hover(move |s| s.bg(pressed)))
                        .child(label)
                        .on_click(cx.listener(move |this, _, _, cx| this.answer_power(yes, cx)))
                };
                let no_button = answer("power-no", t!("Hayır"), false, !yes_on, false, cx);
                let yes_button = answer("power-yes", t!("Evet"), true, yes_on, !counts, cx);
                out.push(
                    div()
                        .id("start-power-confirm")
                        .absolute()
                        .inset_0()
                        // (in the middle of the panel's own part of the window, not of the glass's bottom row)
                        .bottom(px(extra_bottom))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(MouseButton::Left, dismiss(cx))
                        .on_mouse_down(MouseButton::Right, dismiss(cx))
                        .child(
                            v_flex()
                                .id("start-power-menu")
                                .w(px(MENU_W + 24.0))
                                .p(px(14.))
                                .gap_2()
                                .rounded(theme::RADIUS)
                                .bg(menu_fill)
                                .border_1()
                                .border_color(border)
                                .shadow_lg()
                                .occlude()
                                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(power_label(action)))
                                .child(div().text_sm().child(t!("Emin misiniz?")))
                                .child(h_flex().gap_2().mt(px(4.)).child(no_button).child(yes_button)),
                        )
                        .into_any_element(),
                );
            }
            PowerMenu::Open => {
                out.push(backdrop(cx).into_any_element());
                let w = fit_w(&self.power_items.iter().map(|&a| power_label(a)).collect::<Vec<_>>(), MENU_W);
                let mut col = v_flex()
                    .id("start-power-menu")
                    .absolute()
                    .right(px(power_right))
                    .map(|d| match head {
                        Some(h) => d.top(px(h.power_menu_top())),
                        None => d.bottom(px(BOTTOM_H + 6.0)),
                    })
                    .w(px(w))
                    .p(px(6.))
                    .rounded(theme::RADIUS)
                    .bg(menu_fill)
                    .border_1()
                    .border_color(border)
                    .shadow_lg()
                    .occlude();
                if own_window {
                    let y = match head {
                        Some(h) => h.power_menu_top(),
                        None => f32::from(size.height) - BOTTOM_H - 6.0 - super::start_menu::Menu::height(self.power_items.len()),
                    };
                    let rows = self.power_items.iter().map(|&a| (power_icon(a), power_label(a))).collect();
                    menu = Some(super::start_menu::Menu { rows, hot: self.power_hi, at: (f32::from(size.width) - power_right - w, y, w) });
                } else {
                    for (i, action) in self.power_items.clone().into_iter().enumerate() {
                        col = col.child(item(("p", i), power_icon(action), power_label(action), i == self.power_hi).on_click(cx.listener(move |this, _, _, cx| this.choose_power(action, cx))));
                    }
                    out.push(col.into_any_element());
                }
            }
        }
        // (not once the panel is on its way out: the menu goes first)
        super::start_menu::sync(menu.filter(|_| !self.closing), cx.weak_entity(), self.hwnd, window.scale_factor(), dark, cx);
        out
    }
}

/// A mouse press outside a menu or the question: it goes away (and the click is not passed on to what lies under it).
fn dismiss_listener(cx: &mut Context<StartView>) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
    cx.listener(|this: &mut StartView, _: &MouseDownEvent, _, cx| {
        this.app_menu = None;
        this.quiet();
        this.set_power(PowerMenu::Closed, cx);
        cx.stop_propagation();
        cx.notify();
    })
}

fn backdrop_of(cx: &mut Context<StartView>) -> Stateful<Div> {
    div().id("start-overlay-backdrop").absolute().inset_0().on_mouse_down(MouseButton::Left, dismiss_listener(cx)).on_mouse_down(MouseButton::Right, dismiss_listener(cx))
}

pub(super) fn power_label(a: PowerAction) -> &'static str {
    match a {
        PowerAction::Lock => t!("Kilitle"),
        PowerAction::Sleep => t!("Uyku"),
        PowerAction::Hibernate => t!("Hazırda beklet"),
        PowerAction::SwitchUser => t!("Kullanıcı değiştir"),
        PowerAction::SignOut => t!("Oturumu kapat"),
        PowerAction::Restart => t!("Yeniden başlat"),
        PowerAction::Shutdown => t!("Bilgisayarı kapat"),
    }
}

pub(super) fn power_icon(a: PowerAction) -> L {
    match a {
        PowerAction::Lock => L::Lock,
        PowerAction::Sleep => L::Moon,
        PowerAction::Hibernate => L::Snowflake,
        PowerAction::SwitchUser => L::Users,
        PowerAction::SignOut => L::LogOut,
        PowerAction::Restart => L::RotateCw,
        PowerAction::Shutdown => L::Power,
    }
}

#[cfg(test)]
mod tests {
    // (not `super::*`: gpui's own `test` attribute would come with it)
    use super::{AppMenu, AppMenuItem, AUTO_START_EVERY, CELL_W, FieldAt, PAD, PANEL_H, PANEL_W, PowerAction, QUIET, acts, auto_start_due, pins_path, placeholder_for, power_icon, power_label, startpins};
    use crate::t;
    use std::time::{Duration, Instant};

    #[test]
    fn alphabet_arrows_wrap_in_the_same_column_even_with_a_short_last_row() {
        use super::{startlist, Row, INDEX_COLS, alphabet_step};
        let down = INDEX_COLS as isize;
        for (turkish, last) in [(false, "Y"), (true, "W")] {
            let rows = ["#", "A", "B", last, "Z"].map(|c| Row::Header(c.into()));
            let cells = startlist::jump_index(&rows, turkish);
            let index = |row| cells.iter().position(|(_, r)| *r == Some(row)).unwrap();
            assert_eq!(alphabet_step(&cells, index(1), -down), index(3));
            assert_eq!(alphabet_step(&cells, index(3), down), index(1));
            let sparse = startlist::jump_index(&rows[..3], turkish);
            assert_eq!(alphabet_step(&sparse, index(1), down), index(2));
            assert_eq!(alphabet_step(&sparse, index(1), -down), index(0));
        }
    }

    /// Typing in Start with no rustyfiles running starts one without a window for the files, at once the first time and then not
    /// more than once a minute (one that cannot start is not started again at every keystroke).
    #[test]
    fn only_local_result_choices_go_in_the_opt_in_start_history() {
        use super::{Target, keep_search};
        let app = Target::App { id: "test".into(), name: "Test".into() };
        assert!(!keep_search(false, "test", &app));
        assert!(!keep_search(true, "  ", &app));
        assert!(!keep_search(true, "a\nb", &app));
        assert!(!keep_search(true, &"x".repeat(257), &app));
        assert!(keep_search(true, "test", &app));
        assert!(keep_search(true, "text", &Target::Path { path: "text.txt".into(), dir: false }));
        assert!(!keep_search(true, "private", &Target::Web { query: "private".into() }));
        assert!(!keep_search(true, "url", &Target::Url { url: "https://example.org/".into() }));
        assert!(!keep_search(true, "1+1", &Target::Calc { result: "2".into() }));
    }

    #[test]
    fn the_dock_starts_rustyfiles_for_the_files_at_once_and_then_at_most_once_a_minute() {
        let now = Instant::now();
        assert!(auto_start_due(None, now));
        assert!(!auto_start_due(Some(now), now + Duration::from_secs(5)));
        assert!(auto_start_due(Some(now), now + AUTO_START_EVERY));
    }

    fn menu(location: Option<&str>) -> AppMenu {
        AppMenu { app: rf_win::apps::App { name: "Paint".into(), id: "p!App".into() }, at: gpui::point(gpui::px(0.), gpui::px(0.)), location: location.map(Into::into), can_pin_dock: true, can_admin: true, pinned_dock: false, in_folder: false, file: None }
    }

    /// The field in the island's row shows the word the island's own field shows (a long sentence was cut mid-word in the 220 unit pill:
    /// 32 letters at 14 units need about 200 of the 174 units left for the text); at the top of the panel it keeps its own sentence.
    #[test]
    fn the_field_in_the_islands_row_has_the_islands_word_and_the_one_at_the_top_its_sentence() {
        assert_eq!(placeholder_for(FieldAt::Bottom), t!("Ara"));
        assert_eq!(placeholder_for(FieldAt::Top), t!("Uygulama, dosya ya da web'de ara"));
        // the word fits the room the pill leaves for text at the widest letters the font has (14 units each), the sentence does not
        let room = crate::dock::plan::SEARCH_TEXT_ROOM;
        assert!(placeholder_for(FieldAt::Bottom).chars().count() as f32 * 14.0 <= room);
        assert!(t!("Uygulama, dosya ya da web'de ara").chars().count() as f32 * 7.0 > room, "the sentence needs more than the room even at 7 units a letter");
    }

    #[test]
    fn the_app_menu_offers_the_folder_only_when_the_shell_found_a_program() {
        assert_eq!(menu(None).items(), [AppMenuItem::Pin, AppMenuItem::PinDock, AppMenuItem::Admin, AppMenuItem::DesktopShortcut]);
        assert_eq!(menu(Some(r"C:\Windows\mspaint.exe")).items(), [AppMenuItem::Pin, AppMenuItem::PinDock, AppMenuItem::Admin, AppMenuItem::Location, AppMenuItem::DesktopShortcut]);
        let mut m = menu(None);
        m.in_folder = true;
        assert_eq!(m.items(), [AppMenuItem::Pin, AppMenuItem::PinDock, AppMenuItem::OutOfFolder, AppMenuItem::Admin, AppMenuItem::DesktopShortcut], "an app in a folder can be taken out");
        let mut unpinnable = menu(None);
        unpinnable.can_pin_dock = false;
        assert_eq!(unpinnable.items(), [AppMenuItem::Pin, AppMenuItem::Admin, AppMenuItem::DesktopShortcut], "an app that cannot be pinned hides PinDock");
        let mut boxed = menu(None);
        boxed.can_admin = false;
        assert_eq!(boxed.items(), [AppMenuItem::Pin, AppMenuItem::PinDock, AppMenuItem::DesktopShortcut], "Calculator cannot run as administrator");
    }

    #[test]
    fn a_recommended_document_has_its_own_rows() {
        let mut m = menu(None);
        m.file = Some(r"C:\Docs\a.txt".into());
        assert_eq!(m.items(), [AppMenuItem::Open, AppMenuItem::OpenWith, AppMenuItem::Location, AppMenuItem::CopyPath, AppMenuItem::Forget, AppMenuItem::Properties]);
    }

    #[test]
    fn a_panel_on_its_way_out_or_just_after_a_menu_click_does_nothing_on_a_second_click() {
        let now = Instant::now();
        // an ordinary click
        assert!(acts(true, false, now, now));
        // the panel is hidden, or a choice was made and it is closing: a double click starts nothing twice
        assert!(!acts(false, false, now, now));
        assert!(!acts(true, true, now, now));
        // a menu item was clicked a moment ago: the second click of the double click is not a click on what lies under the menu
        let quiet = now + QUIET;
        assert!(!acts(true, false, now, quiet));
        assert!(!acts(true, false, now + QUIET - Duration::from_millis(1), quiet));
        assert!(acts(true, false, quiet, quiet));
    }

    #[test]
    fn every_power_item_has_its_own_label_and_picture() {
        let labels: std::collections::HashSet<_> = PowerAction::ALL.iter().map(|a| power_label(*a)).collect();
        assert_eq!(labels.len(), PowerAction::ALL.len());
        let icons: std::collections::HashSet<_> = PowerAction::ALL.iter().map(|a| format!("{:?}", power_icon(*a))).collect();
        assert_eq!(icons.len(), PowerAction::ALL.len());
    }

    #[test]
    fn the_pin_file_lives_in_the_config_folder() {
        let p = pins_path().unwrap();
        assert_eq!(p.file_name().unwrap(), startpins::FILE);
    }

    #[test]
    fn the_panels_size_is_the_design_size() {
        assert_eq!((PANEL_W, PANEL_H), (642.0, 720.0));
        // the grid is six cells wide inside the padding
        assert!((CELL_W * 6.0 + 2.0 * PAD - PANEL_W).abs() < 0.001);
        assert_eq!(PAD, 28.0);
    }
}
