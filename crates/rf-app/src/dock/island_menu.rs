//! The dock's menu for a right click on an island (first the right island's; then, a Discord request of 2026-11-28, the empty glass of
//! the middle and the left one too: "the dock's quick operations ... instead of having to open the settings (such as adjusting the
//! auto-hide, fixing the icon position)"): what a right click on it offers (a Discord request, 2026-11-28: the input language "TUR" should be
//! hideable from the island's own right-click menu, and a right click on it should offer that too).
//!
//! WHERE THE CLICK WAS decides the rows ([`items`]), as on Windows' taskbar, where the empty bar, the clock and each symbol have
//! their own menu:
//! * the empty glass: Task Manager and "Masaüstünü göster" (with its shortcut, a double click on the empty glass), which of the
//!   island's own symbols are shown (ticks), the "Show desktop" strip and the tray's two layouts (ticks), and the dock's settings;
//! * one of the island's own symbols: the Windows Settings page it belongs to and "hide this symbol" (the volume symbol's menu,
//!   only with its switch on, has the sound settings and the volume mixer, as Windows' own right click on its sound symbol does;
//!   off, its right click keeps opening the output devices straight away);
//! * the clock: the date and time settings; the bell: the notification settings.
//!
//! A hidden symbol comes back from the empty glass's menu, so hiding one never needs a trip to the Settings window.
//!
//! THE WINDOW is the app menu's kind (`app_menu.rs`): made at the first right click and kept hidden afterwards, shown above the click
//! on glass, activated (arrows, Home, End, Enter, Escape), put away on Escape, a click outside, another window in front, a full-screen
//! application or a changed layout, and when a row was chosen.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};
use rf_win::dock::layout::Rect;
use rf_win::dock::panel::{self as geo, CloseCause};
use rf_win::dock::preview as place;
use rf_win::dock::status_order::{self, Status};

use super::backdrop::IslandGlass;
use super::host::{self, MonId};
use super::popup_win;
use crate::glass_watch::{self, PopupGlass};
use crate::settings::DockMagnify;
use crate::t;

pub const WIDTH: f32 = 268.0;
const ROW_H: f32 = 32.0;
const HEADER_H: f32 = 26.0;
const SEPARATOR_H: f32 = 9.0;
const PAD: f32 = 6.0;
/// The list of input methods (a click on the input language), drawn as Windows 11's own list on its taskbar: wider, a title with
/// the shortcut that also switches, two lines a row (the language, then the IME or the layout), the one in use marked with the accent.
const METHODS_W: f32 = 300.0;
const METHOD_H: f32 = 52.0;
const METHODS_HEAD_H: f32 = 40.0;

/// How often an open menu looks at the foreground and the mouse (the app menu's rate).
const WATCH_EVERY: Duration = Duration::from_millis(50);

/// A list the watch put away this short a time before a press was put away by that press (the message of a press can wait for a frame
/// or two; two presses of a person are further apart).
const SAME_PRESS: Duration = Duration::from_millis(100);

// ---------------------------------------------------------------- the rows (pure)

/// What the right click was on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot {
    /// The glass between and around the controls (or the "Show desktop" strip).
    Glass,
    Status(Status),
    Clock,
    Bell,
    /// The Recycle Bin's icon on the middle island (discussion 1439: empty it from the Dock).
    RecycleBin,
    /// The Downloads folder's icon on the middle island.
    Downloads,
    /// Task Manager's icon on the middle island (PR #583's option).
    TaskManager,
}

/// A page of Windows' Settings (or Windows Security) a row opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Language,
    Network,
    Sound,
    VolumeMixer,
    Power,
    Security,
    DateTime,
    Notifications,
}

impl Page {
    pub fn uri(self) -> &'static str {
        match self {
            Page::Language => "ms-settings:regionlanguage",
            Page::Network => "ms-settings:network",
            Page::Sound => "ms-settings:sound",
            Page::VolumeMixer => "ms-settings:apps-volume",
            Page::Power => "ms-settings:powersleep",
            Page::Security => "windowsdefender:",
            Page::DateTime => "ms-settings:dateandtime",
            Page::Notifications => "ms-settings:notifications",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    TaskManager,
    /// Minimizes every window (again: brings them back); its shortcut, a double click on the empty glass, is written beside it.
    ShowDesktop,
    /// One of the island's own symbols, ticked while it is shown.
    Shown(Status),
    /// The "Show desktop" strip after the bell, ticked while it is there.
    DesktopStrip,
    TrayCompact,
    TrayTwoRows,
    /// Every tray icon stands in the strip: no cap, nothing waits in the hidden-icons panel.
    TrayAllIcons,
    /// The dock's quick switches, ticked while on: hide it until the pointer comes, keep the icons where they are (no drag moves
    /// them), the apps' names under their icons.
    AutoHide,
    /// This screen's dock stays shown while auto-hide is on.
    ShownHere,
    LockIcons,
    Labels,
    /// How much the icons grow under the pointer: the one chosen is ticked.
    Magnify(DockMagnify),
    DockSettings,
    /// rustyfiles ends: the main app, the dock, DirectLook (issue 410). Only while Explorer runs: without it the dock is the taskbar.
    Quit,
    Page(Page),
    Hide(Status),
    /// The Recycle Bin's rows: open it, put back the item deleted last, empty it (Windows asks first).
    OpenBin,
    RestoreLastDeleted,
    EmptyBin,
    /// The Downloads folder's row: open it.
    OpenDownloads,
    /// Hide the Recycle Bin or Downloads independently from the middle island, or turn Task Manager off there.
    HidePlace(rf_win::dock::Place),
    /// The IME mode button's rows with a Japanese IME: put the window's IME in a mode (the one it is in is ticked), and open the
    /// settings of one of the user's IMEs (the index into [`ImeMenu::tools`]).
    ImeMode(rf_win::inputlang::ImeMode),
    ImeSettings(u8),
    /// The input language's list: make one of the user's input methods the one in use (the index into [`ImeMenu::tools`]; the one in
    /// use is marked).
    ImeSwitch(u8),
    /// The foot of the input language's list, as Windows' own has it: the language and keyboard settings.
    MoreKeyboard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Row(Row),
    /// A title over a group of ticks.
    Header(Head),
    Separator,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Head {
    Dock,
    Magnify,
    Symbols,
    /// The title of the input language's list, with its shortcut.
    Methods,
}

/// The Settings page of one of the island's own symbols (none for safe removal: the click opens its panel).
pub fn page_of(s: Status) -> Option<Page> {
    match s {
        Status::Language | Status::ImeMode => Some(Page::Language),
        Status::Network => Some(Page::Network),
        Status::Volume => Some(Page::Sound),
        Status::Battery => Some(Page::Power),
        Status::Security => Some(Page::Security),
        Status::Eject => None,
    }
}

/// The symbols this PC can show, in the usual order: the input language (the IME's mode goes with it) only with two input methods or
/// more or one that types through an IME, the battery only on a PC that has one. Pure.
pub fn offered(languages: bool, battery: bool) -> Vec<Status> {
    Status::ALL.into_iter().filter(|s| match s {
        Status::Language => languages,
        Status::Battery => battery,
        _ => true,
    }).collect()
}

/// The menu for a right click on `spot` of the `right` island or another. `home`: the primary monitor's island (the only right
/// island with the symbols, the tray and the strip); `offered`: the symbols this PC can show; `tray`: the island has a tray strip.
/// Every island's empty glass has the dock's quick switches; the right island's has its own groups after them. Pure.
pub fn items(spot: Spot, right: bool, home: bool, offered: &[Status], tray: bool) -> Vec<Item> {
    let mut v = Vec::new();
    match spot {
        Spot::Status(s) => {
            if s == Status::Volume {
                // (as Windows' own right click on its sound symbol, and as the network symbol's menu here: its settings
                // page first, the volume mixer beside it, then to hide the symbol)
                v.extend([Row::Page(Page::Sound), Row::Page(Page::VolumeMixer)].map(Item::Row));
            } else if let Some(p) = page_of(s) {
                v.push(Item::Row(Row::Page(p)));
            }
            // (the IME's mode is hidden with the input language: they go together)
            v.push(Item::Row(Row::Hide(if s == Status::ImeMode { Status::Language } else { s })));
        }
        Spot::Clock => v.push(Item::Row(Row::Page(Page::DateTime))),
        Spot::Bell => v.push(Item::Row(Row::Page(Page::Notifications))),
        Spot::RecycleBin => {
            v.push(Item::Row(Row::OpenBin));
            v.push(Item::Separator);
            v.push(Item::Row(Row::RestoreLastDeleted));
            v.push(Item::Row(Row::EmptyBin));
            v.push(Item::Separator);
            v.push(Item::Row(Row::HidePlace(rf_win::dock::Place::RecycleBin)));
        }
        Spot::Downloads => {
            v.push(Item::Row(Row::OpenDownloads));
            v.push(Item::Separator);
            v.push(Item::Row(Row::HidePlace(rf_win::dock::Place::Downloads)));
        }
        Spot::TaskManager => {
            v.push(Item::Row(Row::TaskManager));
            v.push(Item::Separator);
            v.push(Item::Row(Row::HidePlace(rf_win::dock::Place::TaskManager)));
        }
        Spot::Glass => {
            v.push(Item::Row(Row::TaskManager));
            v.push(Item::Row(Row::ShowDesktop));
            v.push(Item::Separator);
            v.push(Item::Header(Head::Dock));
            v.extend([Row::AutoHide, Row::LockIcons, Row::Labels].map(Item::Row));
            v.push(Item::Separator);
            v.push(Item::Header(Head::Magnify));
            v.extend([DockMagnify::Off, DockMagnify::Highlight, DockMagnify::Subtle, DockMagnify::Full].map(|m| Item::Row(Row::Magnify(m))));
            if right && home && !offered.is_empty() {
                v.push(Item::Separator);
                v.push(Item::Header(Head::Symbols));
                v.extend(offered.iter().map(|s| Item::Row(Row::Shown(*s))));
            }
            if right && home {
                v.push(Item::Separator);
                v.push(Item::Row(Row::DesktopStrip));
                if tray {
                    v.push(Item::Row(Row::TrayCompact));
                    v.push(Item::Row(Row::TrayTwoRows));
                    v.push(Item::Row(Row::TrayAllIcons));
                }
            }
        }
    }
    v.push(Item::Separator);
    v.push(Item::Row(Row::DockSettings));
    v
}

/// A row, or a group of rows, the user can take out of the empty glass's menu (Settings > Dock, `dock_menu_hidden`). "Dock settings" is
/// not among them: it is the way back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    TaskManager,
    ShowDesktop,
    AutoHide,
    LockIcons,
    Labels,
    Magnify,
    Symbols,
    DesktopStrip,
    Tray,
    Quit,
}

impl Choice {
    /// In the menu's order.
    pub const ALL: [Choice; 10] = [
        Choice::TaskManager,
        Choice::ShowDesktop,
        Choice::AutoHide,
        Choice::LockIcons,
        Choice::Labels,
        Choice::Magnify,
        Choice::Symbols,
        Choice::DesktopStrip,
        Choice::Tray,
        Choice::Quit,
    ];

    /// Its name in the settings file.
    pub fn key(self) -> &'static str {
        match self {
            Choice::TaskManager => "task_manager",
            Choice::ShowDesktop => "show_desktop",
            Choice::AutoHide => "autohide",
            Choice::LockIcons => "lock",
            Choice::Labels => "labels",
            Choice::Magnify => "magnify",
            Choice::Symbols => "symbols",
            Choice::DesktopStrip => "desktop_strip",
            Choice::Tray => "tray",
            Choice::Quit => "quit",
        }
    }

    /// What Settings calls it: the row's own text, or the title of its group.
    pub fn name(self) -> String {
        match self {
            Choice::TaskManager => label(Row::TaskManager).1,
            Choice::ShowDesktop => label(Row::ShowDesktop).1,
            Choice::AutoHide => label(Row::AutoHide).1,
            Choice::LockIcons => label(Row::LockIcons).1,
            Choice::Labels => label(Row::Labels).1,
            Choice::Magnify => t!("Simge büyütme").to_string(),
            Choice::Symbols => t!("Gösterilen simgeler").to_string(),
            Choice::DesktopStrip => label(Row::DesktopStrip).1,
            Choice::Tray => t!("Tepsi").to_string(),
            Choice::Quit => label(Row::Quit).1,
        }
    }

    fn of(row: Row) -> Option<Choice> {
        Some(match row {
            Row::TaskManager => Choice::TaskManager,
            Row::ShowDesktop => Choice::ShowDesktop,
            Row::AutoHide | Row::ShownHere => Choice::AutoHide,
            Row::LockIcons => Choice::LockIcons,
            Row::Labels => Choice::Labels,
            Row::Magnify(_) => Choice::Magnify,
            Row::Shown(_) => Choice::Symbols,
            Row::DesktopStrip => Choice::DesktopStrip,
            Row::TrayCompact | Row::TrayTwoRows | Row::TrayAllIcons => Choice::Tray,
            Row::Quit => Choice::Quit,
            _ => return None,
        })
    }
}

/// The empty glass's menu without the rows the user hid (`hidden`: names of [`Choice::key`]; an unknown one hides nothing), and without
/// the titles and lines that have nothing left under or above them. Pure.
fn without_hidden(items: Vec<Item>, hidden: &[String]) -> Vec<Item> {
    let mut out: Vec<Item> = Vec::new();
    for item in items {
        match item {
            Item::Row(r) if Choice::of(r).is_some_and(|c| hidden.iter().any(|h| h == c.key())) => continue,
            Item::Separator => {
                out.pop_if(|i| matches!(i, Item::Header(_)));
                if out.is_empty() || out.last() == Some(&Item::Separator) {
                    continue;
                }
            }
            _ => {}
        }
        out.push(item);
    }
    out
}

/// The menu's height, logical px.
pub fn height(items: &[Item]) -> f32 {
    2.0 * PAD
        + items
            .iter()
            .map(|i| match i {
                Item::Row(Row::ImeSwitch(_)) => METHOD_H,
                Item::Row(_) => ROW_H,
                Item::Header(Head::Methods) => METHODS_HEAD_H,
                Item::Header(_) => HEADER_H,
                Item::Separator => SEPARATOR_H,
            })
            .sum::<f32>()
}

/// The menu's width, logical px: the list of input methods is wider, as Windows' own.
pub fn width(items: &[Item]) -> f32 {
    if items.iter().any(|i| matches!(i, Item::Row(Row::ImeSwitch(_)))) { METHODS_W } else { WIDTH }
}

/// The highlighted row after a step of `by` rows (wrapping), from `now` (`None`: from before the first or after the last). Pure.
pub fn step(items: &[Item], now: Option<Row>, by: i32) -> Option<Row> {
    let rows: Vec<Row> = items.iter().filter_map(|i| if let Item::Row(r) = i { Some(*r) } else { None }).collect();
    if rows.is_empty() {
        return None;
    }
    let n = rows.len() as i32;
    let at = now.and_then(|r| rows.iter().position(|x| *x == r)).map(|i| i as i32);
    let next = match at {
        Some(i) => (i + by).rem_euclid(n),
        None if by >= 0 => 0,
        None => n - 1,
    };
    Some(rows[next as usize])
}

/// The IME's rows of the IME mode button's menu, and the input language's list of input methods (`switch`).
///
/// WHY THE DOCK'S OWN ROWS (and not the IME's own menu, as on Windows' taskbar): the IME gives that menu to the taskbar from inside
/// the thread of the window that types, and no call from another program reaches it (`rf_win::inputlang::ime_tools`). The modes are
/// set through the IME's window, as the click on the symbol is; a settings row asks that IME to show its own settings, as Windows'
/// Settings does (`rf_win::inputlang::settings_helper_main`); a row of the input language's list makes that input method the one in use
/// (`rf_win::inputlang::activate_tool`).
#[derive(Clone, Debug, Default)]
pub struct ImeMenu {
    /// The window that types through a Japanese IME (read at the right click, before the menu took the keyboard) and its mode then.
    pub target: Option<(isize, rf_win::inputlang::ImeMode)>,
    /// The user's IMEs, whose settings can be opened (the IME mode button's menu), or the user's input methods, which can be made the
    /// one in use (`switch`: `rf_win::inputlang::methods_of`).
    pub tools: Vec<rf_win::inputlang::ImeTool>,
    /// The one of `tools` in use, when it can be told (`rf_win::inputlang::active_tool`): ticked.
    pub active: Option<usize>,
    /// The input language's list: the rows switch to an input method instead of opening an IME's settings.
    pub switch: bool,
    /// Only these rows (a left click on the input language, as Windows' own list of input methods): none of the button's usual rows.
    pub only: bool,
    /// Each of `tools`' own icon, as Windows' IME list shows it beside the name (`None`: it has none, or it could not be read).
    pub icons: Vec<Option<std::sync::Arc<gpui::RenderImage>>>,
    /// In the input language's list, each of `tools`' language by the name Windows' list gives it (`rf_win::inputlang::language_name`)
    /// and, for a keyboard layout, the language's short name that stands where an IME has its icon ("ENG").
    pub langs: Vec<String>,
    pub codes: Vec<String>,
}

/// The rows that come first in the IME mode button's menu: the modes when a window types through one, then one row per
/// IME's settings (`switch`: one row per input method to switch to, the input language's list). Pure.
pub fn ime_items(modes: bool, tools: usize, switch: bool) -> Vec<Item> {
    let mut v = Vec::new();
    if modes {
        v.extend(rf_win::inputlang::ImeMode::ALL.map(|m| Item::Row(Row::ImeMode(m))));
    }
    if tools > 0 {
        if modes {
            v.push(Item::Separator);
        }
        v.extend((0..tools.min(usize::from(u8::MAX))).map(|i| Item::Row(if switch { Row::ImeSwitch(i as u8) } else { Row::ImeSettings(i as u8) })));
    }
    if !v.is_empty() {
        v.push(Item::Separator);
    }
    v
}

// ---------------------------------------------------------------- opening and closing

/// For a folder opened from the menu: the screen of the dock the menu stands on (`open_here`).
fn here(cx: &App) -> Option<super::open_here::Wish> {
    super::open_here::wish_place(cx.try_global::<MenuHost>()?.mon?, cx)
}

/// The settings key of the screen the menu was opened on.
fn here_key(cx: &App) -> Option<String> {
    host::screen_key(cx.try_global::<MenuHost>()?.mon?, cx)
}

/// What a right click asks for.
pub struct MenuRequest {
    /// The island that was clicked (the menu stands above its glass).
    pub kind: host::Kind,
    pub spot: Spot,
    pub mon: MonId,
    pub offered: Vec<Status>,
    pub tray: bool,
    /// The click, device px, screen coordinates (the menu stands above it).
    pub anchor_x: f32,
    /// The island's glass (its tone is the menu's).
    pub glass: Rc<RefCell<IslandGlass>>,
    /// The IME's rows, for a right click on the IME's mode, or the input methods for a click on the input language.
    pub ime: Option<ImeMenu>,
}

struct Made {
    handle: WindowHandle<MenuView>,
    hwnd: isize,
    window: WindowId,
}

#[derive(Default)]
struct MenuHost {
    made: Option<Made>,
    open: bool,
    serial: u64,
    rect: Rect,
    /// The scale, the work area and the island's glass top the menu was placed from.
    basis: Option<(f32, Rect, i32)>,
    mon: Option<MonId>,
    kind: Option<host::Kind>,
    opened_at: Option<Instant>,
    been_front: bool,
    mouse_was_down: bool,
    watcher: Option<Task<()>>,
    /// The open menu is the list the language button opens, and when a click last put that list away.
    language_list: bool,
    list_clicked_away: Option<Instant>,
}

impl Global for MenuHost {}

fn host_g(cx: &mut App) -> &mut MenuHost {
    if !cx.has_global::<MenuHost>() {
        cx.set_global(MenuHost::default());
    }
    cx.global_mut::<MenuHost>()
}

pub fn is_open(cx: &App) -> bool {
    cx.try_global::<MenuHost>().is_some_and(|h| h.open)
}

/// Whether the menu is open for a right click on the `kind` island.
pub fn is_open_on(kind: host::Kind, cx: &App) -> bool {
    cx.try_global::<MenuHost>().is_some_and(|h| h.open && h.kind == Some(kind))
}

/// Whether the language button's list was open on `mon` when the button that is going down now went down. The press on the button is a
/// click outside the list too, so the watch may have put it away a moment before the press gets here: that counts as open, or the
/// release would open it again.
pub fn language_list_pressed(mon: MonId, cx: &App) -> bool {
    cx.try_global::<MenuHost>().is_some_and(|h| h.mon == Some(mon) && list_pressed(h.open && h.language_list, h.list_clicked_away.map(|t| t.elapsed())))
}

fn list_pressed(open: bool, clicked_away: Option<Duration>) -> bool {
    open || clicked_away.is_some_and(|ago| ago < SAME_PRESS)
}

pub fn window_ids(cx: &App) -> Vec<WindowId> {
    cx.try_global::<MenuHost>().and_then(|h| h.made.as_ref().map(|m| m.window)).into_iter().collect()
}

/// The dock ends: the window goes with it.
pub fn shutdown(cx: &mut App) {
    if !cx.has_global::<MenuHost>() {
        return;
    }
    let host = cx.remove_global::<MenuHost>();
    if let Some(m) = host.made {
        let _ = m.handle.update(cx, |v, window, cx| {
            v.on_hidden(cx);
            window.remove_window();
        });
    }
}

/// Opens the menu (or moves the open one). Safe from a click handler: the work is done from the message loop.
pub fn open(req: MenuRequest, cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.update(|cx| open_now(req, cx));
    })
    .detach();
}

/// What the menu is placed from: the island's monitor's scale and work area and the island's glass coordinate facing the desktop.
fn basis_of(mon: MonId, kind: host::Kind, cx: &App) -> Option<(f32, Rect, i32)> {
    let (scale, work) = host::monitor_work(cx)?;
    let glass = if kind == host::Kind::Middle { host::popup_glass_rect_on(mon, cx)? } else { host::current_glass_rect_on(mon, kind, cx)? };
    let coord = match host::dock_edge(cx) {
        rf_win::dock::layout::DockEdge::Bottom => glass.top,
        rf_win::dock::layout::DockEdge::Top => glass.bottom,
        rf_win::dock::layout::DockEdge::Right => glass.left,
        rf_win::dock::layout::DockEdge::Left => glass.right,
    };
    Some((scale, work, coord))
}

fn on_window_close(cx: &mut App) {
    close(CloseCause::WindowClose, cx);
}

fn open_now(req: MenuRequest, cx: &mut App) {
    if host::is_fullscreen(cx) {
        return;
    }
    // (the pop-ups work on the monitor that was clicked)
    host::set_active(req.mon, cx);
    let Some((scale, work, glass_top)) = basis_of(req.mon, req.kind, cx) else { return };
    let made = cx.try_global::<MenuHost>().and_then(|h| h.made.as_ref().map(|m| (m.handle, m.hwnd)));
    let (handle, hwnd) = match made {
        Some(m) => m,
        None => {
            let Some((_, _, near)) = popup_win::anchor_basis(cx) else { return };
            let display = cx.primary_display().map(|d| d.id());
            let isl = req.glass.clone();
            let Some(handle) = popup_win::open_hidden((WIDTH, 200.0), display, near, scale, on_window_close, move |window, cx| MenuView::new(isl, window, cx), cx) else {
                log::warn!("dock: cannot make the right island's menu window");
                return;
            };
            let Some(hwnd) = handle.update(cx, |_, window, _| crate::look::window::hwnd_of(window)).ok().filter(|h| *h != 0) else { return };
            host_g(cx).made = Some(Made { handle, hwnd, window: handle.window_id() });
            (handle, hwnd)
        }
    };
    let dark = req.glass.borrow().dark();
    let serial = {
        let p = host_g(cx);
        p.serial += 1;
        p.open = true;
        p.opened_at = Some(Instant::now());
        p.been_front = false;
        p.mouse_was_down = geo::any_button_down();
        p.basis = Some((scale, work, glass_top));
        p.mon = Some(req.mon);
        p.kind = Some(req.kind);
        p.language_list = req.spot == Spot::Status(Status::Language) && req.ime.is_some();
        p.list_clicked_away = None;
        p.serial
    };
    // (the tip of what was clicked would lie over the menu)
    super::tray_tip::dismiss(cx);
    let mut items = items(req.spot, req.kind == host::Kind::Right, req.mon.is_home(), &req.offered, req.tray);
    // (the per-screen choice means something only while auto-hide is on)
    if cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_autohide)
        && let Some(at) = items.iter().position(|i| *i == Item::Row(Row::AutoHide))
    {
        items.insert(at + 1, Item::Row(Row::ShownHere));
    }
    if req.spot == Spot::Glass && crate::shell::mode().is_some_and(super::control::exit_allowed) {
        items.push(Item::Row(Row::Quit));
    }
    if req.spot == Spot::Glass
        && let Some(s) = cx.try_global::<crate::settings::Settings>()
    {
        items = without_hidden(items, &s.dock_menu_hidden);
    }
    if let Some(ime) = &req.ime {
        let mut rows = ime_items(ime.target.is_some(), ime.tools.len(), ime.switch);
        if ime.only {
            // (the input language's list alone, as Windows' own: a title, the input methods, and the settings at its foot)
            rows.pop_if(|i| *i == Item::Separator);
            rows.insert(0, Item::Header(Head::Methods));
            rows.extend([Item::Separator, Item::Row(Row::MoreKeyboard)]);
            items = rows;
        } else {
            items.splice(0..0, rows);
        }
    }
    let (w, h) = (width(&items), height(&items));
    let ime = req.ime.clone();
    let _ = handle.update(cx, |v, _, cx| v.on_open(items, ime, req.glass.clone(), cx));
    let k = if req.kind == host::Kind::Middle { host::size_on(req.mon, cx) } else { host::side_size_on(req.mon, cx) };
    // (a right click on the empty glass of a bottom dock opens the menu at the pointer, as a context menu: placed above the glass as from
    // an icon, it stood the room an icon grows into and the pointer's height in the glass above the click, issue 2069)
    let at_pointer = (req.spot == Spot::Glass && host::dock_edge(cx) == rf_win::dock::layout::DockEdge::Bottom).then(geo::cursor).flatten();
    let rect = if let Some(c) = at_pointer {
        place::at_pointer(c, (w, h), scale, work)
    } else {
        match host::dock_edge(cx) {
            rf_win::dock::layout::DockEdge::Bottom => place::above_icon(req.anchor_x.round() as i32, glass_top, (w, h), scale, k, work),
            rf_win::dock::layout::DockEdge::Top => place::below_icon(req.anchor_x.round() as i32, glass_top, (w, h), scale, k, work),
            rf_win::dock::layout::DockEdge::Right => {
                let y = geo::cursor().map_or(req.anchor_x.round() as i32, |(_, y)| y);
                place::beside_icon(y, glass_top, (w, h), scale, k, work)
            }
            rf_win::dock::layout::DockEdge::Left => {
                let y = geo::cursor().map_or(req.anchor_x.round() as i32, |(_, y)| y);
                place::beside_icon_right(y, glass_top, (w, h), scale, k, work)
            }
        }
    };
    host_g(cx).rect = rect;
    cx.spawn(async move |cx| {
        rf_win::window::set_dark_mode(hwnd, dark);
        geo::show_at(hwnd, rect);
        rf_win::window::bring_to_front_quietly(hwnd);
        cx.update(|cx| {
            let _ = handle.update(cx, |v, window, cx| v.on_shown(dark, window, cx));
        });
    })
    .detach();
    let watcher = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(WATCH_EVERY).await;
            if !cx.update(|cx| watch_once(serial, cx)) {
                break;
            }
        }
    });
    host_g(cx).watcher = Some(watcher);
}

/// One look of the open menu at the foreground and the mouse. False when this watch is over.
fn watch_once(serial: u64, cx: &mut App) -> bool {
    let Some(h) = cx.try_global::<MenuHost>() else { return false };
    let (Some(made), true) = (h.made.as_ref(), h.open && h.serial == serial) else { return false };
    if crate::snip::active(cx) {
        cx.global_mut::<MenuHost>().mouse_was_down = geo::any_button_down();
        return true;
    }
    let hwnd = made.hwnd;
    let (rect, opened_at, been_front, was_down, then, mon, kind) = (h.rect, h.opened_at, h.been_front, h.mouse_was_down, h.basis, h.mon, h.kind);
    if host::is_fullscreen(cx) {
        close(CloseCause::FullScreen, cx);
        return false;
    }
    if then.is_some() && mon.zip(kind).and_then(|(m, k)| basis_of(m, k, cx)) != then {
        close(CloseCause::LayoutChanged, cx);
        return false;
    }
    let fg = rf_win::dock::foreground_root();
    let front = fg == hwnd;
    let down = geo::any_button_down();
    let outside = geo::cursor().is_some_and(|c| geo::outside_click(was_down, down, c, rect, Rect::default()));
    {
        let h = cx.global_mut::<MenuHost>();
        h.been_front |= front;
        h.mouse_was_down = down;
    }
    // (a screenshot is being taken: the menu stays to be in the picture, as the dock's panels do; see `panel::watch_once`)
    if fg != 0 && fg != hwnd && rf_win::dock::fullscreen::is_capture_overlay(fg) {
        return true;
    }
    if outside {
        close(CloseCause::ClickOutside, cx);
        return false;
    }
    let since = opened_at.map_or(0, |t| t.elapsed().as_millis() as u64);
    if geo::lost_foreground(hwnd, fg, been_front || front, since) {
        close(CloseCause::ForegroundLost, cx);
        return false;
    }
    true
}

/// Puts the menu away (eased out, then hidden). Does nothing when none is open.
pub fn close(cause: CloseCause, cx: &mut App) {
    let Some(h) = cx.try_global::<MenuHost>() else { return };
    let (true, Some(made)) = (h.open, h.made.as_ref()) else { return };
    let (hwnd, handle) = (made.hwnd, made.handle);
    let animate = crate::settings::animations();
    {
        let h = cx.global_mut::<MenuHost>();
        h.open = false;
        h.list_clicked_away = (h.language_list && cause == CloseCause::ClickOutside).then(Instant::now);
        h.serial += 1;
        h.watcher = None;
    }
    let _ = handle.update(cx, |v, _, cx| v.on_close(cx));
    // (the window that had the keyboard is not taken back here: the menu was opened by a click on the dock, which kept it)
    cx.spawn(async move |cx| {
        if animate {
            cx.background_executor().timer(Duration::from_millis(u64::from(geo::ANIM_MS) + 20)).await;
        }
        if cx.update(|cx| is_open(cx)) {
            return;
        }
        geo::hide(hwnd);
        cx.update(|cx| {
            let _ = handle.update(cx, |v, _, cx| v.on_hidden(cx));
        });
    })
    .detach();
}

// ---------------------------------------------------------------- the view

pub struct MenuView {
    island: Rc<RefCell<IslandGlass>>,
    hwnd: isize,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    shown: bool,
    closing: bool,
    anim: Option<(Instant, bool)>,
    focus: FocusHandle,
    items: Vec<Item>,
    hot: Option<Row>,
    /// The IME's rows' window, mode and settings (`ImeMenu`), while the menu is the IME mode button's or the input language's list.
    ime: Option<ImeMenu>,
}

impl MenuView {
    fn new(island: Rc<RefCell<IslandGlass>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        MenuView {
            island,
            hwnd: crate::look::window::hwnd_of(window),
            popup: None,
            _watch: None,
            shown: false,
            closing: false,
            anim: None,
            focus: cx.focus_handle(),
            items: Vec::new(),
            hot: None,
            ime: None,
        }
    }

    fn on_open(&mut self, items: Vec<Item>, ime: Option<ImeMenu>, island: Rc<RefCell<IslandGlass>>, cx: &mut Context<Self>) {
        self.retire_ime(cx);
        self.items = items;
        self.ime = ime;
        self.island = island;
        self.hot = None;
        self.shown = true;
        self.closing = false;
        self.anim = Some((Instant::now(), true));
        cx.notify();
    }

    fn on_shown(&mut self, dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.popup.is_none() && self.shown {
            self.popup = Some(PopupGlass::start_dock_panel(self.hwnd, dark));
            self._watch = Some(glass_watch::watch(cx, |this: &mut Self| this.popup.as_mut()));
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn on_close(&mut self, cx: &mut Context<Self>) {
        self.closing = true;
        self.anim = Some((Instant::now(), false));
        cx.notify();
    }

    fn on_hidden(&mut self, cx: &mut Context<Self>) {
        self.shown = false;
        self.closing = false;
        self.anim = None;
        self.popup = None;
        self._watch = None;
        self.items.clear();
        self.retire_ime(cx);
        self.hot = None;
        cx.notify();
    }

    /// Drops any decoded IME menu icons and retires them from GPUI's sprite atlas.
    fn retire_ime(&mut self, cx: &mut Context<Self>) {
        if let Some(ime) = self.ime.take() {
            let images: Vec<std::sync::Arc<RenderImage>> = ime.icons.into_iter().flatten().collect();
            super::tray_strip::retire(images, cx);
        }
    }

    fn live(&self) -> bool {
        self.shown && !self.closing
    }

    fn hover(&mut self, row: Row, on: bool, cx: &mut Context<Self>) {
        if on {
            self.hot = Some(row);
        } else if self.hot == Some(row) {
            self.hot = None;
        } else {
            return;
        }
        cx.notify();
    }

    /// A row was chosen: do it, and put the menu away.
    fn choose(&mut self, row: Row, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        let before = super::control::MenuSettings::of(cx.global::<crate::settings::Settings>());
        match row {
            Row::TaskManager => {
                if crate::settings::other_task_manager() {
                    // Wait for the menu to give up the foreground before opening another program than Windows' own.
                    cx.spawn(async move |_, cx| {
                        cx.background_executor().timer(Duration::from_millis(u64::from(geo::ANIM_MS) + 60)).await;
                        super::actions::open_task_manager();
                    }).detach();
                } else {
                    super::actions::open_task_manager();
                }
            }
            Row::ShowDesktop => {
                // (after the menu is away: it is in front now, and the windows are counted as they are when it is gone)
                cx.spawn(async move |_, cx| {
                    cx.background_executor().timer(Duration::from_millis(u64::from(geo::ANIM_MS) + 60)).await;
                    crate::shell::keylayer::toggle_show_desktop();
                })
                .detach();
            }
            Row::Shown(s) => {
                let show = !shown(s, cx);
                crate::settings::update(cx, move |st| st.dock_status_hidden = status_order::with_hidden(&st.dock_status_hidden, s, show));
            }
            Row::Hide(s) => crate::settings::update(cx, move |st| st.dock_status_hidden = status_order::with_hidden(&st.dock_status_hidden, s, false)),
            Row::DesktopStrip => crate::settings::update(cx, |st| st.dock_show_desktop = !st.dock_show_desktop),
            Row::TrayCompact => crate::settings::update(cx, |st| st.dock_tray_compact = !st.dock_tray_compact),
            Row::TrayTwoRows => crate::settings::update(cx, |st| st.dock_tray_two_rows = !st.dock_tray_two_rows),
            Row::TrayAllIcons => crate::settings::update(cx, |st| st.dock_tray_all_icons = !st.dock_tray_all_icons),
            Row::AutoHide => crate::settings::update(cx, |st| st.dock_autohide = !st.dock_autohide),
            Row::ShownHere => {
                if let Some(key) = here_key(cx) {
                    crate::settings::update(cx, move |st| {
                        let list = &mut st.dock_autohide_shown_on;
                        match list.iter().position(|n| *n == key) {
                            Some(i) => {
                                list.remove(i);
                            }
                            None => list.push(key),
                        }
                    });
                }
            }
            Row::LockIcons => crate::settings::update(cx, |st| st.dock_lock_icons = !st.dock_lock_icons),
            Row::Labels => crate::settings::update(cx, |st| st.dock_labels = !st.dock_labels),
            Row::Magnify(m) => crate::settings::update(cx, move |st| st.dock_magnify = m),
            Row::DockSettings => {
                rf_win::look::win::allow_any_foreground();
                super::actions::run_rustyfiles(vec!["--settings=dock/dock".to_string()]);
            }
            Row::Page(p) => super::panel_parts::open_uri(p.uri()),
            Row::MoreKeyboard => super::panel_parts::open_uri(Page::Language.uri()),
            Row::OpenBin => {
                rf_win::look::win::allow_any_foreground();
                super::actions::open_place(rf_win::dock::Place::RecycleBin, here(cx));
            }
            Row::RestoreLastDeleted => super::actions::restore_last_deleted(),
            Row::EmptyBin => {
                // (Windows' question comes to the front)
                rf_win::look::win::allow_any_foreground();
                super::actions::empty_bin();
            }
            Row::OpenDownloads => {
                rf_win::look::win::allow_any_foreground();
                super::actions::open_place(rf_win::dock::Place::Downloads, here(cx));
            }
            Row::HidePlace(p) => {
                crate::settings::update(cx, move |st| match p {
                    rf_win::dock::Place::RecycleBin => st.dock_hide_recycle_bin = true,
                    rf_win::dock::Place::Downloads => st.dock_hide_downloads = true,
                    rf_win::dock::Place::TaskManager => st.dock_show_task_manager = false,
                });
                if p == rf_win::dock::Place::RecycleBin {
                    super::bin_feed::on_settings(cx);
                }
            }
            Row::ImeMode(m) => {
                if let Some((target, _)) = self.ime.as_ref().and_then(|i| i.target) {
                    // (the IME is asked with a short time limit: on a worker)
                    cx.background_executor()
                        .spawn(async move {
                            if !rf_win::inputlang::set_ime_mode(target, m) {
                                log::info!("dock: the IME did not take the mode {m:?}");
                            }
                        })
                        .detach();
                }
            }
            Row::ImeSwitch(i) => {
                if let Some(tool) = self.ime.as_ref().and_then(|ime| ime.tools.get(usize::from(i))).cloned() {
                    // Wait until the menu finishes closing so the user's app window is back in front (#3481).
                    cx.spawn(async move |_, cx| {
                        cx.background_executor().timer(Duration::from_millis(u64::from(geo::ANIM_MS) + 60)).await;
                        cx.background_executor().spawn(async move { rf_win::inputlang::activate_tool(&tool); }).await;
                    })
                    .detach();
                }
            }
            Row::ImeSettings(i) => {
                if let Some(tool) = self.ime.as_ref().and_then(|ime| ime.tools.get(usize::from(i))) {
                    // (in a process of its own: the IME is loaded there, not in the dock; its settings window comes to the front)
                    rf_win::look::win::allow_any_foreground();
                    super::actions::run_rustyfiles(rf_win::inputlang::settings_args(tool));
                }
            }
            Row::Quit => {
                // the main app ends everything (`background::quit_all`); with no main app running the dock ends itself
                std::thread::spawn(|| {
                    // Explorer may have closed while the menu was open.
                    if super::control::exit_allowed(rf_win::shellhost::mode::detect()) && !crate::search_pipe::ask_quit() {
                        super::control::stop_now();
                    }
                });
            }
        }
        // an open Settings window of the main app shows the change at once, and does not write the old value back (issue 2717)
        let s = cx.global::<crate::settings::Settings>();
        if super::control::MenuSettings::of(s) != before {
            super::control::tell_main_app(s);
        }
        self.closing = true;
        cx.defer(|cx| close(CloseCause::Chosen, cx));
    }

    fn key(&mut self, key: &str, shift: bool, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        match key {
            "escape" => {
                self.closing = true;
                cx.defer(|cx| close(CloseCause::Escape, cx));
                return;
            }
            "enter" | "space" => {
                if let Some(r) = self.hot {
                    self.choose(r, cx);
                }
                return;
            }
            "down" => self.hot = step(&self.items, self.hot, 1),
            "up" => self.hot = step(&self.items, self.hot, -1),
            "tab" => self.hot = step(&self.items, self.hot, if shift { -1 } else { 1 }),
            "home" => self.hot = step(&self.items, None, 1),
            "end" => self.hot = step(&self.items, None, -1),
            _ => return,
        }
        cx.notify();
    }
}

/// A Japanese IME's mode by the name its own menu gives it (Microsoft IME's, in the interface's language).
pub fn mode_name(m: rf_win::inputlang::ImeMode) -> &'static str {
    use rf_win::inputlang::ImeMode as M;
    match m {
        M::Hiragana => t!("Hiragana"),
        M::FullKatakana => t!("Tam genişlikte Katakana"),
        M::FullAlpha => t!("Tam genişlikte alfanümerik"),
        M::HalfKatakana => t!("Yarım genişlikte Katakana"),
        M::HalfAlpha => t!("Yarım genişlikte alfanümerik"),
        M::Direct => t!("Doğrudan giriş"),
    }
}

/// Whether one of the island's own symbols is shown now (not hidden in the settings).
fn shown(s: Status, cx: &App) -> bool {
    cx.try_global::<crate::settings::Settings>().is_none_or(|st| !status_order::is_hidden(&st.dock_status_hidden, s))
}

/// The tick of a tick row: `None` for a row that has none.
fn ticked(row: Row, cx: &App) -> Option<bool> {
    let st = cx.try_global::<crate::settings::Settings>();
    match row {
        Row::Shown(s) => Some(shown(s, cx)),
        Row::DesktopStrip => Some(st.is_some_and(|s| s.dock_show_desktop)),
        Row::TrayCompact => Some(st.is_some_and(|s| s.dock_tray_compact)),
        Row::TrayTwoRows => Some(st.is_some_and(|s| s.dock_tray_two_rows)),
        Row::TrayAllIcons => Some(st.is_some_and(|s| s.dock_tray_all_icons)),
        Row::AutoHide => Some(st.is_some_and(|s| s.dock_autohide)),
        Row::ShownHere => Some(here_key(cx).is_some_and(|k| st.is_some_and(|s| s.dock_autohide_shown_on.contains(&k)))),
        Row::LockIcons => Some(st.is_some_and(|s| s.dock_lock_icons)),
        Row::Labels => Some(st.is_some_and(|s| s.dock_labels)),
        Row::Magnify(m) => Some(st.is_some_and(|s| s.dock_magnify == m)),
        _ => None,
    }
}

/// A row's glyph, its text and the shortcut written at its right end.
fn label(row: Row) -> (Option<L>, String, Option<&'static str>) {
    match row {
        Row::TaskManager => (Some(L::Activity), t!("Görev Yöneticisi").to_string(), None),
        Row::ShowDesktop => (Some(L::Monitor), t!("Masaüstünü göster").to_string(), Some(t!("Çift tık"))),
        Row::Shown(s) => (None, super::status_card::name(s).to_string(), None),
        Row::DesktopStrip => (None, t!("Masaüstünü göster şeridi").to_string(), None),
        Row::TrayCompact => (None, t!("Tepsi simgeleri sık dursun").to_string(), None),
        Row::TrayTwoRows => (None, t!("Tepsi iki satırda").to_string(), None),
        Row::TrayAllIcons => (None, t!("Tüm tepsi simgeleri adada (^ paneli olmadan)").to_string(), None),
        Row::AutoHide => (None, t!("Dock'u otomatik gizle").to_string(), None),
        Row::ShownHere => (None, t!("Bu ekranda hep görünsün").to_string(), None),
        Row::LockIcons => (None, t!("Simgeleri kilitle").to_string(), None),
        Row::Labels => (None, t!("İkonların altında adlar").to_string(), None),
        Row::Magnify(DockMagnify::Off) => (None, t!("Kapalı").to_string(), None),
        Row::Magnify(DockMagnify::Highlight) => (None, t!("Yalnızca vurgu").to_string(), None),
        Row::Magnify(DockMagnify::Subtle) => (None, t!("Hafif").to_string(), None),
        Row::Magnify(DockMagnify::Full) => (None, t!("Tam").to_string(), None),
        Row::DockSettings => (Some(L::Settings), t!("Dock ayarları").to_string(), None),
        Row::Page(Page::Language) => (Some(L::Languages), t!("Dil ve klavye ayarları").to_string(), None),
        Row::Page(Page::Network) => (Some(L::Network), t!("Ağ ve İnternet ayarları").to_string(), None),
        Row::Page(Page::Sound) => (Some(L::Volume2), t!("Ses ayarları").to_string(), None),
        Row::Page(Page::VolumeMixer) => (Some(L::SlidersHorizontal), t!("Ses düzeyi karıştırıcısı").to_string(), None),
        Row::Page(Page::Power) => (Some(L::BatteryFull), t!("Güç ve pil ayarları").to_string(), None),
        Row::Page(Page::Security) => (Some(L::ShieldCheck), t!("Windows Güvenliği'ni aç").to_string(), None),
        Row::Page(Page::DateTime) => (Some(L::Clock), t!("Tarih ve saat ayarları").to_string(), None),
        Row::Page(Page::Notifications) => (Some(L::Bell), t!("Bildirim ayarları").to_string(), None),
        Row::Hide(_) => (Some(L::EyeOff), t!("Bu simgeyi gizle").to_string(), None),
        Row::Quit => (Some(L::LogOut), t!("Çıkış").to_string(), None),
        Row::OpenBin => (Some(L::SquareArrowOutUpRight), t!("Aç").to_string(), None),
        Row::RestoreLastDeleted => (Some(L::Undo2), t!("Son silineni geri yükle").to_string(), None),
        Row::EmptyBin => (Some(L::Trash), t!("Geri Dönüşüm Kutusunu boşalt").to_string(), None),
        Row::OpenDownloads => (Some(L::SquareArrowOutUpRight), t!("Aç").to_string(), None),
        Row::HidePlace(_) => (Some(L::EyeOff), t!("Bu simgeyi gizle").to_string(), None),
        Row::ImeMode(m) => (None, mode_name(m).to_string(), None),
        // (the IME's name goes in at drawing: `MenuView::ime`)
        Row::ImeSettings(_) => (Some(L::Settings), t!("{ime} ayarları").to_string(), None),
        // (drawn as a row of Windows' own list, with the input method's names: `MenuView::render`)
        Row::ImeSwitch(_) => (None, String::new(), None),
        Row::MoreKeyboard => (None, t!("Diğer klavye ayarları").to_string(), None),
    }
}

impl Render for MenuView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.shown || self.items.is_empty() {
            return div().size_full().into_any_element();
        }
        let (pal, _) = host::frame_palette(&self.island, window);
        let dark = pal.mix < 0.5;
        let fill = glass_watch::dock_panel_fill(dark, self.popup.as_ref().is_none_or(|g| g.fallback()));
        let frame = match self.anim {
            Some((t, opening)) => geo::frame(t.elapsed().as_millis() as u32, opening, crate::settings::animations()),
            None => geo::Frame { opacity: 1.0, drop_px: 0.0, done: true },
        };
        if !frame.done {
            window.request_animation_frame();
        }
        let (hover, text, secondary, line) = (pal.hover_fill().hsla(), pal.text().hsla(), pal.text_secondary().hsla(), pal.separator().hsla());
        let accent: Hsla = gpui::rgb(cx.try_global::<super::look::Env>().map_or(0x0078D4, |e| e.accent)).into();
        let mut column = v_flex().size_full().p(px(PAD)).opacity(frame.opacity).mt(px(frame.drop_px));
        for item in self.items.clone() {
            column = column.child(match item {
                // (an input method, as a row of Windows' own list: its icon, or the language's short name for a keyboard layout; the
                // language over the IME's or the layout's name; the one in use filled and marked with the accent at its left)
                Item::Row(row @ Row::ImeSwitch(i)) => {
                    let (ix, ime) = (usize::from(i), self.ime.as_ref());
                    let active = ime.and_then(|m| m.active) == Some(ix);
                    let name = ime.and_then(|m| m.tools.get(ix)).map_or(String::new(), |t| t.name.clone());
                    let lang = ime.and_then(|m| m.langs.get(ix)).cloned().unwrap_or_default();
                    let code = ime.and_then(|m| m.codes.get(ix)).cloned().unwrap_or_default();
                    let lead: AnyElement = match ime.and_then(|m| m.icons.get(ix).cloned().flatten()) {
                        Some(icon) => gpui::img(icon).size(px(20.)).into_any_element(),
                        None if !code.is_empty() => div().text_size(px(12.)).font_weight(gpui::FontWeight::SEMIBOLD).child(code).into_any_element(),
                        None => Icon::new(L::Keyboard).size(icon::LG).text_color(text).into_any_element(),
                    };
                    rf_ui::a11y::menu_item(
                        h_flex().id(SharedString::from(format!("island-menu-{row:?}"))),
                        if lang.is_empty() { name.clone() } else if name.is_empty() { lang.clone() } else { format!("{lang} {name}") },
                        true,
                        Some(active),
                        None,
                        self.hot == Some(row),
                    )
                    .relative()
                        .h(px(METHOD_H))
                        .flex_shrink_0()
                        .px(px(12.))
                        .gap(px(12.))
                        .items_center()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .when(active || self.hot == Some(row), move |d| d.bg(hover))
                        .when(active, move |d| d.child(div().absolute().left(px(0.)).top(px((METHOD_H - 18.) / 2.)).w(px(3.)).h(px(18.)).rounded(px(2.)).bg(accent)))
                        .child(div().w(px(32.)).flex_shrink_0().flex().items_center().justify_center().child(lead))
                        .child(v_flex().flex_1().min_w_0().child(div().truncate().child(lang)).child(div().truncate().text_size(px(12.)).text_color(secondary).child(name)))
                        .on_hover(cx.listener(move |this, on: &bool, _, cx| this.hover(row, *on, cx)))
                        .on_click(cx.listener(move |this, _, _, cx| this.choose(row, cx)))
                        .into_any_element()
                }
                // (the foot of the list: the settings, as plain text, as Windows' own)
                Item::Row(row @ Row::MoreKeyboard) => rf_ui::a11y::menu_item(h_flex().id(SharedString::from(format!("island-menu-{row:?}"))), label(row).1, true, None, None, self.hot == Some(row))
                    .h(px(ROW_H))
                    .flex_shrink_0()
                    .px(px(12.))
                    .items_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .when(self.hot == Some(row), move |d| d.bg(hover))
                    .child(label(row).1)
                    .on_hover(cx.listener(move |this, on: &bool, _, cx| this.hover(row, *on, cx)))
                    .on_click(cx.listener(move |this, _, _, cx| this.choose(row, cx)))
                    .into_any_element(),
                // (the list's title and, beside it, the shortcut that also switches, as Windows' own)
                Item::Header(Head::Methods) => h_flex()
                    .h(px(METHODS_HEAD_H))
                    .flex_shrink_0()
                    .px(px(12.))
                    .gap(px(10.))
                    .items_center()
                    .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(t!("Klavye düzeni")))
                    .child(div().px(px(6.)).py(px(1.)).rounded(px(4.)).border_1().border_color(line).text_size(px(11.)).text_color(secondary).child(t!("Windows + Boşluk")))
                    .into_any_element(),
                Item::Row(row) => {
                    let (glyph, mut text_of, hint) = label(row);
                    let tick = match row {
                        Row::ImeMode(m) => Some(self.ime.as_ref().and_then(|i| i.target).is_some_and(|(_, now)| now == m)),
                        _ => ticked(row, cx),
                    };
                    if let Row::ImeSettings(i) = row {
                        let name = self.ime.as_ref().and_then(|ime| ime.tools.get(usize::from(i))).map_or("IME", |t| t.name.as_str());
                        text_of = text_of.replace("{ime}", name);
                    }
                    let lead: AnyElement = match (tick, glyph) {
                        (Some(true), _) => Icon::new(L::Check).size(icon::MD).text_color(text).into_any_element(),
                        (Some(false), _) | (None, None) => div().size(px(16.)).into_any_element(),
                        (None, Some(g)) => Icon::new(g).size(icon::MD).text_color(text).into_any_element(),
                    };
                    rf_ui::a11y::menu_item(h_flex().id(SharedString::from(format!("island-menu-{row:?}"))), text_of.clone(), true, tick, None, self.hot == Some(row))
                        .h(px(ROW_H))
                        .flex_shrink_0()
                        .px(px(10.))
                        .gap(px(10.))
                        .items_center()
                        .rounded(px(8.))
                        .cursor_pointer()
                        .when(self.hot == Some(row), move |d| d.bg(hover))
                        .child(div().size(px(18.)).flex_shrink_0().flex().items_center().justify_center().child(lead))
                        .child(div().flex_1().min_w_0().truncate().child(text_of))
                        .when_some(hint, move |d, h| d.child(div().flex_shrink_0().text_xs().text_color(secondary).child(h)))
                        .on_hover(cx.listener(move |this, on: &bool, _, cx| this.hover(row, *on, cx)))
                        .on_click(cx.listener(move |this, _, _, cx| this.choose(row, cx)))
                        .into_any_element()
                }
                Item::Header(head) => div()
                    .h(px(HEADER_H))
                    .flex_shrink_0()
                    .px(px(10.))
                    .flex()
                    .items_end()
                    .pb(px(3.))
                    .text_xs()
                    .text_color(secondary)
                    .child(match head {
                        Head::Dock => t!("Dock"),
                        Head::Magnify => t!("Simge büyütme"),
                        Head::Symbols => t!("Gösterilen simgeler"),
                        Head::Methods => t!("Klavye düzeni"),
                    })
                    .into_any_element(),
                Item::Separator => div()
                    .h(px(SEPARATOR_H))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .px(px(6.))
                    .child(div().h(px(1.)).w_full().bg(line))
                    .into_any_element(),
            });
        }
        let font = host::dock_font(cx);
        div()
            .id("island-menu")
            .relative()
            .size_full()
            .when_some(font, |d, f| d.font_family(f))
            .bg(fill)
            .text_color(text)
            .text_size(px(13.))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                let key = ev.keystroke.key.as_str();
                if matches!(key, "escape" | "enter" | "space" | "down" | "up" | "tab" | "home" | "end") {
                    cx.stop_propagation();
                    this.key(key, ev.keystroke.modifiers.shift, cx);
                }
            }))
            .child(column)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{DockMagnify, Item, PAD, Page, ROW_H, Row, SEPARATOR_H, Spot, Status, height, items, offered, step};

    fn rows(items: &[Item]) -> Vec<Row> {
        items.iter().filter_map(|i| if let Item::Row(r) = i { Some(*r) } else { None }).collect()
    }

    #[test]
    fn the_ime_rows_come_first_with_modes_only_for_a_window_that_types() {
        use rf_win::inputlang::ImeMode;
        let all = super::ime_items(true, 2, false);
        let modes: Vec<Row> = ImeMode::ALL.map(Row::ImeMode).into();
        assert_eq!(rows(&all), [modes.clone(), vec![Row::ImeSettings(0), Row::ImeSettings(1)]].concat());
        assert_eq!(all.iter().filter(|i| **i == Item::Separator).count(), 2, "between the modes and the settings, and after");
        assert_eq!(rows(&super::ime_items(false, 1, false)), [Row::ImeSettings(0)], "no window types through the IME: no modes to set");
        assert_eq!(rows(&super::ime_items(true, 0, false)), modes);
        assert_eq!(rows(&super::ime_items(false, 2, true)), [Row::ImeSwitch(0), Row::ImeSwitch(1)], "the input language's list: the input methods to switch to");
        assert!(super::ime_items(false, 0, false).is_empty(), "nothing to add: the menu is as before");
    }

    #[test]
    fn a_press_on_the_language_button_knows_its_list_was_open() {
        use std::time::Duration;
        assert!(super::list_pressed(true, None), "the watch has not seen the press yet");
        assert!(super::list_pressed(false, Some(Duration::from_millis(8))), "the watch was first: the same press put the list away");
        assert!(!super::list_pressed(false, Some(Duration::from_millis(400))), "put away by an earlier click somewhere else: this one opens it");
        assert!(!super::list_pressed(false, None), "never open, or closed by a choice or Esc");
    }

    #[test]
    fn a_symbol_offers_its_settings_page_and_to_hide_it() {
        let m = items(Spot::Status(Status::Language), true, true, &[], true);
        assert_eq!(rows(&m), [Row::Page(Page::Language), Row::Hide(Status::Language), Row::DockSettings]);
        assert_eq!(rows(&items(Spot::Status(Status::Eject), true, true, &[], true)), [Row::Hide(Status::Eject), Row::DockSettings], "safe removal has no page");
        assert_eq!(
            rows(&items(Spot::Status(Status::Volume), true, true, &[], true)),
            [Row::Page(Page::Sound), Row::Page(Page::VolumeMixer), Row::Hide(Status::Volume), Row::DockSettings],
            "the volume symbol: the sound settings, the mixer, and to hide it"
        );
        assert_eq!(rows(&items(Spot::Clock, true, false, &[], false)), [Row::Page(Page::DateTime), Row::DockSettings]);
        assert_eq!(rows(&items(Spot::Bell, true, false, &[], false)), [Row::Page(Page::Notifications), Row::DockSettings]);
        // discussion 1439: the Recycle Bin's icon can empty it, and either place can be hidden on its own
        assert_eq!(rows(&items(Spot::RecycleBin, false, true, &[], false)), [Row::OpenBin, Row::RestoreLastDeleted, Row::EmptyBin, Row::HidePlace(rf_win::dock::Place::RecycleBin), Row::DockSettings]);
        assert_eq!(rows(&items(Spot::Downloads, false, true, &[], false)), [Row::OpenDownloads, Row::HidePlace(rf_win::dock::Place::Downloads), Row::DockSettings]);
        assert_eq!(rows(&items(Spot::TaskManager, false, true, &[], false)), [Row::TaskManager, Row::HidePlace(rf_win::dock::Place::TaskManager), Row::DockSettings]);
    }

    #[test]
    fn the_empty_glass_offers_the_symbols_ticks_and_brings_a_hidden_one_back() {
        let offered = offered(true, false);
        assert_eq!(offered, [Status::Eject, Status::Security, Status::Language, Status::Network, Status::Volume], "no battery on this PC");
        let m = rows(&items(Spot::Glass, true, true, &offered, true));
        assert_eq!(&m[..2], [Row::TaskManager, Row::ShowDesktop]);
        assert!(m.contains(&Row::Shown(Status::Language)));
        assert!(m.contains(&Row::TrayCompact) && m.contains(&Row::DesktopStrip) && m.contains(&Row::TrayAllIcons));
        assert_eq!(m.last(), Some(&Row::DockSettings));
        assert!(!super::offered(false, true).contains(&Status::Language), "one keyboard layout: no language symbol to offer");
        // a secondary monitor's right island has no symbols, tray or strip, only the dock's switches
        let quick = [Row::AutoHide, Row::LockIcons, Row::Labels, Row::Magnify(DockMagnify::Off), Row::Magnify(DockMagnify::Highlight), Row::Magnify(DockMagnify::Subtle), Row::Magnify(DockMagnify::Full)];
        let plain: Vec<Row> = [Row::TaskManager, Row::ShowDesktop].into_iter().chain(quick).chain([Row::DockSettings]).collect();
        assert_eq!(rows(&items(Spot::Glass, true, false, &offered, true)), plain);
        assert!(!rows(&items(Spot::Glass, true, true, &offered, false)).contains(&Row::TrayCompact), "no tray strip: no tray rows");
        assert!(!rows(&items(Spot::Glass, true, true, &offered, false)).contains(&Row::TrayAllIcons), "no tray strip: no tray rows");
        // the middle and the left island's empty glass: the dock's switches, none of the right island's own groups
        assert_eq!(rows(&items(Spot::Glass, false, true, &offered, true)), plain);
    }

    /// Discussion 8425: hidden rows go with their titles and lines, and "Dock settings" always stays.
    #[test]
    fn hidden_rows_leave_no_title_or_line_behind() {
        let all = items(Spot::Glass, true, true, &[Status::Network], true);
        let hide = |keys: &[&str]| super::without_hidden(all.clone(), &keys.iter().map(|k| k.to_string()).collect::<Vec<_>>());
        assert_eq!(hide(&[]), all);
        assert_eq!(hide(&["a later version's row"]), all);
        let every: Vec<&str> = super::Choice::ALL.map(|c| c.key()).to_vec();
        assert_eq!(hide(&every), [Item::Row(Row::DockSettings)]);
        let but_tasks: Vec<&str> = every[1..].to_vec();
        assert_eq!(hide(&but_tasks), [Item::Row(Row::TaskManager), Item::Separator, Item::Row(Row::DockSettings)]);
        let m = hide(&["magnify", "lock"]);
        assert!(!m.contains(&Item::Header(super::Head::Magnify)) && m.contains(&Item::Header(super::Head::Dock)) && m.contains(&Item::Row(Row::Labels)));
        assert!(!m.windows(2).any(|w| w == [Item::Separator, Item::Separator]));
        let names: std::collections::HashSet<String> = super::Choice::ALL.into_iter().map(super::Choice::name).collect();
        assert_eq!(names.len(), super::Choice::ALL.len(), "two rows read the same: {names:?}");
    }

    #[test]
    fn the_keys_walk_the_rows_and_skip_the_rest() {
        let m = items(Spot::Glass, true, true, &[Status::Network], false);
        assert_eq!(step(&m, None, 1), Some(Row::TaskManager));
        assert_eq!(step(&m, None, -1), Some(Row::DockSettings));
        assert_eq!(step(&m, Some(Row::ShowDesktop), 1), Some(Row::AutoHide), "over the separator and the title");
        assert_eq!(step(&m, Some(Row::Magnify(DockMagnify::Full)), 1), Some(Row::Shown(Status::Network)));
        assert_eq!(step(&m, Some(Row::DockSettings), 1), Some(Row::TaskManager), "round");
        assert_eq!(height(&[Item::Row(Row::TaskManager), Item::Separator]), 2.0 * PAD + ROW_H + SEPARATOR_H);
    }
}
