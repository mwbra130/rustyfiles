//! The app's own context menu, drawn like Files / Windows 11 (Fluent): an optional row of
//! quick icon buttons on top (cut, copy, paste…), then icon + label + shortcut rows with
//! cascading submenus. Shell commands load in the background and can join the first level
//! or appear under "Show more options".
//!
//! One menu is open at a time (a global); each window's workspace paints it when it is
//! for that window.
//!
//! Opened from a window that shows glass, the menu is the liquid look (`liquid`): every level is a popup on real glass
//! (`glass_watch::PopupGlass`, a plain fill until it runs), rows are 34 high, a ticked row has its tick at the leading edge and the
//! highlight is one capsule that glides from row to row.

#[cfg(target_os = "linux")]
use crate::gpui_platform_windows;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rf_ui::scrollbar::{Scrollbar, ScrollbarMode};
use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_ui::look::Popup;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};

use crate::glass_watch::{self, PopupGlass};
use crate::liquid::{self, Glide, Metrics};
use crate::theme::{self, Palette};

pub type Run = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Clone)]
pub enum MenuIcon {
    None,
    Lucide(L),
    Tinted(L, Hsla),
    Image(Arc<RenderImage>),
    /// A monochrome shell mask (1-bit check-mark bitmap such as 7-Zip's logo), tinted in the
    /// menu's text colour when drawn so it fits both light and dark themes (issue 397).
    Mask(Arc<rf_win::ctxmenu::ShellIcon>),
    /// A colored dot (tags).
    Dot(Hsla),
}

#[derive(Clone)]
pub enum Sub {
    Items(Rc<Vec<Item>>),
    /// Filled in later through [`MenuView::set_pending`] under `key` (shell items); until
    /// then `fallback` is shown, or a "Loading…" row.
    Pending { key: &'static str, fallback: Option<Rc<Vec<Item>>> },
}

/// A small button at the leading edge of a row: a second way to do the row's thing ("Open in Terminal as
/// administrator" as a button beside "Open in Terminal" instead of a row of its own). Its tooltip says what it does; `magic` sends a
/// light through the icon's lines now and then (none while animations are off).
#[derive(Clone)]
pub struct Side {
    pub icon: L,
    pub tip: SharedString,
    /// Its shortcut, shown after the tip, and in the shortcut column when the button is a row of its own (issue 1400).
    pub keys: Option<SharedString>,
    pub magic: bool,
    pub run: Run,
}

#[derive(Clone)]
pub enum Item {
    Action {
        label: SharedString,
        icon: MenuIcon,
        hint: Option<SharedString>,
        mnemonic: Option<char>,
        enabled: bool,
        checked: bool,
        run: Run,
        side: Option<Side>,
        /// The row was a submenu's while the menu was open: the room of its arrow stays empty, so that the hint does not jump to the
        /// row's end (issue 8518).
        was_sub: bool,
    },
    Sub {
        /// Shown at the row's end, where an action shows its shortcut ("Shift" on "Show more options" in a short menu).
        hint: Option<SharedString>,
        mnemonic: Option<char>,
        label: SharedString,
        icon: MenuIcon,
        items: Sub,
        /// What a click on the row itself does (the submenu still opens on hover and with the right arrow). "Sıkıştır" compresses
        /// in the default format with a click (Discord: "be able to just click compress from the get-go").
        click: Option<Run>,
    },
    Separator,
    /// One row with two commands side by side, each its own half (rotate left and right: one row, two
    /// columns). The keyboard takes the row as one: Enter does the right half.
    Pair {
        left: Half,
        right: Half,
    },
}

/// One half of an [`Item::Pair`].
#[derive(Clone)]
pub struct Half {
    pub label: SharedString,
    pub icon: L,
    pub run: Run,
}

impl Half {
    pub fn new(label: impl Into<SharedString>, icon: L, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        Half { label: label.into(), icon, run: Rc::new(run) }
    }
}

impl Item {
    pub fn action(label: impl Into<SharedString>, icon: MenuIcon, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        Item::Action { label: label.into(), icon, hint: None, mnemonic: None, enabled: true, checked: false, run: Rc::new(run), side: None, was_sub: false }
    }
    /// The row gets a small button at its leading edge (see [`Side`]); the level makes room for it in every row.
    pub fn side(mut self, icon: L, tip: impl Into<SharedString>, magic: bool, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        if let Item::Action { side, .. } = &mut self {
            *side = Some(Side { icon, tip: tip.into(), keys: None, magic, run: Rc::new(run) });
        }
        self
    }

    /// The shortcut of the row's side button (set after [`Item::side`]).
    pub fn side_keys(mut self, keys: impl Into<SharedString>) -> Self {
        if let Item::Action { side: Some(s), .. } = &mut self {
            s.keys = Some(keys.into());
        }
        self
    }
    pub fn sub(label: impl Into<SharedString>, icon: MenuIcon, items: Vec<Item>) -> Self {
        Item::Sub { hint: None, mnemonic: None, label: label.into(), icon, items: Sub::Items(Rc::new(items)), click: None }
    }
    /// A submenu whose row does `run` when it is clicked.
    pub fn sub_click(label: impl Into<SharedString>, icon: MenuIcon, items: Vec<Item>, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        Item::Sub { hint: None, mnemonic: None, label: label.into(), icon, items: Sub::Items(Rc::new(items)), click: Some(Rc::new(run)) }
    }
    pub fn hint(mut self, h: impl Into<SharedString>) -> Self {
        if let Item::Action { hint, .. } = &mut self {
            *hint = Some(h.into());
        }
        self
    }
    pub fn mnemonic(mut self, key: Option<char>) -> Self {
        match &mut self {
            Item::Action { mnemonic, .. } | Item::Sub { mnemonic, .. } => *mnemonic = key,
            Item::Separator | Item::Pair { .. } => {}
        }
        self
    }
    pub(crate) fn mnemonic_char(&self) -> Option<char> {
        match self {
            Item::Action { enabled: true, mnemonic, .. } | Item::Sub { mnemonic, .. } => *mnemonic,
            _ => None,
        }
    }
    pub fn enabled(mut self, on: bool) -> Self {
        if let Item::Action { enabled, .. } = &mut self {
            *enabled = on;
        }
        self
    }
    pub fn checked(mut self, on: bool) -> Self {
        if let Item::Action { checked, .. } = &mut self {
            *checked = on;
        }
        self
    }
    fn height(&self, m: &Metrics) -> f32 {
        match self {
            Item::Separator => m.sep_h,
            _ => m.row_h,
        }
    }
    fn selectable(&self) -> bool {
        match self {
            Item::Separator => false,
            Item::Action { enabled, .. } => *enabled,
            Item::Sub { .. } => true,
            Item::Pair { .. } => true,
        }
    }
}

pub struct Quick {
    pub icon: L,
    pub tip: SharedString,
    pub enabled: bool,
    pub run: Run,
    /// Its access key (lower case): pressed while the menu is open it runs the button, as the letter of Explorer's row does.
    pub key: Option<char>,
    /// The built-in shortcut in its tip, "" without one: the tip says the keys the command has now (issue 6326).
    pub keys: &'static str,
}

impl Quick {
    pub fn new(icon: L, tip: impl Into<SharedString>, enabled: bool, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        Self { icon, tip: tip.into(), enabled, run: Rc::new(run), key: None, keys: "" }
    }

    pub fn key(mut self, key: char) -> Self {
        self.key = Some(key);
        self
    }

    /// The built-in shortcut its tip ends with, as the command's row in Settings has it.
    pub fn keys(mut self, keys: &'static str) -> Self {
        self.keys = keys;
        self
    }
}

/// A quick button's tooltip split into the row's name and its shortcut: "Cut  (Ctrl+X)" is ("Cut", "Ctrl+X"); a tip without one
/// ("Share") is the name alone.
fn split_tip(tip: &str) -> (String, Option<String>) {
    match tip.split_once("  (") {
        Some((name, key)) if key.ends_with(')') => (name.to_string(), Some(key.trim_end_matches(')').to_string())),
        _ => (tip.to_string(), None),
    }
}

/// Puts the keys a command has now into the quick buttons' tips. `current` gives the tip for (the tip, its built-in keys).
fn quick_with_current_keys(mut menu: Menu, current: impl Fn(&str, &'static str) -> String) -> Menu {
    for q in menu.quick.iter_mut().filter(|q| !q.keys.is_empty()) {
        q.tip = current(&q.tip, q.keys).into();
    }
    menu
}

/// The quick buttons as ordinary rows at the top of the menu, a separator under them (`MenuPrefs::quick_as_rows`): the row of icons
/// is gone and nothing it offered is lost. Each row keeps its button's access key, which the menu's own rows never take.
fn quick_into_rows(menu: Menu) -> Menu {
    if menu.quick.is_empty() {
        return menu;
    }
    let mut items: Vec<Item> = menu
        .quick
        .into_iter()
        .map(|q| {
            let (name, key) = split_tip(&q.tip);
            let run = q.run.clone();
            let row = Item::action(name, MenuIcon::Lucide(q.icon), move |w, cx| run(w, cx)).enabled(q.enabled).mnemonic(q.key);
            match key {
                Some(k) => row.hint(k),
                None => row,
            }
        })
        .collect();
    if !menu.items.is_empty() {
        items.push(Item::Separator);
    }
    items.extend(menu.items);
    Menu { quick: Vec::new(), items }
}

#[derive(Default)]
pub struct Menu {
    pub quick: Vec<Quick>,
    pub items: Vec<Item>,
}

/// State of the lazy submenu.
pub enum Pending {
    Ready(Rc<Vec<Item>>),
    Failed,
}

/// How long a lazy submenu may stand at "Loading…" before it is given up as failed (issues
/// 2115, 2756): a shell handler that never answers must degrade the row, not spin for good.
const PENDING_WAIT: Duration = Duration::from_secs(5);

/// Whether a pending submenu opened at `since` has waited past [`PENDING_WAIT`] by `now`.
fn pending_expired(since: Option<Instant>, now: Instant) -> bool {
    since.is_some_and(|t| now.saturating_duration_since(t) > PENDING_WAIT)
}

/// How long the rows that took the place of "Loading…" take no press: the first one stands where that row was, and an impatient click
/// on it would run a command nobody chose.
const FILLED_REST: Duration = Duration::from_millis(300);

/// Whether a press at `now` in the submenu of the top row `open` comes too soon after its rows replaced "Loading…" (`filled`: which
/// top row's submenu that was, and when).
fn press_too_soon(filled: Option<(usize, Instant)>, open: Option<usize>, now: Instant) -> bool {
    filled.is_some_and(|(row, at)| open == Some(row) && now.saturating_duration_since(at) < FILLED_REST)
}

/// The menu's width: narrower with compact menus, whose text is smaller. Like the rows it follows Settings › Appearance › "Text size".
fn menu_w() -> f32 {
    sized(if crate::settings::compact_menus() { 280. } else { 300. })
}
/// How large a row's [`Side`] button is, at every text size.
const SIDE_BUTTON: f32 = 22.;
/// Width needed for a compact menu level so short menus hug their longest label instead of spanning the full `max_w` (#6489).
/// `measure` returns the rendered pixel width of a label/hint in the menu's actual font and compact text size.
fn compact_width_from_measure(items: &[Item], quick_count: usize, max_w: f32, scale: f32, mut measure: impl FnMut(&str) -> f32) -> f32 {
    let min_w = (176.0 * scale).round();
    let quick_w = if quick_count > 0 { (quick_count as f32 * 36.0 + 16.0) * scale } else { 0.0 };
    let has_checked = items.iter().any(|it| matches!(it, Item::Action { checked: true, .. }));
    let tick_w = if has_checked { liquid::TICK_COL } else { 0.0 };
    let panel_pad = 8.0 * scale;
    let row_chrome = (8.0 + 16.0 + 8.0 + 12.0) * scale + tick_w + panel_pad;
    let mut best = min_w.max(quick_w);
    for it in items {
        let w = match it {
            Item::Action { label, hint, side, .. } => {
                // (the button keeps its size at every text size, and a gap stands before it: without the gap "Open in Terminal" was cut
                // off by a pixel or two, in a menu that still had room to be wider)
                let side_w = if side.is_some() { SIDE_BUTTON + 8.0 * scale } else { 0.0 };
                let hint_w = hint.as_ref().map_or(0.0, |h| 16.0 * scale + measure(h));
                row_chrome + side_w + measure(label) + hint_w
            }
            Item::Sub { label, hint, .. } => {
                let hint_w = hint.as_ref().map_or(0.0, |h| 14.0 * scale + measure(h));
                row_chrome + measure(label) + hint_w + 22.0 * scale
            }
            Item::Pair { left, right } => {
                let mut half = |label: &str| (16.0 + 16.0 + 8.0) * scale + measure(label);
                panel_pad + (8.0 + 1.0 + 8.0) * scale + tick_w + half(&left.label) + half(&right.label)
            }
            Item::Separator => 0.0,
        };
        if w > best {
            best = w;
        }
    }
    best.ceil().clamp(min_w, max_w)
}
/// Extra height added to the quick bar row and each quick button when showing names under icons (issue 8744).
const QUICK_LABEL_EXTRA_H: f32 = 16.;
/// Extra horizontal room inside each quick button when showing its label (4 px each side).
const QUICK_LABEL_PAD_X: f32 = 8.;
/// Cap on the menu width when quick-button labels widen it (issue 8744), so an unusually long
/// translation ellipsises instead of stretching the menu across the screen.
const QUICK_LABELS_MAX_W: f32 = 480.;

/// The quick bar's button row height for a given `compact` flag, `labels` flag, and text `scale`.
/// With `labels` off this stays what the icon-only bar always was (36 px compact, 44 px normal).
fn quick_row_h_for(compact: bool, labels: bool, scale: f32) -> f32 {
    let base = if compact { 36. } else { 44. };
    ((if labels { base + QUICK_LABEL_EXTRA_H } else { base }) * scale).round()
}
/// The quick bar's button row height: lower with compact menus, taller when names show under icons.
fn quick_row_h(labels: bool) -> f32 {
    quick_row_h_for(crate::settings::compact_menus(), labels, crate::settings::text_scale())
}
/// Space below the quick bar's divider, matching an ordinary `Item::Separator`'s bottom half (issue 2664).
fn quick_sep_bottom(m: &Metrics) -> f32 {
    ((m.sep_h - 1.) / 2.).max(0.)
}
/// The quick bar's full height: button row, 1 px divider, and the separator's bottom space.
fn quick_h(m: &Metrics, labels: bool) -> f32 {
    quick_row_h(labels) + 1. + quick_sep_bottom(m)
}
/// Small text under each quick icon button when names are enabled (issue 8744).
fn quick_label_text() -> Pixels {
    px(10. * crate::settings::text_scale())
}
/// Width of each quick button and the total menu width needed for the quick bar when labels are
/// shown (issue 8744), given measured label widths. Each button gets at least its own label width
/// (floor 36 px scaled); when the sum exceeds `max_menu_w`, only the widest buttons are capped so
/// shorter labels keep their full width and extreme ones ellipsis cleanly.
fn quick_button_widths(
    label_widths: &[f32],
    explorer_toolbar: bool,
    scale: f32,
    panel_pad_x: f32,
    max_menu_w: f32,
) -> (Vec<f32>, f32) {
    let n = label_widths.len();
    if n == 0 {
        return (Vec::new(), 0.);
    }
    let base_btn = (36. * scale).round();
    let pad_x = QUICK_LABEL_PAD_X * scale;
    let row_pad = 8. * scale; // px_1() on each side
    let gap = if explorer_toolbar { 1. } else { 4. * scale };
    let chrome = panel_pad_x * 2. + row_pad + n.saturating_sub(1) as f32 * gap;
    let mut widths: Vec<f32> = label_widths
        .iter()
        .map(|w| (*w + pad_x).ceil().max(base_btn))
        .collect();
    let max_total = (max_menu_w - chrome).max(n as f32 * base_btn);
    if widths.iter().sum::<f32>() > max_total {
        let mut sorted = widths.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let mut remaining = max_total;
        let mut cap = base_btn;
        for (i, &w) in sorted.iter().enumerate() {
            let left = (n - i) as f32;
            if w * left <= remaining {
                remaining -= w;
            } else {
                cap = (remaining / left).floor().max(base_btn);
                break;
            }
        }
        for w in &mut widths {
            *w = (*w).min(cap);
        }
    }
    let used: f32 = widths.iter().sum();
    (widths, (used + chrome).ceil())
}
/// A measure given at the usual text size, at the one chosen in Settings › Appearance › "Text size", in whole pixels.
fn sized(v: f32) -> f32 {
    (v * crate::settings::text_scale()).round()
}
/// A menu's icon: 16 px at the usual text size, growing and shrinking with the text it stands beside. (The leading column of ticks
/// and side buttons keeps its 22 px, and its icons theirs: the rows' icons line up across it.)
fn icon_size() -> Pixels {
    px(sized(16.))
}
/// The text of compact menus: Windows' 12 px at the usual text size.
fn compact_text() -> Pixels {
    px(12. * crate::settings::text_scale())
}
const EDGE: f32 = 8.;
/// Bound the entire wait through merging the shell rows, including Send to (issues 1998, 4146, 4058).
const SHELL_WAIT: Duration = Duration::from_millis(120);
/// How much higher Windows' rows made the menu itself the last time, for each kind of menu ([`MenuView::expect_rows`]).
static ROOM: std::sync::LazyLock<parking_lot::Mutex<LateRows>> = std::sync::LazyLock::new(Default::default);

/// The kind of a menu, and the type of the files it is for (empty where that says nothing: a folder, an empty space).
type MenuKind = (&'static str, String);

/// The heights behind [`ROOM`].
///
/// WHY by file type too (issue 7866, on 1.3.6-beta.3): a video has more of Windows' rows than a picture, so the first menu of an mp4
/// after one of a jpg kept the picture's room free and had to scroll.
#[derive(Default)]
struct LateRows {
    of_type: BTreeMap<MenuKind, f32>,
    last: BTreeMap<&'static str, f32>,
    /// Whether Windows had nothing for "Show more options" the last time (issue 8518: its arrow showed for a moment and went).
    empty: BTreeMap<MenuKind, bool>,
}

impl LateRows {
    fn remember(&mut self, kind: &MenuKind, h: f32) {
        self.of_type.insert(kind.clone(), h);
        self.last.insert(kind.0, h);
    }

    /// The last height for this type of file, else the last one of the same kind of menu, else nothing.
    fn expected(&self, kind: &MenuKind) -> f32 {
        self.of_type.get(kind).or_else(|| self.last.get(kind.0)).copied().unwrap_or(0.)
    }

    fn stayed_empty(&self, kind: &MenuKind) -> bool {
        self.empty.get(kind).copied().unwrap_or(false)
    }
}
const HOVER_DELAY: Duration = Duration::from_millis(220);
/// Delay before closing submenus after the pointer leaves every open menu panel (issue 6491).
const LEAVE_DELAY: Duration = Duration::from_millis(300);

fn should_close_submenu_on_leave(setting_on: bool, any_level_hovered: bool, has_open_submenu: bool) -> bool {
    setting_on && !any_level_hovered && has_open_submenu
}

pub struct MenuView {
    /// HyperSearch opens its result actions with Right, so Left takes the user back to the list.
    pub(crate) back_on_left: bool,
    quick: Vec<Quick>,
    root: Rc<Vec<Item>>,
    /// Bumped by `set_root` (the root popup must be rebuilt).
    root_gen: u64,
    pos: Point<Pixels>,
    /// `open[d]` = index of the open submenu row in level `d`.
    open: Vec<usize>,
    /// Keyboard highlight: (level, index).
    hl: Option<(usize, usize)>,
    first_shell: Option<futures::channel::oneshot::Sender<()>>,
    /// Set for a menu that did not wait for Windows' rows: what "Show more options" does when none came ([`show_context_at_once`]).
    classic: Option<Run>,
    pending: std::collections::HashMap<&'static str, Pending>,
    /// When each pending submenu was first opened while still loading (for [`PENDING_WAIT`]).
    pending_since: std::collections::HashMap<&'static str, Instant>,
    /// The top row whose submenu stood open at "Loading…" when its rows came, and when (for [`FILLED_REST`]).
    filled: Option<(usize, Instant)>,
    /// Rows held back until their lazy items arrive (`hold_back`): added at the end, after a line, only when something came.
    held: std::collections::HashMap<&'static str, Item>,
    /// The kind of menu Windows' rows were asked for ([`MenuView::expect_rows`]).
    kind: Option<MenuKind>,
    /// "Show more options" had nothing under it in the last menu of this kind: no arrow until Windows' rows are there.
    more_was_empty: bool,
    /// The height of the rows just before Windows' rows came.
    own_h: f32,
    hover_gen: u64,
    leave_gen: u64,
    hover_levels: RefCell<std::collections::HashSet<usize>>,
    focus: FocusHandle,
    /// Set when the levels live in their own Acrylic popup windows.
    popup: Option<PopupState>,
    surface: Popup,
    dark: bool,
    /// File-list context menus use Explorer-style icons when that theme is enabled.
    explorer_context: bool,
    /// Windows' own glyphs for the menu's pictures: in the Explorer look, or asked for on their own (issue 407).
    windows_icons: bool,
    /// Some popups borrow the Explorer surface while keeping the app's original icons.
    original_icons: bool,
    /// The menu is at least this wide (see [`show_wide`]); 0 for the usual width.
    min_w: f32,
    /// Per-level measured compact widths (keyed by submenu path `open[..lv]`), measured with GPUI's text system (#6489).
    measured_widths: RefCell<BTreeMap<Vec<usize>, f32>>,
    /// What `measured_widths` was measured for: the root generation, the text scale and the font. While those
    /// hold, an open path already measured is not measured again on every render.
    measured_for: RefCell<Option<(u64, u32, SharedString)>>,
    /// Show short names under the quick icon buttons (`MenuPrefs::quick_labels`, issue 8744).
    quick_labels: bool,
    /// Per-button widths and menu width for the quick bar when `quick_labels` is on (issue 8744).
    quick_layout: RefCell<(Vec<f32>, f32)>,
    /// Measures those widths before a level has a window, and keeps the measured labels while the menu is open (`sync_popups` looks at
    /// every change of the menu, the highlight's included).
    measuring: WindowTextSystem,
    /// The highlight capsule of each level (keyed by the path of open submenus that leads to it), drawn at every paint of that level.
    glides: RefCell<BTreeMap<Vec<usize>, Glide>>,
    /// The scroll of each level's list (a level taller than the screen scrolls): a submenu opens beside its row where the row is now.
    scrolls: RefCell<Vec<ScrollHandle>>,
    /// Per level: its whole height fitted the area it was laid out in (`layout`), so it never scrolls, whatever the window
    /// made of that height (see `level_scrolls`).
    fits: RefCell<Vec<bool>>,
}

/// Popup mode: each level is a borderless Acrylic window (the material of Windows 11 menus),
/// positioned in screen space so menus are not clipped by the app window.
struct PopupState {
    /// After the deadline, keep the visible rows under the pointer when the shell finally answers (issue 1998).
    late_shell: bool,
    /// Rows can still join the first level: a compact menu keeps its full width for them (`rows_may_join`).
    full_width: bool,
    /// Height kept free under the rows until Windows' rows come (`room_for_late_rows`).
    room: f32,
    /// Where the menu was opened, in screen (logical) coordinates.
    anchor: Point<Pixels>,
    /// The display the menu must stay on.
    area: Bounds<Pixels>,
    /// That display, named to every level window (`theme::popup_display`, issue 47).
    display: Option<DisplayId>,
    /// Open level windows with the layout key they were built for (shared with `Host`, so
    /// closing never has to read the view, which may be the one being updated).
    wins: Wins,
}

/// Identifies what a level window shows; a different key means the window is rebuilt.
#[derive(Clone, PartialEq)]
struct LevelKey {
    root_gen: u64,
    path: Vec<usize>,
    bounds: Bounds<Pixels>,
}

type Wins = Rc<std::cell::RefCell<Vec<(AnyWindowHandle, LevelKey)>>>;

/// How often an open pop-up menu is looked at from outside (`watch_orphan`).
const ORPHAN_LOOK: Duration = Duration::from_millis(120);

#[derive(Clone)]
struct HostState {
    main: AnyWindowHandle,
    view: Entity<MenuView>,
    /// Focus to give back on close — kept here, not in the view, so closing from inside the
    /// menu's own handlers never has to read the view being updated.
    restore: Option<FocusHandle>,
    waiting: bool,
    popup: bool,
    /// Opened without taking the foreground (the hooked Alt+Tab switcher over a full-screen
    /// game): its windows show without activation, and the watches must not treat another
    /// program in front as a reason to put it away.
    passive: bool,
    wins: Wins,
    on_dismiss: OnDismiss,
}

struct Host(Option<HostState>);
impl Global for Host {}

fn host(cx: &App) -> Option<HostState> {
    cx.try_global::<Host>().and_then(|h| h.0.clone())
}

/// Opens `menu` at `pos` (window coordinates), replacing any open menu.
pub fn show(menu: Menu, pos: Point<Pixels>, window: &mut Window, cx: &mut App) -> Entity<MenuView> {
    show_ex(menu, pos, None, false, false, None, 0., false, None, window, cx)
}

/// Opens a file-list context menu with Explorer-style icons when its theme is enabled.
pub fn show_context(menu: Menu, pos: Point<Pixels>, window: &mut Window, cx: &mut App) -> Entity<MenuView> {
    let explorer_context = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
    show_ex(menu, pos, None, explorer_context, false, None, 0., false, None, window, cx)
}

/// [`show_context`] with the lazy submenu `hold` held back from the start (see [`MenuView::hold_back`]): taken out before the menu's
/// window is made, so the window does not open with the row's height and then shrink (issue 368).
pub fn show_context_holding(menu: Menu, pos: Point<Pixels>, hold: &'static str, window: &mut Window, cx: &mut App) -> Entity<MenuView> {
    let explorer_context = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
    show_ex(menu, pos, None, explorer_context, false, Some(hold), 0., false, None, window, cx)
}

/// [`show_context`] without the wait for Windows' own rows (`SHELL_WAIT`), for a menu that has them under "Show more options": nothing
/// in the menu itself depends on them, so it opens at once and that submenu fills when they come. The row stays whatever comes: with
/// nothing from Windows a click on it runs `classic` (Windows' own menu).
pub fn show_context_at_once(
    menu: Menu,
    pos: Point<Pixels>,
    classic: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> Entity<MenuView> {
    let explorer_context = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
    show_ex(menu, pos, None, explorer_context, false, None, 0., false, Some(Rc::new(classic)), window, cx)
}

/// Opens a file-list context menu with the original app icons.
pub fn show_context_original_icons(menu: Menu, pos: Point<Pixels>, window: &mut Window, cx: &mut App) -> Entity<MenuView> {
    let explorer_context = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
    show_ex(menu, pos, None, explorer_context, true, None, 0., false, None, window, cx)
}

/// Desktop menus match the Dock's popups in Automatic mode: glass even when their own window has none, and no glass while the Dock
/// has none.
#[cfg(windows)]
pub fn show_on_desktop(menu: Menu, pos: Point<Pixels>, window: &mut Window, cx: &mut App) -> Entity<MenuView> {
    show_ex(menu, pos, Some(desktop_has_glass()), false, false, None, 0., false, None, window, cx)
}

/// Whether the desktop's own menus and questions are on glass now.
pub(crate) fn desktop_has_glass() -> bool {
    #[cfg(windows)]
    {
        use crate::dock::look;
        desktop_glass(crate::settings::glass_available(), look::plain(), look::popup_no_glass())
    }
    #[cfg(not(windows))]
    crate::settings::glass_available()
}

/// Whether the desktop's menus ask for glass. A plain Dock ("Solid background", Performance mode) starts none for its popups, and a
/// menu that starts it anyway is see-through until the glass is there.
#[cfg(windows)]
fn desktop_glass(available: bool, plain: bool, popup_no_glass: bool) -> bool {
    available && !plain && !popup_no_glass
}

/// A menu of the Alt+Tab switcher: on glass in Automatic mode, even when its own window has no glass.
#[cfg(windows)]
pub fn show_on_glass(menu: Menu, pos: Point<Pixels>, window: &mut Window, cx: &mut App) -> Entity<MenuView> {
    show_ex(menu, pos, Some(crate::settings::glass_available()), false, false, None, 0., false, None, window, cx)
}

/// [`show_on_glass`] without taking the foreground: while Alt is held, the hooked switcher
/// never activates, so a focused menu would steal the foreground from whatever is behind it.
#[cfg(windows)]
pub fn show_on_glass_passive(menu: Menu, pos: Point<Pixels>, window: &mut Window, cx: &mut App) -> Entity<MenuView> {
    show_ex(menu, pos, Some(crate::settings::glass_available()), false, false, None, 0., true, None, window, cx)
}

/// [`show`] at least `width` wide: a menu of long names (Windows Terminal's profiles, "Developer Command Prompt for VS 18") that
/// the usual width would cut short. Its submenus are as wide.
pub fn show_wide(menu: Menu, pos: Point<Pixels>, width: f32, window: &mut Window, cx: &mut App) -> Entity<MenuView> {
    show_ex(menu, pos, None, false, false, None, width, false, None, window, cx)
}

#[allow(clippy::too_many_arguments)]
fn show_ex(
    menu: Menu,
    pos: Point<Pixels>,
    auto_liquid: Option<bool>,
    explorer_context: bool,
    original_icons: bool,
    hold: Option<&'static str>,
    min_w: f32,
    passive: bool,
    classic: Option<Run>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<MenuView> {
    if host(cx).is_some() {
        close(window, cx);
    }
    let palette = Palette::for_window(window);
    let surface = theme::popup(cx, auto_liquid.unwrap_or(palette.liquid), explorer_context);
    let restore = window.focused(cx);
    let main = window.window_handle();
    let menu = quick_with_current_keys(menu, |tip, keys| crate::keymap_editor::current_tip(tip, keys, cx));
    let menu_prefs = &cx.global::<crate::settings::Settings>().menu;
    let quick_labels = menu_prefs.effective_quick_labels();
    let menu = if menu_prefs.effective_quick_as_rows() { quick_into_rows(menu) } else { menu };
    let view = cx.new(|cx| MenuView {
        back_on_left: false,
        quick: menu.quick,
        // (rows the settings turn off leave their separators behind: two in a row, or one at an end, issue 4351)
        root: Rc::new(without_stray_separators(menu.items)),
        root_gen: 0,
        pos,
        open: Vec::new(),
        hl: None,
        first_shell: None,
        classic,
        pending: Default::default(),
        pending_since: Default::default(),
        filled: None,
        held: Default::default(),
        kind: None,
        more_was_empty: false,
        own_h: 0.,
        hover_gen: 0,
        leave_gen: 0,
        hover_levels: RefCell::new(std::collections::HashSet::new()),
        focus: cx.focus_handle(),
        popup: None,
        surface,
        dark: palette.dark,
        explorer_context,
        windows_icons: explorer_context || cx.global::<crate::settings::Settings>().menu_windows_icons,
        original_icons,
        min_w,
        measured_widths: RefCell::new(BTreeMap::new()),
        measured_for: RefCell::new(None),
        quick_labels,
        quick_layout: RefCell::new((Vec::new(), 0.)),
        measuring: WindowTextSystem::new(cx.text_system().clone()),
        glides: RefCell::new(BTreeMap::new()),
        scrolls: RefCell::new(Vec::new()),
        fits: RefCell::new(Vec::new()),
    });
    if let Some(key) = hold {
        view.update(cx, |m, _| m.hold_back(key));
    }
    if !cx.global::<crate::settings::Settings>().menu_side_buttons {
        view.update(cx, |m, _| m.root = Rc::new(expand_sides((*m.root).clone())));
    }

    let waiting = {
        let m = view.read(cx);
        m.classic.is_none() && (has_shell_row(&m.root) || m.held.contains_key("more"))
    };
    let state = HostState { main, view: view.clone(), restore, waiting, popup: false, passive, wins: Default::default(), on_dismiss: Default::default() };
    if waiting {
        // A worker's answer can already be in hand while the menu still has only our rows. Creating the window now would
        // show that short menu for one frame, then open another one higher up the screen (issue 1998).
        let (ready, rows) = futures::channel::oneshot::channel();
        view.update(cx, |m, _| m.first_shell = Some(ready));
        cx.set_global(Host(Some(state)));
        let pending = view.entity_id();
        let active = window.is_window_active();
        let timeout = cx.background_executor().timer(SHELL_WAIT);
        cx.spawn(async move |cx| {
            let _ = futures::future::select(rows, timeout).await;
            cx.update(|cx| {
                let Some(state) = host(cx).filter(|h| h.waiting && h.view.entity_id() == pending) else { return };
                cx.set_global(Host(None));
                let dismissed = state.on_dismiss.clone();
                let shown = main.update(cx, |_, window, cx| {
                    let show = state.passive || !active || window.is_window_active();
                    if show {
                        present_menu(state, window, cx);
                    }
                    show
                });
                // The window went to the back while its menu waited, and the menu never shows. A window that left its own closing to
                // the menu's (HyperSearch, a list box: `on_dismiss_for`) is told here, or it stayed on the screen behind the others.
                if !shown.unwrap_or(false) {
                    tell_dismissed(&dismissed, cx);
                }
            });
        }).detach();
    } else {
        present_menu(state, window, cx);
    }
    view
}

/// Whether the first level can still get rows after it opened: the shell is late, and its rows go into the menu itself or bring the
/// held-back "Show more options" with them. A compact menu then opens at its full width: fitted to the rows it has, it would have to
/// cut the late ones off or change its width under the pointer.
fn rows_may_join(late_shell: bool, more_held: bool, in_submenu: bool) -> bool {
    late_shell && (more_held || !in_submenu)
}

/// The row of a submenu that stayed empty, as a row that does `run`: the same name, picture and place.
fn opens_classic(row: &Item, run: Run) -> Item {
    let Item::Sub { hint, mnemonic, label, icon, .. } = row else { return row.clone() };
    let mut item = Item::action(label.clone(), icon.clone(), move |w, cx| run(w, cx)).mnemonic(*mnemonic);
    if let Item::Action { was_sub, .. } = &mut item {
        *was_sub = true;
    }
    match hint {
        Some(h) => item.hint(h.clone()),
        None => item,
    }
}

fn has_shell_row(items: &[Item]) -> bool {
    items.iter().any(|item| matches!(item, Item::Sub { items: Sub::Pending { key: "more", .. }, .. }))
}

fn present_menu(mut state: HostState, window: &mut Window, cx: &mut App) {
    state.waiting = false;
    let view = state.view.clone();
    // Acrylic popups (Windows 11); RF_INWINDOW_MENU=1 or a failure falls back to drawing the
    // menu inside the window.
    if !in_window_menus() {
        let anchor = window.bounds().origin + view.read(cx).pos;
        let area = window.display(cx).map(|d| d.bounds()).unwrap_or_else(|| window.bounds());
        let display = crate::theme::popup_display(window, cx);
        let wins = state.wins.clone();
        let in_submenu = !cx.global::<crate::settings::Settings>().menu.effective_inline_more();
        view.update(cx, |m, _| {
            let waited = m.first_shell.take().is_some();
            let late_shell = waited || m.classic.is_some();
            let full_width = rows_may_join(late_shell, m.held.contains_key("more"), in_submenu);
            let late = m.kind.as_ref().filter(|_| waited).map_or(0., |kind| ROOM.lock().expected(kind));
            let h = popup_height(&m.root, !m.quick.is_empty(), m.show_quick_labels(), &liquid::metrics(m.surface.glass()), m.bordered());
            let room = room_for_late_rows(f32::from(area.bottom()), f32::from(anchor.y), h, late);
            m.popup = Some(PopupState { anchor, area, display, wins, late_shell, full_width, room });
        });
        state.popup = true;
        cx.set_global(Host(Some(state.clone())));
        gpui_platform_windows::KEEP_ACTIVE_LOOK.store(true, std::sync::atomic::Ordering::Relaxed);
        if sync_popups(&view, cx) {
            // follow level changes (submenus opening, shell items arriving)
            cx.observe(&view, |view, cx| {
                if host(cx).is_some_and(|h| h.view == view) {
                    sync_popups(&view, cx);
                }
            })
            .detach();
            watch_orphan(view, cx);
            return;
        }
        log::warn!("menu: popup window failed, drawing in-window");
        gpui_platform_windows::KEEP_ACTIVE_LOOK.store(false, std::sync::atomic::Ordering::Relaxed);
        view.update(cx, |m, _| m.popup = None);
        state.popup = false;
    }
    let passive = state.passive;
    cx.set_global(Host(Some(state)));
    if !passive {
        window.focus(&view.read(cx).focus.clone(), cx);
    }
    window.refresh();
}

/// Menus drawn inside the window instead of in popup windows of their own: with RF_INWINDOW_MENU=1, and always on Linux, where a
/// Wayland program cannot place a window of its own: the compositor put every menu where it puts any new window (Hyprland tiled
/// it beside the app, issue 2).
pub fn in_window_menus() -> bool {
    cfg!(target_os = "linux") || std::env::var_os("RF_INWINDOW_MENU").is_some()
}

/// Whether any menu is open (toolbar buttons hide their tooltips meanwhile).
pub fn is_open(cx: &App) -> bool {
    host(cx).is_some()
}

/// Whether `view` is the menu that is open now (a menu that was replaced or closed is not).
pub fn is_showing(view: &Entity<MenuView>, cx: &App) -> bool {
    host(cx).is_some_and(|h| h.view == *view)
}

/// Whether an open menu belongs to `window`.
pub fn is_open_for(window: WindowId, cx: &App) -> bool {
    host(cx).is_some_and(|h| h.main.window_id() == window)
}

/// Runs `f` if the open menu for `window` closes without giving focus back to `window`
/// (e.g. the user clicked outside into another window).
pub fn on_dismiss_for(window: WindowId, f: impl FnOnce(&mut App) + 'static, cx: &mut App) {
    if let Some(h) = host(cx).filter(|h| h.main.window_id() == window) {
        *h.on_dismiss.borrow_mut() = Some(Box::new(f));
    }
}

/// Puts the keyboard's highlight on row `ix` of the menu's first level (the drive list of Alt+F1 opens on the pane's own drive).
pub fn highlight(view: &Entity<MenuView>, ix: usize, cx: &mut App) {
    view.update(cx, |m, cx| {
        if ix < m.root.len() {
            m.hl = Some((0, ix));
            cx.notify();
        }
    });
}

/// The open in-window menu, if it belongs to `window` (the workspace paints it as its top layer).
pub fn current(window: &Window, cx: &App) -> Option<Entity<MenuView>> {
    let h = host(cx)?;
    (!h.waiting && !h.popup && h.main == window.window_handle()).then_some(h.view)
}

/// The screen rectangle of a window of ours (device px); `None` when it is gone.
#[cfg(windows)]
fn screen_rect(w: AnyWindowHandle, cx: &mut App) -> Option<rf_win::dock::layout::Rect> {
    let hwnd = w.update(cx, |_, window, _| crate::look::window::hwnd_of(window)).ok()?;
    let mut r = windows::Win32::Foundation::RECT::default();
    // SAFETY: a plain read of a window's rectangle.
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(windows::Win32::Foundation::HWND(hwnd as *mut _), &mut r).ok()? };
    Some(rf_win::dock::layout::Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom })
}

#[cfg(not(windows))]
fn screen_rect(_w: AnyWindowHandle, _cx: &mut App) -> Option<rf_win::dock::layout::Rect> {
    None
}

/// Whether the window in front belongs to this process.
#[cfg(windows)]
fn front_is_ours() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    // SAFETY: plain reads.
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            // (nothing is in front for the moment between two windows: not another program's)
            return true;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        pid == windows::Win32::System::Threading::GetCurrentProcessId()
    }
}

/// Whether a screen-capture program's overlay is in front (Win+Shift+S, Print Screen: `dock::fullscreen::is_capture_overlay`). A
/// pop-up of ours that loses the foreground to it stays, to be in the picture, as Windows' own menus and the dock's panels do
/// (`dock::panel::watch_once`); it closed, and so could never be in a screenshot.
pub(crate) fn capture_in_front() -> bool {
    let fg = rf_win::dock::foreground_root();
    fg != 0 && rf_win::dock::fullscreen::is_capture_overlay(fg)
}

/// `observe_window_activation` for a pop-up of ours that goes when its window stops being the active one: `lost` runs then. Under a
/// screenshot's overlay ([`capture_in_front`]) it waits, and once the overlay is gone runs only if the window is still not the active
/// one: the overlay mostly gives the foreground back to it, but when it does not (the capture program's own window comes up, or a
/// click went elsewhere) the window is not told again that it is not active.
pub(crate) fn observe_lost<T: 'static>(window: &mut Window, cx: &mut Context<T>, lost: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static) -> Subscription {
    let lost = Rc::new(lost);
    cx.observe_window_activation(window, move |this, window, cx| {
        if window.is_window_active() {
            return;
        }
        // (no window in front: the foreground is changing hands, perhaps to the overlay; the next look, one ORPHAN_LOOK later, decides,
        // and a foreground that is still none then, UAC's secure desktop, is no capture)
        if rf_win::dock::foreground_root() != 0 && !capture_in_front() {
            lost(this, window, cx);
            return;
        }
        let lost = lost.clone();
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(ORPHAN_LOOK).await;
                if this.upgrade().is_none() {
                    return;
                }
                if capture_in_front() {
                    continue;
                }
                let _ = this.update_in(cx, |this, window, cx| {
                    if !window.is_window_active() {
                        lost(this, window, cx);
                    }
                });
                return;
            }
        })
        .detach();
    })
}

/// Ends the active look `owner` kept while a pop-up of ours had the keyboard. Windows told the window that it is not the active one
/// when the pop-up opened, and that was passed over; it does not say so again when the pop-up goes because another program came to
/// the front, and the window kept its active title bar and material behind that program.
pub(crate) fn end_active_look(owner: AnyWindowHandle, cx: &mut App) {
    use std::sync::atomic::Ordering::Relaxed;
    gpui_platform_windows::KEEP_ACTIVE_LOOK.store(false, Relaxed);
    cx.spawn(async move |cx| {
        // (not at once: a pop-up that was closed by a key or a command gives the front back to its window just after this, and none is
        // in front for a moment while a click elsewhere brings its window there)
        for _ in 0..5 {
            cx.background_executor().timer(Duration::from_millis(50)).await;
            // another pop-up is open: its own end decides
            if gpui_platform_windows::KEEP_ACTIVE_LOOK.load(Relaxed) {
                return;
            }
            let front = rf_win::window::foreground();
            if front != 0 {
                let hwnd = cx.update(|cx| owner.update(cx, |_, window, _| crate::look::window::hwnd_of(window)).unwrap_or(0));
                if hwnd != 0 && hwnd != front {
                    rf_win::window::look_inactive(hwnd);
                }
                return;
            }
        }
    })
    .detach();
}

#[cfg(not(windows))]
fn front_is_ours() -> bool {
    true
}

/// Whether the orphan watch should put this menu away. A passive menu is never in front on
/// purpose (a full-screen game may be), so another program in front is not a reason to put
/// it away; only a press outside its windows is.
fn menu_put_away(passive: bool, outside: bool, front_is_ours: bool, open_ms: u64) -> bool {
    if passive {
        outside
    } else {
        rf_win::dock::panel::menu_orphaned(outside, front_is_ours, open_ms)
    }
}

/// Watches an open pop-up menu from outside and puts it away when the usual way cannot (`geo::menu_orphaned`: a menu whose window
/// never got the foreground is never told that it lost it). A look every [`ORPHAN_LOOK`] while this menu is the open one; nothing
/// runs once it is closed.
fn watch_orphan(view: Entity<MenuView>, cx: &mut App) {
    use rf_win::dock::panel as geo;
    let opened = Instant::now();
    cx.spawn(async move |cx| {
        let mut was_down = geo::any_button_down();
        loop {
            cx.background_executor().timer(ORPHAN_LOOK).await;
            let go_on = cx.update(|cx| {
                let Some(h) = host(cx).filter(|h| h.view == view && h.popup) else { return false };
                if crate::snip::active(cx) {
                    was_down = geo::any_button_down();
                    return true;
                }
                let down = geo::any_button_down();
                let pressed = down && !std::mem::replace(&mut was_down, down);
                was_down = down;
                let wins: Vec<AnyWindowHandle> = h.wins.borrow().iter().map(|w| w.0).collect();
                // (a press counts as outside only when every window of the menu could be asked and none holds the pointer)
                let outside = pressed
                    && geo::cursor().is_some_and(|c| {
                        let rects: Vec<_> = wins.iter().filter_map(|w| screen_rect(*w, cx)).collect();
                        rects.len() == wins.len() && !rects.iter().any(|r| r.contains(c.0, c.1))
                    });
                // (a screenshot is being taken: the overlay is in front and the user drags over it, see `capture_in_front`)
                if menu_put_away(h.passive, outside, front_is_ours(), opened.elapsed().as_millis() as u64) && !capture_in_front() {
                    log::info!("menu: put away by its watch (it was not the window in front)");
                    let _ = h.main.update(cx, |_, window, cx| close_inner(false, window, cx));
                    return false;
                }
                true
            });
            if !go_on {
                break;
            }
        }
    })
    .detach();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AfterClose {
    Restore,
    RefreshMain,
    DismissOwner,
}

fn after_close(restore_window: bool, main_is_active: bool) -> AfterClose {
    if restore_window {
        AfterClose::Restore
    } else if main_is_active {
        AfterClose::RefreshMain
    } else {
        AfterClose::DismissOwner
    }
}

/// Closes the open menu (if any) and gives focus back. `window` is the window whose handler
/// asks (the app window, or one of the menu's own popups).
pub fn close(window: &mut Window, cx: &mut App) {
    close_inner(true, window, cx);
}

/// The content of `window` was scrolled: a menu that window opened in popup windows of its own closes. (A menu drawn inside the
/// window hears the wheel itself, and the wheel over a popup goes to that popup, whose long list scrolls.)
pub fn close_scrolled_under(window: &mut Window, cx: &mut App) {
    if host(cx).is_some_and(|h| h.popup && !h.waiting && !h.passive && h.main == window.window_handle()) {
        close(window, cx);
    }
}

type OnDismiss = Rc<RefCell<Option<Box<dyn FnOnce(&mut App)>>>>;

/// Runs what [`on_dismiss_for`] left, once. (Taken out first: it may open or close a menu itself.)
fn tell_dismissed(on_dismiss: &OnDismiss, cx: &mut App) {
    let cb = on_dismiss.borrow_mut().take();
    if let Some(cb) = cb {
        cb(cx);
    }
}

fn close_inner(restore_window: bool, window: &mut Window, cx: &mut App) {
    let Some(h) = host(cx) else { return };
    cx.set_global(Host(None));
    if h.waiting {
        // (closed while it waited, by a window that is no longer in front: as above)
        if !window.is_window_active() {
            cx.defer(move |cx| tell_dismissed(&h.on_dismiss, cx));
        }
        return;
    }
    if !h.popup {
        if !h.passive {
            if let Some(f) = h.restore {
                window.focus(&f, cx);
            }
        }
        window.refresh();
        return;
    }
    end_active_look(h.main, cx);
    let wins: Vec<AnyWindowHandle> = h.wins.borrow().iter().map(|w| w.0).collect();
    // after the current update: a window can't be removed while it is the one being updated
    cx.defer(move |cx| {
        for w in wins {
            let _ = w.update(cx, |_, window, _| window.remove_window());
        }
        // A menu opened meanwhile (a right click on another file while this one was open, which closes this one first): the app's
        // window is not activated again, that took the new menu's windows out of the front and so closed the new menu at once
        // (issue 203: "Right-clicking on another file ... only dismisses the previous context menu").
        if host(cx).is_some() {
            return;
        }
        let passive = h.passive;
        match after_close(restore_window, cx.active_window() == Some(h.main)) {
            // a passive menu never took the foreground, so closing it must not take it back
            // either: its owner is only refreshed, and brings itself to front when it chooses
            AfterClose::Restore if !passive => {
                let hwnd = h.main
                    .update(cx, |_, window, cx| {
                        if let Some(f) = &h.restore {
                            window.focus(f, cx);
                        }
                        window.refresh();
                        crate::look::window::hwnd_of(window)
                    })
                    .unwrap_or(0);
                if hwnd != 0 {
                    cx.spawn(async move |_| rf_win::window::bring_to_front_quietly(hwnd)).detach();
                }
            }
            AfterClose::Restore | AfterClose::RefreshMain => {
                let _ = h.main.update(cx, |_, window, _| window.refresh());
            }
            AfterClose::DismissOwner => {
                tell_dismissed(&h.on_dismiss, cx);
            }
        }
    });
}

/// Whether closing a menu after running a command should re-activate the window that owned the menu.
/// Skipped if another menu opened meanwhile (issue 203) or if the command opened a new window
/// (issue 658: GPUI's `activate_window()` runs asynchronously on the next loop turn and would pull
/// focus back from the newly opened window). A passive menu's owner is never brought to the
/// foreground either: the press that ran the item is the user's explicit action, and the
/// program behind (a full-screen game) stays in front until the switcher chooses a window.
fn should_reactivate_menu_owner<T: PartialEq>(menu_reopened: bool, before: &[T], now: &[T], passive: bool) -> bool {
    !passive && !menu_reopened && !now.iter().any(|id| !before.contains(id))
}

/// Runs a menu command in the app window (never in a popup), after the menu is gone.
fn run_in_main(run: Run, window: &mut Window, cx: &mut App) {
    let Some(h) = host(cx) else {
        run(window, cx);
        return;
    };
    if !h.popup {
        close(window, cx);
        run(window, cx);
        return;
    }
    let before: Vec<WindowId> = cx.windows().into_iter().map(|w| w.window_id()).collect();
    let passive = h.passive;
    cx.set_global(Host(None));
    end_active_look(h.main, cx);
    let wins: Vec<AnyWindowHandle> = h.wins.borrow().iter().map(|w| w.0).collect();
    let main = h.main;
    let restore = h.restore;
    cx.defer(move |cx| {
        for w in wins {
            let _ = w.update(cx, |_, window, _| window.remove_window());
        }
        let _ = main.update(cx, |_, window, cx| {
            if !passive {
                if let Some(f) = &restore {
                    window.focus(f, cx);
                }
            }
            window.refresh();
            run(window, cx);
        });
        // Two-step defer: runs after commands that defer opening a new window (OpenInNewWindow,
        // sidebar menu, detach_tab) and after dispatched actions whose handlers defer it (NewWindow).
        cx.defer(move |cx| {
            cx.defer(move |cx| {
                let now: Vec<WindowId> = cx.windows().into_iter().map(|w| w.window_id()).collect();
                if should_reactivate_menu_owner(host(cx).is_some(), &before, &now, passive) {
                    let hwnd = main.update(cx, |_, window, _| crate::look::window::hwnd_of(window)).unwrap_or(0);
                    if hwnd != 0 {
                        cx.spawn(async move |_| rf_win::window::bring_to_front_quietly(hwnd)).detach();
                    }
                }
            });
        });
    });
}

/// Opens / rebuilds / closes level windows to match the menu state. False if the root popup
/// could not be created.
fn sync_popups(view: &Entity<MenuView>, cx: &mut App) -> bool {
    let (wanted, have, dark, display, surface) = {
        let m = view.read(cx);
        let Some(pp) = &m.popup else { return false };
        let display = pp.display;
        // Measured before the windows are made. Measured at the first drawing instead, a compact menu opened at the full width, and a
        // second window at its own width opened over that one: an empty frame, or two of them, before the rows.
        m.measure_levels(cx);
        let rects = m.layout(pp.area, pp.anchor);
        let wanted: Vec<LevelKey> = rects
            .iter()
            .enumerate()
            // LevelView observes the rows: the root window is kept for late rows, and made taller for them where there is room.
            .map(|(lv, r)| LevelKey {
                root_gen: if lv == 0 && pp.late_shell { 0 } else { m.root_gen },
                path: m.open[..lv].to_vec(),
                bounds: *r,
            })
            .collect();
        let have: Vec<(AnyWindowHandle, LevelKey)> = pp.wins.borrow().clone();
        (wanted, have, m.dark, display, m.surface)
    };
    let passive = host(cx).map(|h| h.passive).unwrap_or(false);
    let mut have = have;
    // (only with no submenu beside it and not for a passive menu: the resize brings the window to the front. App-drawn glass is made
    // for the size its window has.)
    if have.len() == 1 && wanted.len() == 1 && !passive && !surface.glass() && grows_in_place(&have[0].1, &wanted[0]) {
        // (`set_bounds` takes the whole window as it was made; `resize` would add the frame's pixels to it)
        let bounds = wanted[0].bounds;
        if have[0].0.update(cx, |_, window, _| window.set_bounds(bounds, None)).is_ok() {
            have[0].1 = wanted[0].clone();
        }
    }
    let keep = have.iter().zip(&wanted).take_while(|(h, w)| h.1 == **w).count();
    let mut wins: Vec<(AnyWindowHandle, LevelKey)> = have[..keep].to_vec();
    // open the new ones first (so focus moves to a menu window, never to nothing — a passive
    // menu never takes it, so its first level opens unfocused like a submenu), then drop
    // the stale ones
    for (lv, key) in wanted.iter().enumerate().skip(keep) {
        // a level that only changed its size or place (rows that came late) takes its old window's spot without a fade
        let replaces = lv < have.len() && have[lv].1.root_gen == key.root_gen && have[lv].1.path == key.path;
        match open_level(view.clone(), lv, key.bounds, lv == 0 && !passive, replaces, dark, display, surface, passive, cx) {
            Some(h) => wins.push((h, key.clone())),
            None if lv == 0 => return false,
            None => break,
        }
    }
    let stale: Vec<AnyWindowHandle> = have[keep..].iter().map(|h| h.0).collect();
    if let Some(pp) = &view.read(cx).popup {
        *pp.wins.borrow_mut() = wins;
    }
    if !stale.is_empty() {
        cx.defer(move |cx| {
            for w in stale {
                let _ = w.update(cx, |_, window, _| window.remove_window());
            }
        });
    }
    true
}

/// Whether Windows is asked to round a menu's window: an opaque one, on Windows 11, which does not round a popup window unasked.
/// The plain menu (the Black theme without glass, a Windows 11 without materials) is opaque too and was never asked: the desktop's
/// right-click menu had square corners.
fn windows_rounds(surface: Popup, os_corners: bool, build: u32) -> bool {
    build >= 22000 && (surface == Popup::Plain || (surface == Popup::Card && os_corners))
}

/// The background a level's window is made with. GPUI shows a see-through popup at once, since the glass needs a window that is on the
/// screen to start, and any other one together with its first frame. The solid menu is see-through only for its round corners: it stood
/// there empty before its rows were drawn. So it is made opaque and gets its own background before anything is drawn.
fn made_with(surface: Popup, background: WindowBackgroundAppearance) -> WindowBackgroundAppearance {
    if surface.glass() { background } else { surface.background(false) }
}

/// Whether a level's window is an opaque card that Windows 11 rounds: the popup fill is then painted square under the rounded
/// card, because the white clear of the opaque window showed in the corners where Windows' rounding and the card's own rounded
/// edge do not meet (issue 4333).
fn needs_square_fill(surface: Popup, os_corners: bool) -> bool {
    surface == Popup::Card && os_corners
}

#[allow(clippy::too_many_arguments)]
fn open_level(
    view: Entity<MenuView>,
    level: usize,
    bounds: Bounds<Pixels>,
    focus: bool,
    replaces: bool,
    dark: bool,
    display: Option<DisplayId>,
    surface: Popup,
    passive: bool,
    cx: &mut App,
) -> Option<AnyWindowHandle> {
    let liquid = surface.glass();
    // Settings › "ClearType text": an opaque menu's window is opaque too, and Windows rounds its corners. Only Windows 11 rounds a
    // window's corners: on Windows 10 that opaque square window showed its four corners white around the rounded panel (issue 4333),
    // so there the menu keeps the transparent window whose corners clear, as the flyouts do.
    let os_corners = crate::settings::solid_cleartype() && rf_win::osver::build() >= 22000;
    let background = surface.background(!os_corners);
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        display_id: display,
        titlebar: None,
        focus,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: made_with(surface, background),
        // GPUI draws a window that is not the active one at 30 frames a second at most (`inactive_frame_interval`, 33 ms), and a
        // submenu's window never is: the keys stay with the first level. Its highlight then came up to 33 ms after the pointer and
        // its glide ran in three or four steps, two rows behind a moving pointer (Discord, 2026-12-10: measured with the pointer of a
        // real hand, the first level drew every 3 ms and the submenu every 33 ms). A menu's window lives only while the menu is open.
        inactive_frame_interval: None,
        ..Default::default()
    };
    let r = cx.open_window_sync(opts, move |w, cx| {
        rf_win::window::set_title(crate::look::window::hwnd_of(w), &crate::t!("Menü"));
        if made_with(surface, background) != background {
            w.set_background_appearance(background);
        }
        let hwnd = theme::style_popup(w, cx, dark, liquid);
        // DWM faded the new window in over the list although its menu was already on the screen: the menu flickered when the
        // shell's rows came after it had opened (issue 5499).
        if replaces {
            rf_win::window::set_no_transitions(hwnd);
        }
        if windows_rounds(surface, os_corners, rf_win::osver::build()) {
            rf_win::window::set_rounded_no_border(hwnd);
        }
        if passive {
            // a passive menu stands over a full-screen program: a click must reach the menu without
            // activating its window and taking the foreground at the press
            rf_win::window::answer_no_activate(hwnd);
        }
        crate::glass::keep_out_of_capture(hwnd);
        // A submenu never takes the focus, and Windows draws an inactive window's Acrylic flat grey.
        if !focus {
            rf_win::window::look_active(hwnd);
        }
        cx.new(|cx| LevelView::new(view, level, surface, dark, passive, os_corners, w, cx))
    });
    match r {
        Ok(h) => Some(h.into()),
        Err(e) => {
            log::warn!("menu popup: {e:#}");
            None
        }
    }
}

/// One level of a popup menu, filling its own Acrylic window.
struct LevelView {
    menu: Entity<MenuView>,
    level: usize,
    surface: Popup,
    passive: bool,
    focus: FocusHandle,
    /// The glass behind this level's window, in the liquid look.
    glass: Option<PopupGlass>,
    /// The popup fill painted square under the rounded card (see [`needs_square_fill`]).
    square_fill: bool,
    _watch: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl LevelView {
    fn new(
        menu: Entity<MenuView>,
        level: usize,
        surface: Popup,
        dark: bool,
        passive: bool,
        os_corners: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Settings › Appearance › "Text size": a window of its own does not get the main window's base size, which its texts are given in
        window.set_rem_size(px(crate::settings::text_rem()));
        let subs = vec![
            cx.observe(&menu, |_, _, cx| cx.notify()),
            // clicking anywhere outside the menu's windows closes it
            observe_lost(window, cx, |this: &mut Self, _, cx| {
                // a passive menu never is the active window by design, so losing (or never
                // getting) activation is normal and must not put it away
                if this.passive {
                    return;
                }
                let menu = this.menu.clone();
                cx.defer(move |cx| {
                    let Some(h) = host(cx).filter(|h| h.view == menu) else { return };
                    let ours: Vec<AnyWindowHandle> = h.wins.borrow().iter().map(|w| w.0).collect();
                    let active = cx.active_window();
                    if active.is_none_or(|a| !ours.contains(&a)) {
                        let _ = h.main.update(cx, |_, window, cx| close_inner(false, window, cx));
                    }
                });
            }),
        ];
        let focus = cx.focus_handle();
        if level == 0 && !passive {
            window.focus(&focus, cx);
        }
        let glass = surface.glass().then(|| PopupGlass::start(crate::look::window::hwnd_of(window), dark));
        let watch = glass.is_some().then(|| glass_watch::watch(cx, |this: &mut Self| this.glass.as_mut()));
        let square_fill = needs_square_fill(surface, os_corners);
        Self { menu, level, surface, passive, focus, glass, square_fill, _watch: watch, _subs: subs }
    }
}

impl Render for LevelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let level = self.level;
        let vh = f32::from(window.viewport_size().height);
        let panel = self.menu.update(cx, |m, cx| {
            let levels = m.levels();
            levels.get(level).cloned().map(|items| {
                m.render_level(level, &items, &p, Some(vh), cx)
            })
        });
        // the highlight capsule is still gliding: draw again next frame (and only then)
        if self.menu.read(cx).glide_busy(level) {
            window.request_animation_frame();
        }
        let fill = p.popup_fill(self.surface, self.glass.as_ref());
        let card = self.surface.panel(div(), p.border)
            .size_full()
            .bg(fill)
            .track_focus(&self.focus)
            // (a window of its own, opened without the main window's root: the font chosen in Settings is set here, issue 913)
            .font_family(cx.global::<rf_ui::Theme>().font_family.clone())
            .text_color(p.text)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                this.menu.update(cx, |m, cx| m.on_key(ev, window, cx));
            }))
            .children(rf_ui::wheel_pan::in_window(window, cx))
            .children(panel);
        // The opaque window clears to white, and Windows' rounded window corners and the card's own rounded edge do not quite
        // meet: without the square fill the white clear showed through along the corners (issue 4333).
        div().size_full().when(self.square_fill, |d| d.bg(fill)).child(card)
    }
}

// ---------- shell icons: one RenderImage per distinct bitmap, reused across menus ----------

#[derive(Default)]
struct IconCache(std::collections::HashMap<u64, Arc<RenderImage>>);
impl Global for IconCache {}

fn cached_bgra_image(
    key: u64,
    width: u32,
    height: u32,
    make_bgra: impl FnOnce() -> Vec<u8>,
    cx: &mut App,
) -> Option<Arc<RenderImage>> {
    if !cx.has_global::<IconCache>() {
        cx.set_global(IconCache::default());
    }
    if let Some(img) = cx.global::<IconCache>().0.get(&key) {
        return Some(img.clone());
    }
    let buf = image::RgbaImage::from_raw(width, height, make_bgra())?;
    let img = Arc::new(RenderImage::new(vec![image::Frame::new(buf)]));
    let cache = &mut cx.global_mut::<IconCache>().0;
    if cache.len() >= 256 {
        // rare (hundreds of distinct extension icons): start over, free the atlas tiles
        let old: Vec<Arc<RenderImage>> = cache.drain().map(|(_, v)| v).collect();
        cx.defer(move |cx| {
            for img in old {
                cx.drop_image(img, None);
            }
        });
    }
    cx.global_mut::<IconCache>().0.insert(key, img.clone());
    Some(img)
}

pub fn shell_icon(icon: &rf_win::ctxmenu::ShellIcon, cx: &mut App) -> Option<Arc<RenderImage>> {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (icon.width, icon.height, false).hash(&mut h);
    icon.bgra.hash(&mut h);
    cached_bgra_image(h.finish(), icon.width, icon.height, || icon.bgra.clone(), cx)
}

/// Converts a shell context-menu icon into a [`MenuIcon`]: monochrome 1-bit masks keep their mask
/// so they are tinted in the active menu palette's text colour when drawn (issue 397).
pub fn shell_menu_icon(icon: &rf_win::ctxmenu::ShellIcon, cx: &mut App) -> MenuIcon {
    if icon.monochrome {
        MenuIcon::Mask(Arc::new(icon.clone()))
    } else {
        shell_icon(icon, cx).map(MenuIcon::Image).unwrap_or(MenuIcon::None)
    }
}

/// Tints a monochrome BGRA mask (`alpha = 0` transparent background, `alpha = 255` foreground ink)
/// in `color`, returning straight-alpha BGRA bytes for GPUI `RenderImage`.
fn tint_monochrome_bgra(mask_bgra: &[u8], color: Hsla) -> Vec<u8> {
    let c: gpui::Rgba = color.into();
    let ch = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let (r, g, b, a) = (ch(c.r), ch(c.g), ch(c.b), ch(c.a));
    let mut out = Vec::with_capacity(mask_bgra.len());
    for px in mask_bgra.chunks_exact(4) {
        let alpha = ((px[3] as u16 * a as u16 + 127) / 255) as u8;
        if alpha == 0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            out.extend_from_slice(&[b, g, r, alpha]);
        }
    }
    out
}

fn shell_mask_image(icon: &rf_win::ctxmenu::ShellIcon, color: Hsla, cx: &mut App) -> Option<Arc<RenderImage>> {
    use std::hash::{Hash, Hasher};
    let c: gpui::Rgba = color.into();
    let ch = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let rgba_key = (ch(c.r), ch(c.g), ch(c.b), ch(c.a));
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (icon.width, icon.height, true, rgba_key).hash(&mut h);
    icon.bgra.hash(&mut h);
    cached_bgra_image(h.finish(), icon.width, icon.height, || tint_monochrome_bgra(&icon.bgra, color), cx)
}

/// What the highlight capsule of one level does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Capsule {
    /// Sits behind this row.
    Row(usize),
    /// The pointer is on a row that cannot be chosen: no capsule is drawn, but its place is kept.
    Hidden,
    /// No row has it (and it forgets its place).
    Gone,
}

/// The row the highlight capsule sits behind in level `lv`: the keyboard's or the pointer's row (`hl` is (level, row)), else the row
/// whose submenu is open (`open[lv]`).
fn capsule_target(hl: Option<(usize, usize)>, open: &[usize], lv: usize, items: &[Item]) -> Capsule {
    let on_level = hl.filter(|&(l, ix)| l == lv && ix < items.len());
    if let Some((_, ix)) = on_level.filter(|&(_, ix)| items[ix].selectable() && !matches!(items[ix], Item::Pair { .. })) {
        return Capsule::Row(ix);
    }
    if let Some(ix) = open.get(lv).copied().filter(|&ix| ix < items.len()) {
        return Capsule::Row(ix);
    }
    if on_level.is_some() { Capsule::Hidden } else { Capsule::Gone }
}

/// A list without separators at its ends or two in a row (what is left when a row between them goes).
pub(crate) fn without_stray_separators(items: Vec<Item>) -> Vec<Item> {
    let mut out: Vec<Item> = Vec::with_capacity(items.len());
    for it in items {
        if matches!(it, Item::Separator) && out.last().is_none_or(|l| matches!(l, Item::Separator)) {
            continue;
        }
        out.push(it);
    }
    while matches!(out.last(), Some(Item::Separator)) {
        out.pop();
    }
    out
}

fn level_height(items: &[Item], quick: bool, quick_labels: bool, m: &Metrics) -> f32 {
    m.pad_y * 2. + if quick { quick_h(m, quick_labels) } else { 0. } + items.iter().map(|i| i.height(m)).sum::<f32>()
}

/// The height a level's own window is opened at: `level_height` counts the content only, but the opaque panel's `border_1`
/// sits inside that window, so the window needs a pixel more at the top and at the bottom or the border eats into the
/// padding (issue 1877: the last row's highlight 3 px from the bottom border against 5 px at the sides). The glass
/// panels have no border and open at `level_height` itself.
fn popup_height(items: &[Item], quick: bool, quick_labels: bool, m: &Metrics, opaque: bool) -> f32 {
    level_height(items, quick, quick_labels, m) + if opaque { 2. * f32::from(rf_ui::tokens::BORDER) } else { 0. }
}

/// Where the first level of a menu of height `h` stands inside `ay..=bottom` when it is opened at `py`: under the pointer when it
/// fits there and only as far up as the bottom edge makes it go when it does not. Putting its bottom on the pointer instead sent
/// the whole menu a menu height away from the click near the bottom of the screen (issue 2539). A click within `EDGE` of the top
/// edge still hangs from the top edge (issue 1795).
fn menu_y(ay: f32, bottom: f32, py: f32, h: f32) -> f32 {
    py.clamp(ay + EDGE, (bottom - EDGE - h).max(ay + EDGE))
}

/// A late extension must not move the commands already under the pointer (issue 1998): the top edge stays. The menu grows down as far
/// as the screen has room, and only what does not fit there scrolls. (With the height kept too, a menu with half a screen free under
/// it hid its last row under a scroll bar.)
fn root_placement(ay: f32, bottom: f32, py: f32, h: f32, shown: Option<(f32, f32)>) -> (f32, f32) {
    let Some((y, height)) = shown else { return (menu_y(ay, bottom, py, h), h) };
    (y, h.min((bottom - EDGE - y).max(height)))
}

/// The height a menu of height `h` opened at `py` keeps free for rows that are still coming, `late` high the last time: all of it
/// when they would not fit under the menu, else nothing.
///
/// WHY (issue 7866): the top edge stays when they come (issue 1998). Near the bottom of the screen a menu with Windows' rows in it
/// then had to scroll whenever Windows took longer than `SHELL_WAIT`, and stood higher with every row in view when it did not.
fn room_for_late_rows(bottom: f32, py: f32, h: f32, late: f32) -> f32 {
    if py + h + late > bottom - EDGE { late } else { 0. }
}

/// Whether the first level's window can be made taller where it stands, in place of a new window over it: the same menu with rows that
/// came late, the same corner and width. (A new window shows its material a frame or more before its rows.)
fn grows_in_place(have: &LevelKey, wanted: &LevelKey) -> bool {
    have.root_gen == wanted.root_gen
        && have.path == wanted.path
        && have.bounds.origin == wanted.bounds.origin
        && have.bounds.size.width == wanted.bounds.size.width
        && have.bounds.size.height < wanted.bounds.size.height
}

/// How much taller than its area a level may be before it scrolls: one pixel.
///
/// WHY (issues 3373 and 3384, 1.3.0-beta.2: "all right-click menus show a scroll bar" on one PC and not on another, at 175% on the
/// first). The area is the popup window's height as Windows made it, and a window is a whole number of device pixels high: at a
/// display scaling above 100% the height asked for loses up to one device pixel, which is 0.57 of ours at 175% and 0.8 at 125%.
/// With the half pixel allowed before, a menu whose height fell on the wrong side of that got a scroll bar for a sliver nobody
/// could scroll. One of ours is never less than one of the device's, so a level that fits its window never scrolls.
const FIT_SLACK: f32 = 1.0;

/// Where a submenu `width` wide starts beside a parent menu at `parent` that is `parent_w` wide. Pure.
fn submenu_x_for(parent: f32, parent_w: f32, width: f32, left: f32, right: f32, rtl: bool) -> f32 {
    let (after, before) = (parent + parent_w - 2., parent - width + 2.);
    let x = if rtl && before >= left + EDGE || after + width > right - EDGE { before } else { after };
    x.max(left + EDGE)
}

/// Where a submenu `width` wide starts, for a parent menu that starts at `parent`: beside it in the reading direction (`rtl`: at its
/// left), or on the other side when it would pass the edge of the area from `left` to `right`. Pure.
#[cfg(test)]
fn submenu_x(parent: f32, width: f32, left: f32, right: f32, rtl: bool) -> f32 {
    submenu_x_for(parent, width, width, left, right, rtl)
}

/// Whether a level `full` high has to scroll inside an area `cap` high (none: the level is laid out at its own height). Pure.
///
/// `fitted`: what the layout found when it gave the level its place: `Some(true)` when the level's whole height fitted the screen's
/// room. Such a level never scrolls, however much shorter its window came out (issue 3535, 1.3.0: at 175% scaling with a larger
/// text size some menus still lost more than the one pixel of [`FIT_SLACK`] and showed a bar over nothing). The comparison with the
/// area is left for a level the layout has not seen and for one the screen really cut short.
fn level_scrolls(full: f32, cap: Option<f32>, fitted: Option<bool>) -> bool {
    fitted != Some(true) && cap.is_some_and(|area| full > area + FIT_SLACK)
}

fn keep_open_before_inlined(open: &[usize], inlined_at: Option<usize>) -> bool {
    match (open.first(), inlined_at) {
        (Some(&open_ix), Some(at)) => open_ix < at,
        _ => false,
    }
}

impl MenuView {
    /// Replaces the top-level items (a drop-down whose content arrives late).
    pub fn set_root(&mut self, items: Vec<Item>, cx: &mut Context<Self>) {
        self.root = Rc::new(without_stray_separators(items));
        self.root_gen += 1;
        self.open.clear();
        self.hl = None;
        self.glides.borrow_mut().clear();
        cx.notify();
    }

    /// Replaces the lazy submenu `key` in the top level by its (loaded) items.
    pub fn inline_pending(&mut self, key: &'static str, cx: &mut Context<Self>) {
        let Some(Pending::Ready(items)) = self.pending.get(key) else { return };
        let items = items.clone();
        let mut at = None;
        let mut root: Vec<Item> = Vec::with_capacity(self.root.len() + items.len());
        for (i, it) in self.root.iter().enumerate() {
            match it {
                Item::Sub { items: Sub::Pending { key: k, .. }, .. } if *k == key => {
                    at.get_or_insert(i);
                    root.extend(items.iter().cloned());
                }
                other => root.push(other.clone()),
            }
        }
        // no separator at an end or two in a row: Windows' own rows came in with separators of their own (issue 4351)
        self.root = Rc::new(without_stray_separators(root));
        self.root_gen += 1;
        self.remember_room();
        // keep an open submenu above the inlined placeholder (e.g. Sort or Group on a slow phone background while "more" arrives at
        // the end, issue 1084), as `set_pending` does when a held-back row joins at the end
        if !keep_open_before_inlined(&self.open, at) {
            self.open.clear();
        }
        if let Some((0, hl)) = self.hl
            && hl >= self.root.len()
        {
            self.hl = None;
        }
        self.glides.borrow_mut().clear();
        cx.notify();
    }

    /// Names the kind of menu Windows' rows were asked for. Menus of one kind get about as many rows each time, so the next one that
    /// opens before its rows are there knows how much room they take. Called before the menu is on the screen.
    /// `file_type`: the extension of the files it is for, empty where there is none.
    pub fn expect_rows(&mut self, kind: &'static str, file_type: String) {
        let kind = (kind, file_type);
        self.more_was_empty = ROOM.lock().stayed_empty(&kind);
        self.kind = Some(kind);
    }

    fn rows_height(&self) -> f32 {
        let m = liquid::metrics(self.surface.glass());
        self.root.iter().map(|i| i.height(&m)).sum()
    }

    fn remember_room(&self) {
        if let Some(kind) = &self.kind {
            ROOM.lock().remember(kind, (self.rows_height() - self.own_h).max(0.));
        }
    }

    /// Takes the lazy submenu `key` out of the menu for now: it is added at the end (after a line) when its items arrive and are not
    /// empty, and never shown when they are (issue 368: "Show more options" showed for a moment and then went).
    pub fn hold_back(&mut self, key: &'static str) {
        let pos = self.root.iter().position(|it| matches!(it, Item::Sub { items: Sub::Pending { key: k, .. }, .. } if *k == key));
        if let Some(ix) = pos {
            let mut root: Vec<Item> = self.root.iter().cloned().collect();
            let item = root.remove(ix);
            self.root = Rc::new(without_stray_separators(root));
            self.held.insert(key, item);
        }
    }

    pub fn set_pending(&mut self, key: &'static str, p: Pending, cx: &mut Context<Self>) {
        if key == "more" {
            self.own_h = self.rows_height();
            // Windows has answered: from here on the menu is as high as its rows
            if let Some(pp) = &mut self.popup {
                pp.room = 0.;
            }
        }
        if self.pending_since.remove(key).is_some()
            && let Some(&ix) = self.open.first()
            && matches!(self.root.get(ix), Some(Item::Sub { items: Sub::Pending { key: k, .. }, .. }) if *k == key)
        {
            self.filled = Some((ix, Instant::now()));
        }
        let empty = matches!(&p, Pending::Ready(v) if v.is_empty());
        if key == "more" && matches!(p, Pending::Ready(_)) && let Some(kind) = &self.kind {
            ROOM.lock().empty.insert(kind.clone(), empty);
        }
        // a held-back row whose items came: it joins the menu at the end
        if !empty && matches!(p, Pending::Ready(_)) && let Some(item) = self.held.remove(key) {
            let mut root: Vec<Item> = self.root.iter().cloned().collect();
            root.push(Item::Separator);
            root.push(item);
            self.root = Rc::new(without_stray_separators(root));
            self.root_gen += 1;
            self.glides.borrow_mut().clear();
        }
        self.pending.insert(key, p);
        // (opened with the keyboard while it was loading: the highlight goes to its first row now, as it does in a full one)
        if self.hl.is_some_and(|(lv, ix)| lv > 0 && ix == usize::MAX) {
            self.skip_to_selectable(1, cx);
        }
        // The task runs after this update, so inline_pending and the other rows in the same batch are included.
        if key == "more" && let Some(ready) = self.first_shell.take() {
            let _ = ready.send(());
        }
        // Nothing came for a submenu that has nothing else to show: its row goes, rather than opening on "No other options"
        // (issue 368: "Show more options" with nothing under it)
        if empty {
            let pos = self.root.iter().position(|it| matches!(it, Item::Sub { items: Sub::Pending { key: k, fallback: None }, click: None, .. } if *k == key));
            if let (Some(ix), Some(run)) = (pos, self.classic.clone().filter(|_| key == "more")) {
                // This menu is on the screen already: a row taken out now would move the ones under it below the pointer.
                let mut root: Vec<Item> = self.root.iter().cloned().collect();
                root[ix] = opens_classic(&root[ix], run);
                self.root = Rc::new(root);
                if self.open.first() == Some(&ix) {
                    self.open.clear();
                    self.hl = Some((0, ix));
                }
            } else if let Some(ix) = pos {
                let mut root: Vec<Item> = self.root.iter().cloned().collect();
                root.remove(ix);
                self.root = Rc::new(without_stray_separators(root));
                self.root_gen += 1;
                self.open.clear();
                self.hl = None;
                self.glides.borrow_mut().clear();
            }
        }
        if key == "more" {
            self.remember_room();
        }
        cx.notify();
    }

    fn sub_items(&self, item: &Item) -> Option<Rc<Vec<Item>>> {
        match item {
            Item::Sub { items: Sub::Items(v), .. } => Some(v.clone()),
            Item::Sub { items: Sub::Pending { key, fallback }, .. } => Some(match (self.pending.get(key), fallback) {
                (Some(Pending::Ready(v)), _) if !v.is_empty() => v.clone(),
                (Some(Pending::Ready(_) | Pending::Failed), Some(f)) | (None, Some(f)) => f.clone(),
                (Some(Pending::Ready(_)), None) => Rc::new(vec![placeholder(crate::t!("Başka seçenek yok"))]),
                (None, None) => {
                    // A submenu opened while still loading gets a deadline (issues 2115, 2756):
                    // past it, the row degrades to the failure text instead of spinning for good.
                    if pending_expired(self.pending_since.get(key).copied(), Instant::now()) {
                        Rc::new(vec![placeholder(crate::t!("Seçenekler yüklenemedi"))])
                    } else {
                        Rc::new(vec![placeholder(crate::t!("Yükleniyor…"))])
                    }
                }
                (Some(Pending::Failed), None) => Rc::new(vec![placeholder(crate::t!("Seçenekler yüklenemedi"))]),
            }),
            _ => None,
        }
    }

    /// Marks a pending submenu `key` as opened at `now` (its loading deadline starts), unless
    /// it already has a mark or has arrived.
    fn note_pending_opened(&mut self, key: &'static str) {
        if !self.pending.contains_key(key) {
            self.pending_since.entry(key).or_insert_with(Instant::now);
        }
    }

    /// Schedules a repaint at the earliest pending deadline (issues 2115, 2756), so a submenu
    /// that never arrives degrades to the failure row on time instead of only when something
    /// else repaints.
    fn wake_at_deadlines(&self, cx: &mut Context<Self>) {
        let Some(next) = self.pending_since.values().min().copied() else { return };
        let wait = (PENDING_WAIT.saturating_sub(next.elapsed())).max(Duration::from_millis(50));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    fn note_open_levels(&mut self) {
        let levels = self.levels();
        let mut lvl = 0usize;
        let mut items = self.root.clone();
        while let Some(&ix) = self.open.get(lvl) {
            let Some(item) = items.get(ix).cloned() else { break };
            if let Item::Sub { items: Sub::Pending { key, .. }, .. } = &item {
                self.note_pending_opened(key);
            }
            let Some(next) = levels.get(lvl + 1).cloned() else { break };
            items = next;
            lvl += 1;
        }
    }

    /// Items of every visible level: root, then each open submenu.
    fn levels(&self) -> Vec<Rc<Vec<Item>>> {
        let mut out = vec![self.root.clone()];
        for &ix in &self.open {
            let Some(item) = out.last().and_then(|l| l.get(ix)).cloned() else { break };
            match self.sub_items(&item) {
                Some(v) => out.push(v),
                None => break,
            }
        }
        out
    }

    fn activate(&mut self, level: usize, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_as(level, ix, false, window, cx)
    }

    /// `open_sub`: a submenu row opens its submenu even when a click on it does something (the right arrow).
    fn activate_as(&mut self, level: usize, ix: usize, open_sub: bool, window: &mut Window, cx: &mut Context<Self>) {
        let levels = self.levels();
        let Some(item) = levels.get(level).and_then(|l| l.get(ix)).cloned() else { return };
        match item {
            Item::Action { enabled: true, run, .. } => run_in_main(run, window, cx),
            Item::Pair { right, .. } => run_in_main(right.run, window, cx),
            Item::Sub { click: Some(run), .. } if !open_sub => run_in_main(run, window, cx),
            Item::Sub { .. } => {
                self.open.truncate(level);
                self.open.push(ix);
                self.note_open_levels();
                self.wake_at_deadlines(cx);
                self.hl = Some((level + 1, usize::MAX));
                self.skip_to_selectable(1, cx);
                cx.notify();
            }
            _ => {}
        }
    }

    fn level_hover(&mut self, lv: usize, on: bool, cx: &mut Context<Self>) {
        if on {
            self.hover_levels.borrow_mut().insert(lv);
            self.leave_gen += 1;
            return;
        }
        self.hover_levels.borrow_mut().remove(&lv);
        if !should_close_submenu_on_leave(rf_settings::menu_close_submenu_on_leave(), !self.hover_levels.borrow().is_empty(), !self.open.is_empty()) {
            return;
        }
        self.leave_gen += 1;
        let gen_ = self.leave_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LEAVE_DELAY).await;
            let _ = this.update(cx, |m, cx| {
                if m.leave_gen != gen_ || !should_close_submenu_on_leave(rf_settings::menu_close_submenu_on_leave(), !m.hover_levels.borrow().is_empty(), !m.open.is_empty()) {
                    return;
                }
                m.open.clear();
                m.hl = None;
                m.note_open_levels();
                cx.notify();
            });
        })
        .detach();
    }

    fn hover_row(&mut self, level: usize, ix: usize, is_sub: bool, cx: &mut Context<Self>) {
        self.hl = Some((level, ix));
        self.hover_gen += 1;
        let gen_ = self.hover_gen;
        // already showing exactly this: nothing to schedule
        if is_sub && self.open.len() == level + 1 && self.open[level] == ix {
            cx.notify();
            return;
        }
        if !is_sub && self.open.len() <= level {
            cx.notify();
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HOVER_DELAY).await;
            let _ = this.update(cx, |m, cx| {
                if m.hover_gen != gen_ {
                    return;
                }
                m.open.truncate(level);
                if is_sub {
                    m.open.push(ix);
                }
                m.note_open_levels();
                m.wake_at_deadlines(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Moves the keyboard highlight within its level by `dir`, skipping separators.
    fn skip_to_selectable(&mut self, dir: isize, _cx: &mut Context<Self>) {
        let levels = self.levels();
        let (lv, start) = self.hl.unwrap_or((0, usize::MAX));
        let Some(items) = levels.get(lv) else { return };
        let n = items.len() as isize;
        if n == 0 {
            return;
        }
        // usize::MAX = "before the first / after the last"
        let mut i = if start == usize::MAX { if dir > 0 { -1 } else { n } } else { start as isize };
        for _ in 0..n {
            i = (i + dir).rem_euclid(n);
            if items[i as usize].selectable() {
                self.hl = Some((lv, i as usize));
                return;
            }
        }
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Right goes into a submenu and Left out of it; the other way round where submenus open to the left. (The quick search's menu
        // has none: there Right opens the menu and Left closes it.)
        let key = match ev.keystroke.key.as_str() {
            "left" if gpui::layout_rtl() && !self.back_on_left => "right",
            "right" if gpui::layout_rtl() && !self.back_on_left => "left",
            key => key,
        };
        match key {
            "escape" => close(window, cx),
            "down" | "up" => {
                if self.hl.is_none() {
                    self.hl = Some((self.open.len(), usize::MAX));
                }
                self.skip_to_selectable(if key == "down" { 1 } else { -1 }, cx);
                // a list taller than the screen scrolls with the highlight (discussion 1868: only the mouse moved it). In the liquid
                // look the highlight's capsule is the list's first child, so the rows come one later.
                if let Some((lv, ix)) = self.hl {
                    self.scroll_of(lv).scroll_to_item(ix + usize::from(self.surface.glass()));
                }
                cx.notify();
            }
            "right" => {
                if let Some((lv, ix)) = self.hl {
                    let is_sub = self.levels().get(lv).and_then(|l| l.get(ix)).is_some_and(|i| matches!(i, Item::Sub { .. }));
                    if is_sub {
                        self.activate_as(lv, ix, true, window, cx);
                    }
                }
            }
            "left" => {
                if let Some((lv, _)) = self.hl.filter(|(lv, _)| *lv > 0) {
                    let parent = self.open[lv - 1];
                    self.open.truncate(lv - 1);
                    self.hl = Some((lv - 1, parent));
                    cx.notify();
                } else if self.back_on_left {
                    close(window, cx);
                }
            }
            // Shift+Enter: the row's side button, or a pair row's left half (the keyboard's way to them: a mouse clicks them)
            "enter" | "space" if ev.keystroke.modifiers.shift => {
                if let Some((lv, ix)) = self.hl {
                    let second = self.levels().get(lv).and_then(|l| l.get(ix)).and_then(|i| match i {
                        Item::Action { enabled: true, side: Some(s), .. } => Some(s.run.clone()),
                        Item::Pair { left, .. } => Some(left.run.clone()),
                        _ => None,
                    });
                    match second {
                        Some(run) => run_in_main(run, window, cx),
                        None => self.activate(lv, ix, window, cx),
                    }
                }
            }
            "enter" | "space" => {
                if let Some((lv, ix)) = self.hl {
                    self.activate(lv, ix, window, cx);
                }
            }
            _ => {
                let m = ev.keystroke.modifiers;
                let candidates = mnemonic_candidates(key, ev.keystroke.key_char.as_deref(), m.control, m.platform);
                let levels = self.levels();
                let lv = levels.len().saturating_sub(1);
                let Some(items) = levels.get(lv) else { return };
                let cur = self.hl.filter(|&(l, _)| l == lv).map(|(_, ix)| ix);
                let hit = candidates
                    .into_iter()
                    .flatten()
                    .map(|ch| mnemonic_match(items, cur, ch))
                    .find(|r| *r != MnemonicMatch::None)
                    .unwrap_or(MnemonicMatch::None);
                // nothing in the list has that letter: the row of buttons at the top (Cut, Copy, Delete…) may (Discussion 721)
                if hit == MnemonicMatch::None && lv == 0 {
                    let quick = candidates.into_iter().flatten().find_map(|ch| self.quick.iter().find(|q| q.enabled && q.key == Some(ch)).map(|q| q.run.clone()));
                    if let Some(run) = quick {
                        run_in_main(run, window, cx);
                        cx.stop_propagation();
                        return;
                    }
                }
                // nor has a button: the first letter of a name marks its row, and Enter runs it (issue 6470)
                let hit = match hit {
                    MnemonicMatch::None => {
                        candidates.into_iter().flatten().find_map(|ch| first_letter_match(items, cur, ch)).map_or(MnemonicMatch::None, MnemonicMatch::Highlight)
                    }
                    hit => hit,
                };
                match hit {
                    MnemonicMatch::None => return,
                    MnemonicMatch::Activate(ix) => self.activate_as(lv, ix, true, window, cx),
                    MnemonicMatch::Highlight(ix) => {
                        self.hl = Some((lv, ix));
                        self.scroll_of(lv).scroll_to_item(ix + usize::from(self.surface.glass()));
                        cx.notify();
                    }
                }
            }
        }
        cx.stop_propagation();
    }

    fn show_quick_labels(&self) -> bool {
        self.quick_labels && !self.quick.is_empty()
    }

    fn explorer_toolbar(&self) -> bool {
        self.explorer_context && self.quick.len() >= 4
    }

    fn render_quick(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let m = liquid::metrics(self.surface.glass());
        let labels = self.show_quick_labels();
        let explorer_toolbar = self.explorer_toolbar();
        let mut row = h_flex().h(px(quick_row_h(labels))).px_1().items_center();
        if explorer_toolbar {
            row = row.w_full();
        } else {
            row = row.gap_1();
        }
        let btn_widths = labels.then(|| self.quick_layout.borrow().0.clone());
        let btn_h = sized(if crate::settings::compact_menus() { 28. } else { 32. } + if labels { QUICK_LABEL_EXTRA_H } else { 0. });
        for (i, q) in self.quick.iter().enumerate() {
            let run = q.run.clone();
            let tip = q.tip.clone();
            let icon = q.icon;
            let name = split_tip(&q.tip).0;
            let tint = (!self.original_icons && self.windows_icons).then(|| explorer_icon_color(icon, p.dark)).flatten();
            let icon_el = if self.original_icons {
                Icon::new(q.icon).size(icon_size()).into_any_element()
            } else if self.windows_icons {
                lucide_menu_icon(icon, true, false, tint)
            } else {
                Icon::new(q.icon).size(icon_size()).into_any_element()
            };
            let btn_w = btn_widths.as_ref().and_then(|v| v.get(i).copied());
            let btn = rf_ui::a11y::menu_button(div().id(("mq", i)), name.clone(), q.enabled)
                .when(explorer_toolbar, |d| match btn_w {
                    Some(w) => d.min_w(px(w)).flex_1(),
                    None => d.flex_1(),
                })
                .when(!explorer_toolbar, |d| match btn_w {
                    Some(w) => d.w(px(w)).flex_shrink_0(),
                    None => d.w(px(sized(36.))),
                })
                .h(px(btn_h))
                .flex()
                .when(labels, |d| d.flex_col().gap(px(sized(2.))).px(px(sized(2.))))
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .tooltip(move |_, cx| menu_tooltip(tip.clone(), cx))
                .text_color(if q.enabled { p.text } else { p.text_tertiary })
                .when(q.enabled, |d| {
                    d.hover(|s| s.bg(p.menu_hover_fill()).text_color(p.menu_hover_ink()))
                        .active(|s| s.bg(p.pressed))
                        .on_click(cx.listener(move |_, _, window, cx| run_in_main(run.clone(), window, cx)))
                });
            let btn = if labels {
                btn.child(icon_el).child(
                    div()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_center()
                        .text_size(quick_label_text())
                        .line_height(px(sized(12.)))
                        .child(name),
                )
            } else {
                btn.child(icon_el)
            };
            row = row.child(btn);
            if explorer_toolbar && i + 1 < self.quick.len() {
                row = row.child(div().w(px(1.)).h(px(sized(if labels { 44. } else { 30. }))).bg(p.divider));
            }
        }
        v_flex()
            .child(row)
            .child(div().h(px(1.)).mx(px(-m.pad_x)).bg(p.divider))
            .child(div().h(px(quick_sep_bottom(&m))))
            .into_any_element()
    }

    fn capsule_row(&self, lv: usize, items: &[Item]) -> Capsule {
        capsule_target(self.hl, &self.open, lv, items)
    }

    /// Where the capsule of level `lv` is drawn now (top, in the list's own coordinates), or `None` when no row has it. The capsule
    /// glides: a new row aims it there and it moves over about 120 ms.
    fn capsule_top(&self, lv: usize, items: &[Item], m: &Metrics) -> Option<f32> {
        let key = self.open.get(..lv).unwrap_or(&self.open).to_vec();
        let ix = match self.capsule_row(lv, items) {
            Capsule::Row(ix) => ix,
            // over a row that cannot be chosen: not drawn, but it keeps its place, so the next row it goes to is a glide from there
            Capsule::Hidden => return None,
            Capsule::Gone => {
                self.glides.borrow_mut().remove(&key);
                return None;
            }
        };
        let row_top: f32 = items[..ix].iter().map(|i| i.height(m)).sum();
        let to = liquid::highlight_top(row_top, m);
        let mut all = self.glides.borrow_mut();
        let g = all.entry(key).or_insert_with(|| Glide::at(to));
        Some(g.aim(to, Instant::now(), crate::settings::animations()))
    }

    /// Whether the capsule of level `lv` is still on its way.
    fn glide_busy(&self, lv: usize) -> bool {
        if !self.surface.glass() {
            return false;
        }
        let key = self.open.get(..lv).unwrap_or(&self.open).to_vec();
        self.glides.borrow().get(&key).is_some_and(|g| g.running(Instant::now(), crate::settings::animations()))
    }

    /// Whether any level has a capsule on its way (the in-window menu draws all its levels in one view).
    fn any_glide_busy(&self) -> bool {
        (0..=self.open.len()).any(|lv| self.glide_busy(lv))
    }

    /// `column`: the level reserves the leading tick column (liquid look, some row ticked).
    fn render_row(&self, level: usize, ix: usize, item: &Item, column: bool, side_col: bool, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let highlighted = self.hl == Some((level, ix)) || self.open.get(level) == Some(&ix);
        let m = liquid::metrics(self.surface.glass());
        // (a row that cannot be chosen is drawn with the dimmed colour, highlighted or not)
        let mut lit = *p;
        lit.text = p.menu_hover_ink();
        let ink = if highlighted { &lit } else { p };
        match item {
            // (no row shrinks: in a level that scrolls, the list squeezed its rows to fit instead, and a submenu then opened beside
            // where its row would have been; issue 175)
            Item::Separator => div()
                .h(px(m.sep_h))
                .flex_shrink_0()
                .flex()
                .items_center()
                .child(div().h(px(1.)).flex_1().mx(px(m.sep_inset)).bg(p.divider))
                .into_any_element(),
            Item::Action { label, icon, hint, enabled, checked, side, was_sub, .. } => {
                let enabled = *enabled;
                let end = if *was_sub { RowEnd::Room } else { RowEnd::Plain };
                let side = side_col.then(|| side.as_ref().filter(|_| enabled).map(|s| side_button(level, ix, s, p, cx)));
                let content = if self.surface.glass() {
                    // the tick is in the leading column and the icon keeps its place after it
                    row_content(
                        label.clone(),
                        icon.clone(),
                        hint.clone(),
                        end,
                        enabled,
                        liquid::tick_slot(column, *checked),
                        side,
                        ink,
                        self.windows_icons,
                        self.original_icons,
                        cx,
                    )
                } else {
                    row_content(
                        label.clone(),
                        if *checked { MenuIcon::Lucide(L::Check) } else { icon.clone() },
                        hint.clone(),
                        end,
                        enabled,
                        liquid::TickSlot::None,
                        side,
                        ink,
                        self.windows_icons,
                        self.original_icons,
                        cx,
                    )
                };
                rf_ui::a11y::menu_item(div().id(("mr", level * 1000 + ix)), label.clone(), enabled, (*checked).then_some(true), None, highlighted)
                    .h(px(m.row_h))
                    .flex_shrink_0()
                    // (the liquid highlight is the capsule behind the rows, not a fill of the row)
                    .when(!self.surface.glass(), |d| d.rounded(px(4.)).when(highlighted && enabled, |d| d.bg(p.menu_hover_fill())).when(enabled, |d| d.active(|s| s.bg(p.pressed))))
                    .on_hover(cx.listener(move |m, on: &bool, _, cx| {
                        if *on {
                            m.hover_row(level, ix, false, cx)
                        }
                    }))
                    .when(enabled, |d| d.on_click(cx.listener(move |m, _, window, cx| m.activate(level, ix, window, cx))).on_a11y_action(accesskit::Action::Click, { let e = cx.entity(); move |_, window, cx| e.update(cx, |m, cx| m.activate(level, ix, window, cx)) }))
                    .child(content)
                    .into_any_element()
            }
            Item::Pair { left, right } => {
                let half = |k: usize, h: &Half, cx: &mut Context<Self>| {
                    let run = h.run.clone();
                    rf_ui::a11y::menu_item(h_flex().id(("mr-half", (level * 1000 + ix) * 2 + k)), h.label.clone(), true, None, None, false)
                        .flex_1()
                        .min_w_0()
                        .h(px(if m.hl_h > 0.0 { m.hl_h } else { m.row_h - 4.0 }))
                        .px_2()
                        .map(|d| if crate::settings::compact_menus() { d.gap_2() } else { d.gap_3() })
                        .items_center()
                        .rounded(px(if self.surface.glass() { m.hl_h / 2.0 } else { 4.0 }))
                        .hover(|d| d.bg(p.menu_hover_fill()).text_color(p.menu_hover_ink()))
                        .active(|d| d.bg(p.pressed))
                        .map(|d| if crate::settings::compact_menus() { d.text_size(compact_text()) } else { d.text_sm() })
                        .text_color(p.text)
                        .child(div().w(icon_size()).flex_shrink_0().flex().items_center().justify_center().child(lucide_menu_icon(h.icon, self.windows_icons, self.original_icons, None)))
                        .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(h.label.clone()))
                        .on_click(cx.listener(move |_, _, window, cx| run_in_main(run.clone(), window, cx)))
                };
                let (l, r) = (half(0, left, cx), half(1, right, cx));
                h_flex()
                    .id(("mr", level * 1000 + ix))
                    .h(px(m.row_h))
                    .flex_shrink_0()
                    .px_1()
                    .gap_1()
                    .items_center()
                    .on_hover(cx.listener(move |m, on: &bool, _, cx| {
                        if *on {
                            m.hover_row(level, ix, false, cx)
                        }
                    }))
                    // (lined up with the other rows: their leading columns, empty here. A row's icon stands at its padding, the leading
                    // column less 6 px and the gap after it: 12 - 6 + 22 + 12 = 40 px in, compact 8 - 6 + 22 + 8 = 32. Here the row's 4 px,
                    // this spacer, the 4 px gap and the half's 8 px come before it. The spacer was 16 px also for the ordinary menus, so
                    // both halves of "Rotate left / right" stood 8 px left of the other icons: issue 1161, after #796.)
                    // (compact menus keep no side column: their side buttons stand at the row's end)
                    // (the paddings and gaps are given in rem, which follows Settings › Appearance › "Text size": the ordinary rows' come
                    // to half a rem more than these, 8 px at the usual 16)
                    .when((side_col && !crate::settings::compact_menus()) || column, |d| {
                        d.child(div().w(px(if crate::settings::compact_menus() { liquid::TICK_COL - 6. } else { liquid::TICK_COL - 6. + crate::settings::text_rem() / 2. })).flex_shrink_0())
                    })
                    .child(l)
                    .child(div().w(px(1.)).h(px(16.)).flex_shrink_0().bg(p.divider))
                    .child(r)
                    .into_any_element()
            }
            Item::Sub { label, icon, hint, items, .. } => rf_ui::a11y::menu_item(div().id(("mr", level * 1000 + ix)), label.clone(), true, None, Some(self.open.get(level) == Some(&ix)), highlighted)
                .h(px(m.row_h))
                .flex_shrink_0()
                .when(!self.surface.glass(), |d| d.rounded(px(4.)).when(highlighted, |d| d.bg(p.menu_hover_fill())))
                .on_hover(cx.listener(move |m, on: &bool, _, cx| {
                    if *on {
                        m.hover_row(level, ix, true, cx)
                    }
                }))
                .on_click(cx.listener(move |m, _, window, cx| m.activate(level, ix, window, cx)))
                .on_a11y_action(accesskit::Action::Click, { let e = cx.entity(); move |_, window, cx| e.update(cx, |m, cx| m.activate(level, ix, window, cx)) })
                // (Expand only opens the submenu: a click on "Compress" or "Extract" runs the command)
                .on_a11y_action(accesskit::Action::Expand, { let e = cx.entity(); move |_, window, cx| e.update(cx, |m, cx| m.activate_as(level, ix, true, window, cx)) })
                .child(row_content(
                    label.clone(),
                    icon.clone(),
                    hint.clone(),
                    match items {
                        Sub::Pending { key: "more", .. } if self.more_was_empty && !self.pending.contains_key("more") => RowEnd::Room,
                        _ => RowEnd::Arrow,
                    },
                    true,
                    liquid::tick_slot(column, false),
                    side_col.then_some(None),
                    ink,
                    self.windows_icons,
                    self.original_icons,
                    cx,
                ))
                .into_any_element(),
        }
    }
}

fn explorer_icon_color(icon: L, dark: bool) -> Option<Hsla> {
    let color = match icon {
        L::Scissors | L::Copy | L::ClipboardCopy | L::ClipboardPaste | L::Share2 | L::Link | L::CirclePlus | L::SquareArrowOutUpRight
        | L::TextCursorInput | L::PencilLine => {
            if dark { 0x60CDFF } else { 0x0067C0 }
        }
        L::Folder | L::FolderOpen | L::FolderDown | L::FolderInput | L::FolderOutput | L::FolderTree => {
            if dark { 0xF0C75E } else { 0xE2B53A }
        }
        L::Trash | L::Wrench | L::Info | L::FileText => {
            if dark { 0xC5C6C8 } else { 0x626262 }
        }
        _ => return None,
    };
    Some(rgb(color).into())
}

fn placeholder(text: &str) -> Item {
    Item::Action { label: text.to_string().into(), icon: MenuIcon::None, hint: None, mnemonic: None, enabled: false, checked: false, run: Rc::new(|_, _| {}), side: None, was_sub: false }
}

/// Every side button as a row of its own, right under its row (Settings › General › "Variants as buttons beside their command" off), in
/// submenus too.
fn expand_sides(items: Vec<Item>) -> Vec<Item> {
    let mut out = Vec::with_capacity(items.len() + 2);
    for item in items {
        match item {
            Item::Action { label, icon, hint, mnemonic, enabled, checked, run, side: Some(s), was_sub } => {
                out.push(Item::Action { label, icon, hint, mnemonic, enabled, checked, run, side: None, was_sub });
                out.push(Item::Action { label: s.tip, icon: MenuIcon::Lucide(s.icon), hint: s.keys, mnemonic: None, enabled, checked: false, run: s.run, side: None, was_sub: false });
            }
            // (a pair row's halves are rows of their own too: the right one first, as they stood before)
            Item::Pair { left, right } => {
                out.push(Item::Action { label: right.label, icon: MenuIcon::Lucide(right.icon), hint: None, mnemonic: None, enabled: true, checked: false, run: right.run, side: None, was_sub: false });
                out.push(Item::Action { label: left.label, icon: MenuIcon::Lucide(left.icon), hint: None, mnemonic: None, enabled: true, checked: false, run: left.run, side: None, was_sub: false });
            }
            Item::Sub { hint, mnemonic, label, icon, items: Sub::Items(inner), click } => {
                out.push(Item::Sub { hint, mnemonic, label, icon, items: Sub::Items(Rc::new(expand_sides((*inner).clone()))), click })
            }
            other => out.push(other),
        }
    }
    out
}

/// A row's [`Side`] button: run on its own click (the row's click is not), and the menu closes as after any choice.
fn side_button(level: usize, ix: usize, s: &Side, p: &Palette, cx: &mut Context<MenuView>) -> AnyElement {
    let run = s.run.clone();
    let tip: SharedString = match &s.keys {
        Some(k) => format!("{} ({k})  (Shift+Enter)", s.tip),
        None => format!("{}  (Shift+Enter)", s.tip),
    }
    .into();
    let accent = p.accent;
    let moving = s.magic && crate::settings::animations();
    let id = level * 1000 + ix;
    // the shimmer (the gradient moves inside the icon): a light copy of the icon seen through narrow windows that
    // slide across it, so the light runs inside the icon's own lines; three windows of falling strength make the band a gradient
    let light = gpui::Hsla { l: (accent.l + 0.28).min(0.95), s: (accent.s * 0.7).min(1.0), ..accent };
    let cycle = Duration::from_millis(2400);
    let shimmer: Option<AnyElement> = moving.then(|| {
        let mut layer = div().absolute().top_0().left_0().size(px(16.)).overflow_hidden();
        for (k, (offset, width, strength)) in [(0.0f32, 4.0f32, 1.0f32), (-4.0, 4.0, 0.55), (4.0, 4.0, 0.55), (-8.0, 4.0, 0.25), (8.0, 4.0, 0.25)].into_iter().enumerate() {
            // the window's place along its sweep, from just left of the icon to just right of it, then a rest
            let at = move |t: f32| -> f32 {
                let run = (t / 0.6).min(1.0);
                -14.0 + run * 32.0 + offset
            };
            let window = div()
                .absolute()
                .top_0()
                .h(px(16.))
                .w(px(width))
                .overflow_hidden()
                .opacity(strength)
                .with_animation(("side-shine", id * 10 + k), Animation::new(cycle).repeat(), move |d, t| d.left(px(at(t))));
            // the light icon, held still under the moving window
            let icon = div()
                .absolute()
                .top_0()
                .size(px(16.))
                .child(Icon::new(s.icon).size(icon::MD).text_color(light))
                .with_animation(("side-shine-icon", id * 10 + k), Animation::new(cycle).repeat(), move |d, t| d.left(px(-at(t))));
            layer = layer.child(window.child(icon));
        }
        layer.into_any_element()
    });
    rf_ui::a11y::menu_button(div().id(("menu-side", id)), s.tip.clone(), true)
        .relative()
        .size(px(SIDE_BUTTON))
        .rounded(px(6.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|d| d.bg(p.pressed))
        .child(div().relative().size(px(16.)).child(Icon::new(s.icon).size(icon::MD).text_color(accent)).children(shimmer))
        .tooltip(move |_, cx| menu_tooltip(tip.clone(), cx))
        // (the row under it must not take the press as its own)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |_, _, window, cx| {
            cx.stop_propagation();
            run_in_main(run.clone(), window, cx);
        }))
        .into_any_element()
}

/// What stands at a row's end, after its hint.
#[derive(Clone, Copy, PartialEq)]
enum RowEnd {
    Plain,
    /// The arrow of a submenu.
    Arrow,
    /// The arrow's room, empty.
    Room,
}

/// `side`: `None` when the level has no side column, `Some(None)` for a row of such a level without a button of its own.
#[allow(clippy::too_many_arguments)]
fn row_content(
    label: SharedString,
    icon: MenuIcon,
    hint: Option<SharedString>,
    end: RowEnd,
    enabled: bool,
    tick: liquid::TickSlot,
    side: Option<Option<AnyElement>>,
    p: &Palette,
    explorer_context: bool,
    original_icons: bool,
    cx: &mut App,
) -> AnyElement {
    let icon_el: AnyElement = match icon {
        MenuIcon::None => div().into_any_element(),
        MenuIcon::Lucide(l) => {
            let tint = (!original_icons && explorer_context).then(|| explorer_icon_color(l, p.dark)).flatten();
            lucide_menu_icon(l, explorer_context, original_icons, tint)
        }
        MenuIcon::Tinted(l, c) => lucide_menu_icon(l, explorer_context, original_icons, Some(c)),
        MenuIcon::Image(img) => div()
            .when(!enabled, |d| d.opacity(0.45))
            .child(gpui::img(img).size(icon_size()))
            .into_any_element(),
        MenuIcon::Mask(mask) => {
            let color = if enabled { p.text } else { p.text_tertiary };
            match shell_mask_image(&mask, color, cx) {
                Some(img) => div().child(gpui::img(img).size(icon_size())).into_any_element(),
                None => div().into_any_element(),
            }
        }
        MenuIcon::Dot(c) => div().size(px(sized(10.))).rounded_full().bg(c).into_any_element(),
    };
    // Compact menus: Windows' 12 px text, the label 36 px from the edge. A row's side button stands at its end, before the shortcut,
    // instead of in the leading column, which is then there only for the ticks of a level that has them.
    let compact = crate::settings::compact_menus();
    let (lead_side, end_side) = if compact { (None, side.flatten()) } else { (side, None) };
    let lead = lead_side.is_some() || tick != liquid::TickSlot::None;
    h_flex()
        .h_full()
        .map(|d| if compact { d.px_2().gap_2().text_size(compact_text()) } else { d.px_3().gap_3().text_sm() })
        .items_center()
        .text_color(if enabled { p.text } else { p.text_tertiary })
        // one leading column for both the side buttons and the ticks, at the leading edge (a column for each took
        // the room the side buttons were there to save); no row has both
        .when(lead, |d| {
            let ticked = (tick == liquid::TickSlot::Tick)
                .then(|| Icon::new(L::Check).size(icon::SM).text_color(if enabled { p.text } else { p.text_tertiary }).into_any_element());
            d.child(div().w(px(liquid::TICK_COL)).ml(px(-6.)).flex_shrink_0().flex().items_center().justify_center().children(lead_side.flatten().or(ticked)))
        })
        .child(div().w(icon_size()).flex_shrink_0().flex().items_center().justify_center().child(icon_el))
        .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(label))
        .children(end_side.map(|b| div().flex_shrink_0().flex().items_center().justify_center().child(b)))
        .children(hint.map(|h| div().flex_shrink_0().text_xs().text_color(p.text_secondary).child(h)))
        .when(end == RowEnd::Arrow, |d| d.child(Icon::new(L::ChevronRight).size(px(sized(12.))).text_color(p.text_secondary)))
        .when(end == RowEnd::Room, |d| d.child(div().w(px(sized(12.))).flex_shrink_0()))
        .into_any_element()
}

/// A tooltip in a menu: with compact menus its text is the menu's 12 px, not the tooltips' usual 14. It folds inside the panel: a menu's
/// window is the menu and nothing more, so a tip wider than the menu was cut off at the window's edge (issue 1878).
fn menu_tooltip(tip: SharedString, cx: &mut App) -> AnyView {
    rf_ui::tooltip::menu(tip, px(menu_w()), crate::settings::compact_menus(), cx)
}

fn lucide_menu_icon(icon: L, explorer_context: bool, original_icons: bool, tint: Option<Hsla>) -> AnyElement {
    #[cfg(not(windows))]
    let _ = explorer_context;
    #[cfg(target_os = "windows")]
    if explorer_context && !original_icons {
        if let Some(glyph) = crate::icons::windows_theme_icon_glyph(icon) {
            return crate::icons::windows_theme_glyph(glyph, icon_size());
        }
    }

    if original_icons {
        return Icon::new(icon).size(icon_size()).into_any_element();
    }

    let icon = Icon::new(icon).size(icon_size());
    match tint {
        Some(color) => icon.text_color(color).into_any_element(),
        None => icon.into_any_element(),
    }
}

impl MenuView {
    /// Width of level `lv`: fixed `menu_w()` normally, or that level's own measured compact width (#6489),
    /// or at least `self.min_w` for menus opened with [`show_wide`].
    fn level_width(&self, lv: usize) -> f32 {
        let base = menu_w();
        let w = if crate::settings::compact_menus() {
            let path = self.open.get(..lv).unwrap_or(&self.open);
            let fitted = self.measured_widths.borrow().get(path).copied().unwrap_or(base);
            match self.popup.as_ref().filter(|_| lv == 0) {
                Some(pp) if pp.full_width => base,
                // (a row the late shell took away does not make the open menu narrower)
                Some(pp) if pp.late_shell => pp.wins.borrow().first().map_or(fitted, |(_, key)| fitted.max(f32::from(key.bounds.size.width))),
                _ => fitted,
            }
        } else {
            base
        };
        let quick_w = if lv == 0 && self.show_quick_labels() { self.quick_layout.borrow().1 } else { 0. };
        w.max(quick_w).max(self.min_w)
    }

    /// Measures the compact width of every open level (and the quick bar when labels are shown) with GPUI's text system using the
    /// menu's actual font and size (#6489, #8744). Needs no window, so that a level's window is made at its width.
    fn measure_levels(&self, cx: &App) {
        let compact = crate::settings::compact_menus();
        let labels = self.show_quick_labels();
        if !compact && !labels {
            return;
        }
        let run = TextStyle { font_family: cx.global::<rf_ui::Theme>().font_family.clone(), ..Default::default() };
        let (base, scale) = (menu_w(), crate::settings::text_scale());
        if labels && self.quick_layout.borrow().0.len() != self.quick.len() {
            let label_size = quick_label_text();
            let label_widths: Vec<f32> = self
                .quick
                .iter()
                .map(|q| {
                    let name = split_tip(&q.tip).0;
                    if name.is_empty() {
                        0.0
                    } else {
                        f32::from(self.measuring.layout_line(&name, label_size, &[run.to_run(name.len())], None).width)
                    }
                })
                .collect();
            let m = liquid::metrics(self.surface.glass());
            let bordered = self.bordered() && self.popup.is_some() && std::env::var_os("RF_INWINDOW_MENU").is_none();
            let pad_x = m.pad_x + if bordered { f32::from(rf_ui::tokens::BORDER) } else { 0. };
            let max_menu_w = (QUICK_LABELS_MAX_W * scale).round().max(self.min_w).max(base);
            *self.quick_layout.borrow_mut() = quick_button_widths(&label_widths, self.explorer_toolbar(), scale, pad_x, max_menu_w);
        }
        if !compact {
            return;
        }
        let size = compact_text();
        let stamp = (self.root_gen, scale.to_bits(), run.font_family.clone());
        let mut widths = self.measured_widths.borrow_mut();
        if self.measured_for.borrow().as_ref() != Some(&stamp) {
            widths.clear();
            *self.measured_for.borrow_mut() = Some(stamp);
        }
        for (lv, items) in self.levels().iter().enumerate() {
            if widths.contains_key(&self.open[..lv]) {
                continue;
            }
            let quick_count = if lv == 0 { self.quick.len() } else { 0 };
            let measured = compact_width_from_measure(items, quick_count, base, scale, |text| {
                if text.is_empty() {
                    return 0.0;
                }
                f32::from(self.measuring.layout_line(text, size, &[run.to_run(text.len())], None).width)
            });
            widths.insert(self.open[..lv].to_vec(), measured);
        }
    }

    /// Whether the panels are drawn with the opaque `border_1` panel (the in-window fallback and the Solid popups), as
    /// opposed to the borderless glass ones: their windows are `popup_height` tall, these are `level_height` tall.
    fn bordered(&self) -> bool {
        self.surface == Popup::Card
    }

    /// Rects of every visible level inside `area`, for a menu opened at `anchor` (same space:
    /// window-local for the in-window menu, screen for popups). Fixed width + known row heights
    /// mean positions are computed, not measured, so cascading submenus flip left / move up
    /// before the first frame.
    fn layout(&self, area: Bounds<Pixels>, anchor: Point<Pixels>) -> Vec<Bounds<Pixels>> {
        let levels = self.levels();
        let m = liquid::metrics(self.surface.glass());
        let (ax, ay) = (f32::from(area.origin.x), f32::from(area.origin.y));
        let (right, bottom) = (ax + f32::from(area.size.width), ay + f32::from(area.size.height));
        let max_h = (bottom - ay - 2. * EDGE).max(m.row_h);
        let mut out: Vec<Bounds<Pixels>> = Vec::new();
        for (lv, items) in levels.iter().enumerate() {
            let quick = lv == 0 && !self.quick.is_empty();
            // a bordered panel's border sits outside its content (the in-window fallback) or inside its window (the
            // popups): only the popups need the extra 2 px, and the in-window menus keep `level_height` (issue 1877)
            let bordered = self.bordered() && self.popup.is_some() && std::env::var_os("RF_INWINDOW_MENU").is_none();
            let room = self.popup.as_ref().filter(|_| lv == 0).map_or(0., |pp| pp.room);
            let wanted = popup_height(items, quick, self.show_quick_labels(), &m, bordered) + room;
            let mut h = wanted.min(max_h);
            let w = self.level_width(lv);
            let (x, y) = match out.last() {
                None => {
                    let (px_, py_) = (f32::from(anchor.x), f32::from(anchor.y));
                    let mut x = if px_ + w > right - EDGE { px_ - w } else { px_ };
                    x = x.clamp(ax + EDGE, (right - EDGE - w).max(ax + EDGE));
                    let shown = self.popup.as_ref().filter(|pp| pp.late_shell).and_then(|pp| {
                        pp.wins.borrow().first().map(|(_, key)| (f32::from(key.bounds.origin.y), f32::from(key.bounds.size.height)))
                    });
                    let (y, height) = root_placement(ay, bottom, py_, h, shown);
                    h = height;
                    (x, y)
                }
                Some(prev) => {
                    let (px0, py0) = (f32::from(prev.origin.x), f32::from(prev.origin.y));
                    let parent_w = f32::from(prev.size.width);
                    let parent = &levels[lv - 1];
                    let ix = self.open[lv - 1];
                    let parent_quick = lv == 1 && !self.quick.is_empty();
                    // (a parent that scrolls: where the row is now; the offset is 0 or below)
                    let scrolled = f32::from(self.scroll_of(lv - 1).offset().y);
                    let row_y = py0 + m.pad_y + if parent_quick { quick_h(&m, self.show_quick_labels()) } else { 0. } + parent[..ix].iter().map(|i| i.height(&m)).sum::<f32>() + scrolled;
                    let x = submenu_x_for(px0, parent_w, w, ax, right, gpui::layout_rtl());
                    let mut y = row_y - m.pad_y;
                    if y + h > bottom - EDGE {
                        y = (bottom - EDGE - h).max(ay + EDGE);
                    }
                    // (its row scrolled up past the screen's top: the submenu stays on the screen; above it, its window was given
                    // a place on no display and came up as large as the screen, issue 205)
                    y = y.max(ay + EDGE);
                    (x, y)
                }
            };
            // (remembered for `render_level`: a level that was given its whole height is never one that scrolls)
            {
                let mut fits = self.fits.borrow_mut();
                if fits.len() <= lv {
                    fits.resize(lv + 1, false);
                }
                fits[lv] = wanted <= h;
            }
            out.push(Bounds::new(point(px(x), px(y)), size(px(w), px(h))));
        }
        out
    }

    /// The scroll of level `lv`'s list (made on first use).
    fn scroll_of(&self, lv: usize) -> ScrollHandle {
        let mut v = self.scrolls.borrow_mut();
        while v.len() <= lv {
            v.push(ScrollHandle::new());
        }
        v[lv].clone()
    }

    /// Content of one level (quick row + rows), scrolling when taller than `max_h`.
    fn render_level(&self, lv: usize, items: &Rc<Vec<Item>>, p: &Palette, max_h: Option<f32>, cx: &mut Context<Self>) -> AnyElement {
        let m = liquid::metrics(self.surface.glass());
        let quick = lv == 0 && !self.quick.is_empty();
        let full = level_height(items, quick, self.show_quick_labels(), &m);
        // `max_h` is the window's height on the popup path, borders included (see `popup_height`): a level that exactly
        // fills its area is not more than the content, so it must not scroll (issue 1877)
        let bordered = self.bordered() && self.popup.is_some() && std::env::var_os("RF_INWINDOW_MENU").is_none();
        let cap = max_h.map(|mh| mh - if bordered { 2. } else { 0. });
        let scroll = level_scrolls(full, cap, self.fits.borrow().get(lv).copied());
        let list_max = cap.unwrap_or(full) - 2. * m.pad_y - if quick { quick_h(&m, self.show_quick_labels()) } else { 0. };
        let handle = self.scroll_of(lv);
        let mut list =
            v_flex().id(("menu-list", lv)).relative().when(scroll, |d| d.max_h(px(list_max)).overflow_y_scroll().track_scroll(&handle));
        // the leading tick column: only in the liquid look, only when some row of this level is ticked
        let column = liquid::has_tick_column(self.surface.glass(), items.iter().any(|i| matches!(i, Item::Action { checked: true, .. })));
        // the leading side column: when some row of this level has a side button
        let side_col = items.iter().any(|i| matches!(i, Item::Action { side: Some(_), enabled: true, .. }));
        if self.surface.glass() {
            // one capsule behind the rows (the list's first child), gliding from row to row
            if let Some(top) = self.capsule_top(lv, items, &m) {
                list = list.child(liquid::highlight_capsule(top, &m, p.dark, p.menu_hover_bg));
            }
        }
        for (ix, item) in items.iter().enumerate() {
            list = list.child(self.render_row(lv, ix, item, column, side_col, p, cx));
        }
        // a level taller than the screen scrolls, and shows that it does (issue 175: "the context menu often gets cut off")
        let body: AnyElement = if scroll {
            // (the rows end before the scrollbar, which lies over the list's edge: it touched the shortcuts)
            div()
                .relative()
                .child(list.pr(px(8.)))
                .child(Scrollbar::vertical(("menu-scrollbar", lv), &handle, ScrollbarMode::Always))
                .into_any_element()
        } else {
            list.into_any_element()
        };
        rf_ui::a11y::menu(v_flex().id(("menu-level", lv)), crate::t!("Menü"))
            .w_full()
            .px(px(m.pad_x))
            .py(px(m.pad_y))
            .on_hover(cx.listener(move |m, on: &bool, _, cx| m.level_hover(lv, *on, cx)))
            // (before the rows see it: a press that never reaches a row makes no click)
            .when(lv > 0, |d| {
                d.capture_any_mouse_down(cx.listener(|m, _, _, cx| {
                    if press_too_soon(m.filled, m.open.first().copied(), Instant::now()) {
                        cx.stop_propagation();
                    }
                }))
            })
            .when(quick, |d| d.child(self.render_quick(p, cx)))
            .child(body)
            .into_any_element()
    }
}

impl Render for MenuView {
    /// The in-window fallback (popup mode renders through `LevelView`s instead).
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        // (not the whole surface: on Wayland the window's shadow is part of it, and a menu at the bottom edge lost its last row
        // there. The panels are children of the content, so its corner is taken off their places.)
        let area = rf_ui::root::content_bounds(window);
        let levels = self.levels();
        self.measure_levels(cx);
        let rects = self.layout(area, self.pos);
        let mut panels: Vec<AnyElement> = Vec::new();
        for (lv, (items, r)) in levels.iter().zip(&rects).enumerate() {
            let (x, y) = (f32::from(r.origin.x - area.origin.x), f32::from(r.origin.y - area.origin.y));
            let content = self.render_level(lv, items, &p, Some(f32::from(r.size.height)), cx);
            panels.push(
                Popup::Card.panel(div(), p.border)
                    .id(("menu", lv))
                    // the rows behind get no hover (or tooltip) from a pointer on the menu
                    .occlude()
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(f32::from(r.size.width)))
                    .bg(p.popup_fill(Popup::Card, None))
                    .text_color(p.text)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .on_scroll(|_, _, cx| cx.stop_propagation())
                    .child(content)
                    // Fluent flyout entrance: a short fade with a few pixels of drop
                    .with_animation(("menu-in", lv), Animation::new(Duration::from_millis(140)).with_easing(ease_out_quint()), move |el, t| {
                        el.opacity(t).top(px(y - 6. * (1. - t)))
                    })
                    .into_any_element(),
            );
        }

        // a highlight capsule still on its way: draw again next frame (and only then)
        if self.any_glide_busy() {
            window.request_animation_frame();
        }
        div()
            .id("menu-layer")
            .absolute()
            .inset_0()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|m, ev: &KeyDownEvent, window, cx| m.on_key(ev, window, cx)))
            // click-away
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, window, cx| close(window, cx)))
            // right-click elsewhere: the click also reaches the list below, which may open a
            // new menu (in either order) — only close if this menu is still the open one
            .on_mouse_down(MouseButton::Right, cx.listener(|_, _, window, cx| {
                let me = cx.entity_id();
                if host(cx).is_some_and(|h| h.view.entity_id() == me) {
                    close(window, cx)
                }
            }))
            .on_scroll(cx.listener(|_, _, window, cx| close(window, cx)))
            .children(panels)
    }
}

/// Result of matching a pressed access key against a menu level (issue 659).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MnemonicMatch {
    None,
    /// Exactly one selectable item matches: execute it (or open it if it is a submenu).
    Activate(usize),
    /// Multiple selectable items share the key: cycle highlight to this row (Win32 menu behaviour).
    Highlight(usize),
}

/// Candidate lowercased mnemonic characters for a keystroke, ignoring Ctrl/Win chords.
/// Checks `key_char` first (handles localized letters and numpad digits) and falls back to `key`
/// (handles Alt+key and non-Latin IMEs such as Korean Hangul where `key_char` is e.g. `"ㅎ"` while `key` is `"g"`).
fn mnemonic_candidates(key: &str, key_char: Option<&str>, ctrl: bool, platform: bool) -> [Option<char>; 2] {
    if ctrl || platform {
        return [None, None];
    }
    let single = |s: &str| {
        let mut it = s.chars();
        let ch = it.next()?;
        (it.next().is_none() && (ch.is_alphanumeric() || ch.is_ascii_punctuation())).then(|| ch.to_lowercase().next()).flatten()
    };
    let first = key_char.and_then(single);
    let second = single(key).filter(|c| Some(*c) != first);
    match (first, second) {
        (Some(a), b) => [Some(a), b],
        (None, Some(b)) => [Some(b), None],
        (None, None) => [None, None],
    }
}

/// The next selectable row whose name begins with `ch`, for a letter that is no row's own ("Python script(&1)" with P, issue 6470).
/// The caller only marks it: a letter that did nothing before must not run "Delete" by surprise.
fn first_letter_match(items: &[Item], current_hl: Option<usize>, ch: char) -> Option<usize> {
    let begins = |item: &Item| match item {
        Item::Action { enabled: true, label, .. } | Item::Sub { label, .. } => label.chars().find(|c| c.is_alphanumeric()).and_then(|c| c.to_lowercase().next()) == Some(ch),
        _ => false,
    };
    let rows = || items.iter().enumerate().filter(|(_, item)| begins(item)).map(|(ix, _)| ix);
    rows().find(|&ix| current_hl.is_some_and(|cur| ix > cur)).or_else(|| rows().next())
}

/// Matches `ch` against selectable items in one menu level, starting after `current_hl` when cycling duplicates.
fn mnemonic_match(items: &[Item], current_hl: Option<usize>, ch: char) -> MnemonicMatch {
    let mut matches = Vec::new();
    for (ix, item) in items.iter().enumerate() {
        if item.mnemonic_char() == Some(ch) {
            matches.push(ix);
        }
    }
    match matches.as_slice() {
        [] => MnemonicMatch::None,
        &[only] => MnemonicMatch::Activate(only),
        many => {
            let next = current_hl
                .and_then(|cur| many.iter().copied().find(|&ix| ix > cur))
                .unwrap_or(many[0]);
            MnemonicMatch::Highlight(next)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AfterClose, Capsule, Item, Menu, MenuIcon, Quick, quick_into_rows, quick_with_current_keys, split_tip, MnemonicMatch, after_close, capsule_target, expand_sides, first_letter_match, level_height, level_scrolls, menu_put_away, mnemonic_candidates, mnemonic_match, popup_height, should_reactivate_menu_owner, without_stray_separators};

    #[cfg(windows)]
    #[test]
    fn desktop_menus_have_glass_only_while_the_dock_popups_do() {
        use super::desktop_glass;
        use rf_ui::look::{Material::Automatic, Popup};
        let surface = |plain, popup_no_glass| Automatic.resolve(desktop_glass(true, plain, popup_no_glass), false, true, true);
        assert_eq!(surface(false, false), Popup::Glass);
        assert_eq!(surface(true, false), Popup::Acrylic, "a plain Dock");
        assert_eq!(surface(false, true), Popup::Acrylic, "a Dock that follows a theme without glass");
        assert!(!desktop_glass(false, false, false));
    }

    #[test]
    fn only_shell_menus_wait_for_the_first_batch_and_the_wait_is_bounded() {
        use super::{Sub, SHELL_WAIT, has_shell_row};
        let mut row = Item::Sub {
            label: "More".into(), icon: MenuIcon::None, hint: None, mnemonic: None, click: None,
            items: Sub::Pending { key: "more", fallback: None },
        };
        assert!(has_shell_row(std::slice::from_ref(&row)));
        if let Item::Sub { items, .. } = &mut row {
            *items = Sub::Pending { key: "openwith", fallback: None };
        }
        assert!(!has_shell_row(&[row]));
        assert!(SHELL_WAIT <= std::time::Duration::from_millis(150));
    }

    #[test]
    fn a_submenu_windows_left_empty_becomes_a_row_with_the_same_name_and_letter() {
        use super::{Sub, liquid, opens_classic};
        let row = Item::Sub {
            label: "Show more options".into(), icon: MenuIcon::None, hint: Some("Shift".into()), mnemonic: Some('m'), click: None,
            items: Sub::Pending { key: "more", fallback: None },
        };
        let now = opens_classic(&row, std::rc::Rc::new(|_: &mut gpui::Window, _: &mut gpui::App| {}));
        assert_eq!(now.mnemonic_char(), Some('m'));
        assert!(now.selectable());
        let m = liquid::metrics(false);
        assert_eq!(now.height(&m), row.height(&m), "the rows under it stay where they are");
        assert!(matches!(now, Item::Action { label, hint: Some(hint), was_sub: true, .. } if label == "Show more options" && hint == "Shift"));
    }

    #[test]
    fn rows_that_replace_loading_take_no_press_at_first() {
        use super::{FILLED_REST, press_too_soon};
        use std::time::{Duration, Instant};
        let at = Instant::now();
        let filled = Some((3, at));
        assert!(press_too_soon(filled, Some(3), at));
        assert!(press_too_soon(filled, Some(3), at + FILLED_REST - Duration::from_millis(1)));
        assert!(!press_too_soon(filled, Some(3), at + FILLED_REST), "from then on it is a press like any other");
        assert!(!press_too_soon(filled, Some(1), at), "another submenu");
        assert!(!press_too_soon(None, Some(3), at), "the rows were there when it opened");
    }

    #[test]
    fn late_shell_rows_do_not_move_the_menu_up_under_the_pointer() {
        use super::root_placement;
        // A 1600 pixel display at 175%, with the pointer just below its middle (issue 1998).
        assert_eq!(root_placement(0., 914., 501., 490., None), (416., 490.));
        assert_eq!(root_placement(0., 914., 501., 490., Some((501., 354.))), (501., 405.), "down to the edge of the screen, then it scrolls");
        assert!(level_scrolls(490., Some(405.), Some(false)));
        assert_eq!(root_placement(-914., 0., -100., 260., Some((-268., 260.))), (-268., 260.));
        assert_eq!(root_placement(0., 914., 501., 300., Some((501., 90.))), (501., 300.));
        assert_eq!(root_placement(0., 1400., 501., 411., Some((501., 370.))), (501., 411.), "room below: no scroll bar");
    }

    /// Issue 7866: an mp4 after a jpg.
    #[test]
    fn late_rows_are_remembered_for_each_type_of_file() {
        let of = |t: &str| ("files", t.to_string());
        let mut rows = super::LateRows::default();
        let folder = ("items", String::new());
        assert!(!rows.stayed_empty(&folder), "the first menu shows the arrow");
        rows.empty.insert(folder.clone(), true);
        assert!(rows.stayed_empty(&folder) && !rows.stayed_empty(&("items", "mp4".into())));
        assert_eq!(rows.expected(&of("mp4")), 0.);
        rows.remember(&of("mp4"), 512.);
        rows.remember(&of("jpg"), 320.);
        assert_eq!(rows.expected(&of("mp4")), 512., "The picture's menu in between changes nothing");
        assert_eq!(rows.expected(&of("jpg")), 320.);
        assert_eq!(rows.expected(&of("txt")), 320., "A type not seen yet: as the last menu of a file");
        assert_eq!(rows.expected(&("folders", String::new())), 0.);
    }

    #[test]
    fn a_menu_near_the_bottom_opens_where_late_rows_fit_without_scrolling() {
        use super::{room_for_late_rows, root_placement};
        // The menu of issue 7866: two rows of its own, sixteen of Windows', a click 180 above the bottom of the screen.
        let (own, late) = (110., 512.);
        let room = room_for_late_rows(1080., 900., own, late);
        let (y, height) = root_placement(0., 1080., 900., own + room, None);
        assert_eq!((y, height), (450., 622.), "It opens higher, with room for them");
        let with_rows = root_placement(0., 1080., 900., own + late, Some((y, height)));
        assert_eq!(with_rows, (y, height), "The rows fill that room, and the menu neither moves nor scrolls");
        assert_eq!(root_placement(0., 1080., 900., own + 96., Some((y, height))), (450., 206.), "With fewer rows it gets shorter and its top stays");

        assert_eq!(room_for_late_rows(1080., 300., own, late), 0., "They fit under a menu opened higher up, which grows as before");
        assert_eq!(room_for_late_rows(1080., 1000., own, 0.), 0., "No rows came the last time");
    }

    #[test]
    fn only_a_taller_menu_at_the_same_corner_grows_in_place() {
        use super::{LevelKey, grows_in_place};
        use gpui::{Bounds, point, px, size};
        let key = |y: f32, w: f32, h: f32, path: Vec<usize>| LevelKey { root_gen: 0, path, bounds: Bounds::new(point(px(10.), px(y)), size(px(w), px(h))) };
        let have = key(50., 300., 370., vec![]);
        assert!(grows_in_place(&have, &key(50., 300., 411., vec![])));
        assert!(!grows_in_place(&have, &key(50., 300., 370., vec![])), "nothing changed");
        assert!(!grows_in_place(&have, &key(20., 300., 411., vec![])), "moved");
        assert!(!grows_in_place(&have, &key(50., 320., 411., vec![])), "wider");
        assert!(!grows_in_place(&have, &key(50., 300., 411., vec![2])), "another level");
    }

    /// Issue 1400: with the side buttons shown as rows, "Copy in quotation marks (Ctrl+Alt+C)" was the row's name; the shortcut
    /// belongs in the row's shortcut column, as the row above it has its own.
    #[test]
    fn a_side_button_made_a_row_shows_its_keys_where_rows_do() {
        let row = Item::action("Copy item path", MenuIcon::None, |_, _| {}).side(rf_ui::IconName::Quote, "Copy in quotation marks", false, |_, _| {}).side_keys("Ctrl+Alt+C");
        let rows = expand_sides(vec![row]);
        let shown: Vec<(String, Option<String>)> = rows
            .iter()
            .map(|i| match i {
                Item::Action { label, hint, .. } => (label.to_string(), hint.as_ref().map(|h| h.to_string())),
                _ => (String::new(), None),
            })
            .collect();
        assert_eq!(shown, [("Copy item path".to_string(), None), ("Copy in quotation marks".to_string(), Some("Ctrl+Alt+C".to_string()))]);
    }

    #[test]
    fn after_close_restores_refreshes_or_dismisses() {
        assert_eq!(after_close(true, true), AfterClose::Restore);
        assert_eq!(after_close(true, false), AfterClose::Restore);
        assert_eq!(after_close(false, true), AfterClose::RefreshMain);
        assert_eq!(after_close(false, false), AfterClose::DismissOwner);
    }

    /// Issue 368: when an empty "Show more options" row goes, the separators around it do not pile up.
    #[test]
    fn a_removed_row_leaves_no_stray_separators() {
        let a = || Item::action("a", MenuIcon::None, |_, _| {});
        let kinds = |v: &[Item]| v.iter().map(|i| if matches!(i, Item::Separator) { '-' } else { 'a' }).collect::<String>();
        assert_eq!(kinds(&without_stray_separators(vec![a(), Item::Separator, Item::Separator, a()])), "a-a");
        assert_eq!(kinds(&without_stray_separators(vec![a(), Item::Separator])), "a");
        assert_eq!(kinds(&without_stray_separators(vec![Item::Separator, a(), Item::Separator, a()])), "a-a");
    }
    use crate::liquid::metrics;

    fn rows(n: usize, seps: usize) -> Vec<Item> {
        let mut v: Vec<Item> = (0..n).map(|i| Item::action(format!("row {i}"), MenuIcon::None, |_, _| {})).collect();
        v.extend((0..seps).map(|_| Item::Separator));
        v
    }

    #[test]
    fn a_quick_buttons_tip_splits_into_the_rows_name_and_its_shortcut() {
        assert_eq!(split_tip("Cut  (Ctrl+X)"), ("Cut".to_string(), Some("Ctrl+X".to_string())));
        assert_eq!(split_tip("Özellikler  (Alt+Enter)"), ("Özellikler".to_string(), Some("Alt+Enter".to_string())));
        assert_eq!(split_tip("Share"), ("Share".to_string(), None));
        // a name with brackets of its own is not cut
        assert_eq!(split_tip("Copy (as path)"), ("Copy (as path)".to_string(), None));
    }

    #[test]
    fn the_quick_buttons_become_rows_above_a_separator() {
        let menu = Menu {
            quick: vec![Quick::new(super::L::Copy, "Copy  (Ctrl+C)", true, |_, _| {}).key('c'), Quick::new(super::L::Share2, "Share", false, |_, _| {})],
            items: rows(2, 0),
        };
        let out = quick_into_rows(menu);
        assert!(out.quick.is_empty());
        assert_eq!(out.items.len(), 2 + 1 + 2);
        assert!(matches!(out.items[2], Item::Separator));
    }

    /// Issue 6326: Copy's button said Ctrl+C after the command was given another key.
    #[test]
    fn the_quick_buttons_name_the_keys_their_commands_have_now() {
        let menu = Menu {
            quick: vec![
                Quick::new(super::L::Copy, "Copy  (Ctrl+C)", true, |_, _| {}).keys("Ctrl+C"),
                Quick::new(super::L::Scissors, "Cut  (Ctrl+X)", true, |_, _| {}).keys("Ctrl+X"),
                Quick::new(super::L::Share2, "Share", true, |_, _| {}),
            ],
            items: rows(1, 0),
        };
        // (Copy moved to F9, Cut's shortcut taken away)
        let menu = quick_with_current_keys(menu, |_, keys| if keys == "Ctrl+C" { "Copy  (F9)".into() } else { "Cut".into() });
        assert_eq!(menu.quick.iter().map(|q| q.tip.as_ref()).collect::<Vec<_>>(), ["Copy  (F9)", "Cut", "Share"]);
        // and so do the rows they become
        let hints: Vec<Option<String>> = quick_into_rows(menu).items.iter().filter_map(|i| match i {
            Item::Action { hint, .. } => Some(hint.as_ref().map(|h| h.to_string())),
            _ => None,
        }).take(3).collect();
        assert_eq!(hints, [Some("F9".to_string()), None, None]);
    }

    #[test]
    fn the_classic_menu_keeps_its_measures() {
        let m = metrics(false);
        // 4 px above and below, 32 px rows, 9 px separators: what the menu always was
        assert_eq!(level_height(&rows(5, 2), false, false, &m), 8.0 + 5.0 * 32.0 + 2.0 * 9.0);
        // the quick row of icon buttons sits on top (44 px row + 1 px divider + 4 px bottom separator gap)
        assert_eq!(level_height(&rows(1, 0), true, false, &m), 8.0 + 49.0 + 32.0);
        // with names under the quick icon buttons (issue 8744): 60 px row + 1 px divider + 4 px bottom separator gap
        assert_eq!(level_height(&rows(1, 0), true, true, &m), 8.0 + 65.0 + 32.0);
    }

    #[test]
    fn the_capsule_follows_the_pointer_and_keeps_its_place_over_a_disabled_row() {
        let items = vec![
            Item::action("a", MenuIcon::None, |_, _| {}),
            Item::action("b (disabled)", MenuIcon::None, |_, _| {}).enabled(false),
            Item::Separator,
            Item::action("c", MenuIcon::None, |_, _| {}),
            Item::sub("d", MenuIcon::None, vec![]),
        ];
        // a chosen row, a sub
        assert_eq!(capsule_target(Some((0, 0)), &[], 0, &items), Capsule::Row(0));
        assert_eq!(capsule_target(Some((0, 4)), &[], 0, &items), Capsule::Row(4));
        // on a disabled row (or a separator) there is no capsule but it is not forgotten: a -> b -> c glides from a to c
        assert_eq!(capsule_target(Some((0, 1)), &[], 0, &items), Capsule::Hidden);
        assert_eq!(capsule_target(Some((0, 2)), &[], 0, &items), Capsule::Hidden);
        // nothing highlighted in this level (the highlight is in another one): it is gone
        assert_eq!(capsule_target(None, &[], 0, &items), Capsule::Gone);
        assert_eq!(capsule_target(Some((1, 0)), &[], 0, &items), Capsule::Gone);
        // a row beyond the level (the items changed under the highlight) is not a row
        assert_eq!(capsule_target(Some((0, 9)), &[], 0, &items), Capsule::Gone);
        // the row whose submenu is open keeps the capsule while the pointer is in the submenu, and over a disabled row of this level
        assert_eq!(capsule_target(Some((1, 0)), &[4], 0, &items), Capsule::Row(4));
        assert_eq!(capsule_target(Some((0, 1)), &[4], 0, &items), Capsule::Row(4));
        // ... but a chosen row under the pointer wins
        assert_eq!(capsule_target(Some((0, 0)), &[4], 0, &items), Capsule::Row(0));
    }

    #[test]
    fn the_liquid_menu_has_34_px_rows_and_6_px_above_and_below() {
        let m = metrics(true);
        assert_eq!(level_height(&rows(5, 2), false, false, &m), 12.0 + 5.0 * 34.0 + 2.0 * 9.0);
        assert_eq!(Item::Separator.height(&m), 9.0);
        assert_eq!(rows(1, 0)[0].height(&m), 34.0);
    }

    #[test]
    fn every_opaque_menu_window_is_rounded_on_windows_11() {
        use super::windows_rounds;
        use rf_ui::look::Popup;
        assert!(windows_rounds(Popup::Plain, false, 22631));
        assert!(windows_rounds(Popup::Card, true, 22000));
        // a see-through card clears its own corners; glass and the system materials are rounded elsewhere
        assert!(!windows_rounds(Popup::Card, false, 22631));
        assert!(!windows_rounds(Popup::Acrylic, false, 22631));
        assert!(!windows_rounds(Popup::Plain, false, 19045));
    }

    /// Issue 4333: an opaque card menu (Solid with ClearType text on Windows 11) clears its window to white, and the white showed
    /// along the corners between Windows' rounded window and the card's own rounded edge. The square fill covers it; a see-through
    /// card, the square plain menu and the system materials need none.
    #[test]
    fn only_the_opaque_card_menu_fills_behind_its_rounded_corners() {
        use super::needs_square_fill;
        use rf_ui::look::Popup;
        assert!(needs_square_fill(Popup::Card, true));
        assert!(!needs_square_fill(Popup::Card, false));
        assert!(!needs_square_fill(Popup::Plain, true));
        assert!(!needs_square_fill(Popup::Acrylic, true));
    }

    /// Issue 1877: the opaque panel's `border_1` sits inside its popup window, so a window opened at `level_height`
    /// had its bottom (and top) padding eaten by the border: the last row's highlight stood 3 px from the bottom
    /// border against 5 px at the sides. The bordered popup needs the content height plus the two border pixels;
    /// the borderless glass panels and (outside `popup_height`) the content itself keep `level_height`.
    #[test]
    fn a_bordered_popup_opens_two_pixels_taller_than_its_content() {
        for liquid in [false, true] {
            let m = metrics(liquid);
            assert_eq!(popup_height(&rows(5, 2), false, false, &m, true), level_height(&rows(5, 2), false, false, &m) + 2.0);
            assert_eq!(popup_height(&rows(5, 2), false, false, &m, false), level_height(&rows(5, 2), false, false, &m));
            assert_eq!(popup_height(&rows(1, 0), true, false, &m, true), level_height(&rows(1, 0), true, false, &m) + 2.0);
            assert_eq!(popup_height(&rows(1, 0), true, true, &m, true), level_height(&rows(1, 0), true, true, &m) + 2.0);
        }
    }

    #[test]
    fn mnemonic_keys_activate_unique_matches_and_cycle_duplicates() {
        let items = vec![
            Item::action("반디뷰로 보기(1)", MenuIcon::None, |_, _| {}).mnemonic(Some('1')),
            Item::Separator,
            Item::sub("반디집(G)", MenuIcon::None, vec![]).mnemonic(Some('g')),
            Item::action("Disabled(X)", MenuIcon::None, |_, _| {}).enabled(false).mnemonic(Some('x')),
            Item::action("Compress ZIP(Z)", MenuIcon::None, |_, _| {}).mnemonic(Some('z')),
            Item::action("Test archive(Z)", MenuIcon::None, |_, _| {}).mnemonic(Some('z')),
        ];
        assert_eq!(mnemonic_match(&items, None, '1'), MnemonicMatch::Activate(0));
        assert_eq!(mnemonic_match(&items, None, 'g'), MnemonicMatch::Activate(2));
        assert_eq!(mnemonic_match(&items, None, 'x'), MnemonicMatch::None, "disabled items are skipped");
        assert_eq!(mnemonic_match(&items, None, 'l'), MnemonicMatch::None);
        // duplicate mnemonics cycle highlight in order and wrap around
        assert_eq!(mnemonic_match(&items, None, 'z'), MnemonicMatch::Highlight(4));
        assert_eq!(mnemonic_match(&items, Some(4), 'z'), MnemonicMatch::Highlight(5));
        assert_eq!(mnemonic_match(&items, Some(5), 'z'), MnemonicMatch::Highlight(4));
    }

    /// Issue 6470: "Python 脚本(&1)" is found by P too. The rows are walked in turn, a greyed one and a separator are passed over.
    #[test]
    fn a_letter_no_row_has_as_its_own_finds_the_names_that_begin_with_it() {
        let items = vec![
            Item::action("Python 脚本(1)", MenuIcon::None, |_, _| {}).mnemonic(Some('1')),
            Item::Separator,
            Item::action("Paste", MenuIcon::None, |_, _| {}).enabled(false),
            Item::sub("PowerShell", MenuIcon::None, vec![]),
            Item::action("脚本", MenuIcon::None, |_, _| {}),
        ];
        assert_eq!(first_letter_match(&items, None, 'p'), Some(0));
        assert_eq!(first_letter_match(&items, Some(0), 'p'), Some(3));
        assert_eq!(first_letter_match(&items, Some(3), 'p'), Some(0));
        assert_eq!(first_letter_match(&items, None, '脚'), Some(4));
        assert_eq!(first_letter_match(&items, None, 's'), None);
    }

    #[test]
    fn mnemonic_candidates_handle_ime_alt_and_ignore_ctrl() {
        assert_eq!(mnemonic_candidates("g", Some("g"), false, false), [Some('g'), None]);
        assert_eq!(mnemonic_candidates("g", Some("ㅎ"), false, false), [Some('ㅎ'), Some('g')]);
        assert_eq!(mnemonic_candidates("7", Some("7"), false, false), [Some('7'), None]);
        assert_eq!(mnemonic_candidates("g", None, false, false), [Some('g'), None]);
        assert_eq!(mnemonic_candidates("g", Some("g"), true, false), [None, None]);
        assert_eq!(mnemonic_candidates("g", Some("g"), false, true), [None, None]);
        assert_eq!(mnemonic_candidates("enter", None, false, false), [None, None]);
        assert_eq!(mnemonic_candidates("`", Some("`"), false, false), [Some('`'), None]);
    }

    #[test]
    fn menu_owner_is_not_reactivated_when_command_opens_a_new_window() {
        assert!(should_reactivate_menu_owner(false, &[1u64, 2], &[1], false), "popup closed, no new window opened");
        assert!(should_reactivate_menu_owner(false, &[1u64], &[1], false));
        assert!(!should_reactivate_menu_owner(true, &[1u64], &[1], false), "another menu opened meanwhile");
        assert!(!should_reactivate_menu_owner(false, &[1u64, 2], &[1, 3], false), "new window opened: keep focus on it");
        assert!(!should_reactivate_menu_owner(false, &[1u64], &[1], true), "a passive menu's owner is never brought to the foreground, even when nothing changed");
        assert!(!should_reactivate_menu_owner(false, &[1u64, 2], &[1], true), "a passive menu's owner stays behind the program in front");
    }

    #[test]
    fn a_passive_menu_is_put_away_only_by_a_press_outside_it() {
        assert!(menu_put_away(true, true, true, 0), "a press outside a passive menu puts it away");
        assert!(menu_put_away(true, true, false, 5000), "a press outside a passive menu puts it away even with another program in front");
        assert!(!menu_put_away(true, false, false, 5000), "a passive menu is not put away just because another program (a full-screen game) is in front");
        assert!(!menu_put_away(true, false, true, 5000), "no press outside: a passive menu stays");
        assert!(menu_put_away(false, false, false, 5000), "a normal menu whose window never got the foreground is put away");
        assert!(!menu_put_away(false, false, true, 5000), "a normal menu in front stays");
        assert!(!menu_put_away(false, false, false, 100), "a normal menu still gets its grace period in front of another program");
        assert!(menu_put_away(false, true, true, 0), "a normal menu is put away by a press outside it");
    }

    #[test]
    fn monochrome_shell_mask_tints_foreground_and_keeps_background_transparent() {
        use super::tint_monochrome_bgra;
        use crate::theme::Palette;
        // 2 pixels: transparent background (1-bit white), opaque foreground (0-bit black)
        let mask = [0, 0, 0, 0, 0, 0, 0, 255];

        let dark = tint_monochrome_bgra(&mask, Palette::dark().text);
        assert_eq!(&dark[0..4], &[0, 0, 0, 0], "background stays transparent on dark menu");
        assert_eq!(&dark[4..7], &[255, 255, 255], "foreground takes dark menu white text colour");
        assert!(dark[7] > 200, "foreground stays visible");

        let light = tint_monochrome_bgra(&mask, Palette::light().text);
        assert_eq!(&light[0..4], &[0, 0, 0, 0], "background stays transparent on light menu");
        assert_eq!(&light[4..7], &[0, 0, 0], "foreground takes light menu dark text colour");
        assert!(light[7] > 200, "foreground stays visible");
    }

    #[test]
    fn inlining_late_items_at_the_end_keeps_an_open_submenu_above_them() {
        use super::keep_open_before_inlined;
        assert!(keep_open_before_inlined(&[1], Some(5)));
        assert!(keep_open_before_inlined(&[2, 0], Some(5)));
        assert!(!keep_open_before_inlined(&[5], Some(5)));
        assert!(!keep_open_before_inlined(&[6], Some(5)));
        assert!(!keep_open_before_inlined(&[], Some(5)));
        assert!(!keep_open_before_inlined(&[1], None));
    }

    /// Issue 1795: a right click in the top `EDGE` pixels of the screen (the very top of a maximized window) put the menu on the
    /// screen's bottom edge instead of under the pointer.
    #[test]
    fn a_menu_opened_at_the_top_edge_stays_at_the_top() {
        use super::menu_y;
        let (ay, bottom, h) = (0., 1080., 600.);
        for py in [0., 2., 7., 8.] {
            assert_eq!(menu_y(ay, bottom, py, h), 8., "a click {py} px from the top: the menu hangs from the top edge");
        }
        assert_eq!(menu_y(ay, bottom, 100., h), 100., "past the margin the menu is under the pointer");
    }

    /// The rest of the placement: under the pointer when it fits and only as far up as it must go when it does not.
    #[test]
    fn a_menu_stays_inside_the_area_around_the_pointer() {
        use super::menu_y;
        let (ay, bottom) = (0., 1080.);
        assert_eq!(menu_y(ay, bottom, 1000., 600.), 472., "near the bottom its foot rests on the bottom edge");
        assert_eq!(menu_y(ay, bottom, 480., 600.), 472., "a little too low moves it up by that little only");
        assert_eq!(menu_y(ay, bottom, 500., 1064.), 8., "taller than the area: from the top edge, scrolling");
        assert_eq!(menu_y(ay, bottom, 20., 300.), 20., "room below: under the pointer");
        assert_eq!(menu_y(ay, bottom, -40., 600.), 8., "the pointer above the area: the top edge, not the bottom");
        assert_eq!(menu_y(ay, bottom, 1200., 300.), 772., "the pointer below the area: the bottom edge, above it");
        // a menu at a display that does not start at the screen's top (a monitor above the main one)
        assert_eq!(menu_y(-1200., -120., -1190., 600.), -1190., "the pointer's own display is the area");
    }

    /// A submenu opens beside its parent in the reading direction, and on the other side when there is no room.
    #[test]
    fn a_submenu_opens_in_the_reading_direction_where_it_fits() {
        use super::submenu_x;
        assert_eq!(submenu_x(500., 300., 0., 1920., false), 798.);
        assert_eq!(submenu_x(1500., 300., 0., 1920., false), 1202., "no room at the right");
        assert_eq!(submenu_x(500., 300., 0., 1920., true), 202.);
        assert_eq!(submenu_x(100., 300., 0., 1920., true), 398., "no room at the left");
        assert_eq!(submenu_x(2020., 300., 1920., 3840., true), 2318., "the left edge is the display's own");
        assert_eq!(submenu_x(100., 300., 0., 500., true), 8., "room on neither side: from the left edge");
        assert_eq!(submenu_x(100., 300., 0., 500., false), 8.);
    }

    #[test]
    fn quick_bar_height_includes_separator_bottom_gap() {
        let m = super::liquid::metrics(false);
        assert_eq!(super::quick_sep_bottom(&m), (m.sep_h - 1.) / 2.);
        assert_eq!(super::quick_h(&m, false), super::quick_row_h(false) + 1. + (m.sep_h - 1.) / 2.);
        assert_eq!(super::quick_h(&m, true), super::quick_row_h(true) + 1. + (m.sep_h - 1.) / 2.);
        // Both normal and compact grow by the same extra height when labels are on (issue 8744).
        assert_eq!(super::quick_row_h_for(false, false, 1.0), 44.0);
        assert_eq!(super::quick_row_h_for(false, true, 1.0), 60.0);
        assert_eq!(super::quick_row_h_for(true, false, 1.0), 36.0);
        assert_eq!(super::quick_row_h_for(true, true, 1.0), 52.0);
        assert_eq!(super::quick_row_h_for(false, true, 1.25), 75.0);
        assert_eq!(super::quick_row_h_for(true, true, 1.25), 65.0);
    }

    #[test]
    fn quick_button_widths_grow_for_labels_and_cap_extreme_translations() {
        use super::quick_button_widths;
        // Empty list stays empty.
        assert_eq!(quick_button_widths(&[], false, 1.0, 8.0, 480.0), (vec![], 0.0));
        // Short labels stay at the 36 px floor and fit inside the default 300 px menu.
        let (short_w, short_total) = quick_button_widths(&[16., 20., 18.], false, 1.0, 8.0, 480.0);
        assert_eq!(short_w, vec![36., 36., 36.]);
        assert!(short_total < 300.0);
        // Realistic Turkish labels widen only the buttons that need more room and expand the menu past 300 px.
        let (tr_w, tr_total) = quick_button_widths(&[18., 38., 36., 78., 31., 12., 44.], false, 1.0, 8.0, 480.0);
        assert_eq!(tr_w, vec![36., 46., 44., 86., 39., 36., 52.]);
        assert_eq!(tr_total, 387.0, "sum 339 + 16 panel + 8 row + 24 gaps");
        // Explorer toolbar counts 1 px dividers instead of 4 px gaps.
        let (exp_w, exp_total) = quick_button_widths(&[18., 38., 36., 78., 31., 12., 44.], true, 1.0, 8.0, 480.0);
        assert_eq!(exp_w, tr_w);
        assert_eq!(exp_total, 369.0, "sum 339 + 16 panel + 8 row + 6 dividers");
        // Very long translations cap the menu at 480 px while shorter buttons (including one slightly
        // above the 36 px floor) keep their full width.
        let (long_w, long_total) = quick_button_widths(&[16., 38., 220., 220., 18., 16., 20.], false, 1.0, 8.0, 480.0);
        assert_eq!(long_w[0], 36.0);
        assert_eq!(long_w[1], 46.0, "shorter label above floor must not be shrunk by extreme neighbours");
        assert_eq!(long_w[4], 36.0);
        assert_eq!(long_w[2], 121.0);
        assert_eq!(long_w[3], 121.0);
        assert!(long_total <= 480.0, "menu width {long_total} must not exceed cap");
        // Text scale multiplies button floors, padding, and gaps.
        let (scaled_w, scaled_total) = quick_button_widths(&[16., 50.], false, 1.25, 10.0, 600.0);
        assert_eq!(scaled_w, vec![45., 60.]);
        assert_eq!(scaled_total, 140.0, "sum 105 + 20 panel + 10 row + 5 gap");
    }

    /// Issues 2115, 2756: a lazy submenu opened while loading degrades after the wait instead of
    /// standing at "Loading…" for good.
    #[test]
    fn a_pending_submenu_expires_after_the_wait() {
        use std::time::{Duration, Instant};
        let t = Instant::now();
        assert!(!super::pending_expired(None, t), "never opened: not expired");
        assert!(!super::pending_expired(Some(t), t), "just opened");
        assert!(!super::pending_expired(Some(t), t + Duration::from_secs(4)));
        assert!(super::pending_expired(Some(t), t + super::PENDING_WAIT + Duration::from_millis(1)), "past the wait");
    }
    /// Issues 3373 and 3384: a popup window is a whole number of device pixels high, so the area a level gets can be up to one
    /// device pixel less than the height it asked for. Such a level fits and must not scroll; one that is really taller does.
    #[test]
    fn a_level_that_lost_a_device_pixel_to_the_window_does_not_scroll() {
        for scale in [1.0f32, 1.25, 1.5, 1.75, 2.0, 2.25, 3.0] {
            for tenth in 0..40 {
                let full = 480.0 + tenth as f32 * 0.173;
                // the window Windows makes: the height asked for, cut to whole device pixels
                let area = (full * scale).floor() / scale;
                assert!(!level_scrolls(full, Some(area), None), "{full} in {area} at {scale}");
            }
        }
        assert!(level_scrolls(700.0, Some(480.0), None), "a level taller than the screen leaves room for still scrolls");
        assert!(level_scrolls(482.0, Some(480.0), None));
        assert!(!level_scrolls(700.0, None, None), "no area given: laid out at its own height");
        // a level the layout gave its whole height never scrolls, even when its window came out several pixels short (issue 3535)
        assert!(!level_scrolls(482.0, Some(478.0), Some(true)));
        // one the screen cut short still does
        assert!(level_scrolls(700.0, Some(480.0), Some(false)));
    }

    #[test]
    fn submenus_close_on_leave_only_when_enabled_and_outside_all_levels() {
        assert!(!super::should_close_submenu_on_leave(false, false, true));
        assert!(!super::should_close_submenu_on_leave(true, true, true));
        assert!(!super::should_close_submenu_on_leave(true, false, false));
        assert!(super::should_close_submenu_on_leave(true, false, true));
    }

    #[test]
    fn only_the_glass_menu_is_made_see_through() {
        use super::{Popup, WindowBackgroundAppearance::Transparent, made_with};
        for surface in [Popup::Card, Popup::Plain, Popup::Mica, Popup::MicaAlt, Popup::Acrylic] {
            assert_ne!(made_with(surface, surface.background(true)), Transparent, "{surface:?} would be shown before its rows");
        }
        assert_eq!(made_with(Popup::Glass, Popup::Glass.background(true)), Transparent, "the glass starts under a window on the screen");
    }

    #[test]
    fn a_compact_menu_keeps_room_only_for_rows_that_can_still_come() {
        use super::rows_may_join;
        assert!(!rows_may_join(false, true, false), "the shell answered in time: the rows are all there and were measured");
        assert!(rows_may_join(true, false, false), "its rows will stand in the menu itself");
        assert!(rows_may_join(true, true, true), "\"Show more options\" itself may join");
        assert!(!rows_may_join(true, false, true), "that row is there already and the rest goes into its submenu");
    }

    #[test]
    fn compact_menu_fits_width_to_longest_label_within_bounds() {
        let short = vec![
            super::Item::action("View", super::MenuIcon::None, |_, _| {}),
            super::Item::action("Copy", super::MenuIcon::None, |_, _| {}),
        ];
        let with_hint = vec![
            super::Item::action("Refresh", super::MenuIcon::None, |_, _| {}).hint("Ctrl+Shift+R"),
        ];
        let very_long = vec![
            super::Item::action("Open this command in a brand new elevated terminal window", super::MenuIcon::None, |_, _| {}),
        ];
        let measure = |s: &str| s.chars().count() as f32 * 6.5;
        assert_eq!(super::compact_width_from_measure(&short, 0, 280.0, 1.0, measure), 176.0);
        let hinted = super::compact_width_from_measure(&with_hint, 0, 280.0, 1.0, measure);
        assert!(hinted > 176.0 && hinted < 280.0);
        assert_eq!(super::compact_width_from_measure(&very_long, 0, 280.0, 1.0, measure), 280.0);
        assert!(super::compact_width_from_measure(&short, 6, 280.0, 1.0, measure) >= 6.0 * 36.0 + 16.0);
        // A row with a side button and a shortcut has room for all of its label, at every text size: 4 px of panel and 8 of row at each
        // side, the icon and three gaps of 8, all following the text, and the button and the panel's border, which do not.
        let run: super::Run = std::rc::Rc::new(|_, _| {});
        let mut terminal = super::Item::action("Open in Terminal", super::MenuIcon::None, |_, _| {}).hint("Ctrl+Shift+`");
        if let super::Item::Action { side, .. } = &mut terminal {
            *side = Some(super::Side { icon: super::L::Check, tip: "As administrator".into(), keys: None, magic: false, run });
        }
        for scale in [0.75f32, 0.87, 1.0, 1.25] {
            let measure = |s: &str| s.chars().count() as f32 * 5.5 * scale;
            let texts = measure("Open in Terminal") + measure("Ctrl+Shift+`");
            let needed = texts + (2.0 * (4.0 + 8.0) + 16.0 + 3.0 * 8.0) * scale + super::SIDE_BUTTON + 2.0;
            let width = super::compact_width_from_measure(&[terminal.clone()], 0, 280.0 * scale, scale, measure);
            assert!(width >= needed, "{scale}: {width} for {needed}");
        }
        // Submenu placement uses the parent's own width rather than the child's.
        assert_eq!(super::submenu_x_for(100., 180., 260., 0., 1920., false), 278.);
    }
}
