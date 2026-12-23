//! The app's own context menu, drawn like Files / Windows 11 (Fluent): an optional row of
//! quick icon buttons on top (cut, copy, paste…), then icon + label + shortcut rows with
//! cascading submenus. The shell's own items arrive later into a lazy submenu ("Show more
//! options"), so the menu itself appears instantly.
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
        Item::Action { label: label.into(), icon, hint: None, mnemonic: None, enabled: true, checked: false, run: Rc::new(run), side: None }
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
}

impl Quick {
    pub fn new(icon: L, tip: impl Into<SharedString>, enabled: bool, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        Self { icon, tip: tip.into(), enabled, run: Rc::new(run), key: None }
    }

    pub fn key(mut self, key: char) -> Self {
        self.key = Some(key);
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

/// The menu's width: narrower with compact menus, whose text is smaller. Like the rows it follows Settings › Appearance › "Text size".
fn menu_w() -> f32 {
    sized(if crate::settings::compact_menus() { 280. } else { 300. })
}
/// The quick bar's button row height: lower with compact menus.
fn quick_row_h() -> f32 {
    sized(if crate::settings::compact_menus() { 36. } else { 44. })
}
/// Space below the quick bar's divider, matching an ordinary `Item::Separator`'s bottom half (issue 2664).
fn quick_sep_bottom(m: &Metrics) -> f32 {
    ((m.sep_h - 1.) / 2.).max(0.)
}
/// The quick bar's full height: button row, 1 px divider, and the separator's bottom space.
fn quick_h(m: &Metrics) -> f32 {
    quick_row_h() + 1. + quick_sep_bottom(m)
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
const HOVER_DELAY: Duration = Duration::from_millis(220);

pub struct MenuView {
    quick: Vec<Quick>,
    root: Rc<Vec<Item>>,
    /// Bumped by `set_root` (the root popup must be rebuilt).
    root_gen: u64,
    pos: Point<Pixels>,
    /// `open[d]` = index of the open submenu row in level `d`.
    open: Vec<usize>,
    /// Keyboard highlight: (level, index).
    hl: Option<(usize, usize)>,
    pending: std::collections::HashMap<&'static str, Pending>,
    /// When each pending submenu was first opened while still loading (for [`PENDING_WAIT`]).
    pending_since: std::collections::HashMap<&'static str, Instant>,
    /// Rows held back until their lazy items arrive (`hold_back`): added at the end, after a line, only when something came.
    held: std::collections::HashMap<&'static str, Item>,
    hover_gen: u64,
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
    popup: bool,
    /// Opened without taking the foreground (the hooked Alt+Tab switcher over a full-screen
    /// game): its windows show without activation, and the watches must not treat another
    /// program in front as a reason to put it away.
    passive: bool,
    wins: Wins,
    on_dismiss: Rc<RefCell<Option<Box<dyn FnOnce(&mut App)>>>>,
}

struct Host(Option<HostState>);
impl Global for Host {}

fn host(cx: &App) -> Option<HostState> {
    cx.try_global::<Host>().and_then(|h| h.0.clone())
}

/// Opens `menu` at `pos` (window coordinates), replacing any open menu.
pub fn show(menu: Menu, pos: Point<Pixels>, window: &mut Window, cx: &mut App) -> Entity<MenuView> {
    show_ex(menu, pos, None, false, false, None, 0., false, window, cx)
}

/// Opens a file-list context menu with Explorer-style icons when its theme is enabled.
pub fn show_context(menu: Menu, pos: Point<Pixels>, window: &mut Window, cx: &mut App) -> Entity<MenuView> {
    let explorer_context = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
    show_ex(menu, pos, None, explorer_context, false, None, 0., false, window, cx)
}

/// [`show_context`] with the lazy submenu `hold` held back from the start (see [`MenuView::hold_back`]): taken out before the menu's
/// window is made, so the window does not open with the row's height and then shrink (issue 368).
pub fn show_context_holding(menu: Menu, pos: Point<Pixels>, hold: &'static str, window: &mut Window, cx: &mut App) -> Entity<MenuView> {
    let explorer_context = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
    show_ex(menu, pos, None, explorer_context, false, Some(hold), 0., false, window, cx)
}

/// Opens a file-list context menu with the original app icons.
pub fn show_context_original_icons(menu: Menu, pos: Point<Pixels>, window: &mut Window, cx: &mut App) -> Entity<MenuView> {
    let explorer_context = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
    show_ex(menu, pos, None, explorer_context, true, None, 0., false, window, cx)
}

/// Desktop menus match the Dock's glass in Automatic mode, even when their own window has no glass.
pub fn show_on_glass(menu: Menu, pos: Point<Pixels>, window: &mut Window, cx: &mut App) -> Entity<MenuView> {
    show_ex(menu, pos, Some(crate::settings::glass_available()), false, false, None, 0., false, window, cx)
}

/// [`show_on_glass`] without taking the foreground: while Alt is held, the hooked switcher
/// never activates, so a focused menu would steal the foreground from whatever is behind it.
pub fn show_on_glass_passive(menu: Menu, pos: Point<Pixels>, window: &mut Window, cx: &mut App) -> Entity<MenuView> {
    show_ex(menu, pos, Some(crate::settings::glass_available()), false, false, None, 0., true, window, cx)
}

/// [`show`] at least `width` wide: a menu of long names (Windows Terminal's profiles, "Developer Command Prompt for VS 18") that
/// the usual width would cut short. Its submenus are as wide.
pub fn show_wide(menu: Menu, pos: Point<Pixels>, width: f32, window: &mut Window, cx: &mut App) -> Entity<MenuView> {
    show_ex(menu, pos, None, false, false, None, width, false, window, cx)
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
    let menu = if cx.global::<crate::settings::Settings>().menu.quick_as_rows { quick_into_rows(menu) } else { menu };
    let view = cx.new(|cx| MenuView {
        quick: menu.quick,
        // (rows the settings turn off leave their separators behind: two in a row, or one at an end, issue 4351)
        root: Rc::new(without_stray_separators(menu.items)),
        root_gen: 0,
        pos,
        open: Vec::new(),
        hl: None,
        pending: Default::default(),
        pending_since: Default::default(),
        held: Default::default(),
        hover_gen: 0,
        focus: cx.focus_handle(),
        popup: None,
        surface,
        dark: palette.dark,
        explorer_context,
        windows_icons: explorer_context || cx.global::<crate::settings::Settings>().menu_windows_icons,
        original_icons,
        min_w,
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

    // Acrylic popups (Windows 11); RF_INWINDOW_MENU=1 or a failure falls back to drawing the
    // menu inside the window.
    if !in_window_menus() {
        let anchor = window.bounds().origin + pos;
        let area = window.display(cx).map(|d| d.bounds()).unwrap_or_else(|| window.bounds());
        let display = crate::theme::popup_display(window, cx);
        let wins: Wins = Default::default();
        view.update(cx, |m, _| m.popup = Some(PopupState { anchor, area, display, wins: wins.clone() }));
        cx.set_global(Host(Some(HostState { main, view: view.clone(), restore: restore.clone(), popup: true, passive, wins, on_dismiss: Default::default() })));
        gpui_platform_windows::KEEP_ACTIVE_LOOK.store(true, std::sync::atomic::Ordering::Relaxed);
        if sync_popups(&view, cx) {
            // follow level changes (submenus opening, shell items arriving)
            cx.observe(&view, |view, cx| {
                if host(cx).is_some_and(|h| h.view == view) {
                    sync_popups(&view, cx);
                }
            })
            .detach();
            watch_orphan(view.clone(), cx);
            return view;
        }
        log::warn!("menu: popup window failed, drawing in-window");
        gpui_platform_windows::KEEP_ACTIVE_LOOK.store(false, std::sync::atomic::Ordering::Relaxed);
        view.update(cx, |m, _| m.popup = None);
    }
    cx.set_global(Host(Some(HostState { main, view: view.clone(), restore, popup: false, passive, wins: Default::default(), on_dismiss: Default::default() })));
    if !passive {
        window.focus(&view.read(cx).focus.clone(), cx);
    }
    window.refresh();
    view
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

/// The open in-window menu, if it belongs to `window` (the workspace paints it as its top layer).
pub fn current(window: &Window, cx: &App) -> Option<Entity<MenuView>> {
    let h = host(cx)?;
    (!h.popup && h.main == window.window_handle()).then_some(h.view)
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

fn close_inner(restore_window: bool, window: &mut Window, cx: &mut App) {
    let Some(h) = host(cx) else { return };
    cx.set_global(Host(None));
    if !h.popup {
        if !h.passive {
            if let Some(f) = h.restore {
                window.focus(&f, cx);
            }
        }
        window.refresh();
        return;
    }
    gpui_platform_windows::KEEP_ACTIVE_LOOK.store(false, std::sync::atomic::Ordering::Relaxed);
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
                if let Some(cb) = h.on_dismiss.borrow_mut().take() {
                    cb(cx);
                }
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
    gpui_platform_windows::KEEP_ACTIVE_LOOK.store(false, std::sync::atomic::Ordering::Relaxed);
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
        let rects = m.layout(pp.area, pp.anchor);
        let wanted: Vec<LevelKey> = rects
            .iter()
            .enumerate()
            .map(|(lv, r)| LevelKey { root_gen: m.root_gen, path: m.open[..lv].to_vec(), bounds: *r })
            .collect();
        let have: Vec<(AnyWindowHandle, LevelKey)> = pp.wins.borrow().clone();
        (wanted, have, m.dark, display, m.surface)
    };
    let keep = have.iter().zip(&wanted).take_while(|(h, w)| h.1 == **w).count();
    let mut wins: Vec<(AnyWindowHandle, LevelKey)> = have[..keep].to_vec();
    let passive = host(cx).map(|h| h.passive).unwrap_or(false);
    // open the new ones first (so focus moves to a menu window, never to nothing — a passive
    // menu never takes it, so its first level opens unfocused like a submenu), then drop
    // the stale ones
    for (lv, key) in wanted.iter().enumerate().skip(keep) {
        match open_level(view.clone(), lv, key.bounds, lv == 0 && !passive, dark, display, surface, passive, cx) {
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

#[allow(clippy::too_many_arguments)]
fn open_level(
    view: Entity<MenuView>,
    level: usize,
    bounds: Bounds<Pixels>,
    focus: bool,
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
        window_background: surface.background(!os_corners),
        // GPUI draws a window that is not the active one at 30 frames a second at most (`inactive_frame_interval`, 33 ms), and a
        // submenu's window never is: the keys stay with the first level. Its highlight then came up to 33 ms after the pointer and
        // its glide ran in three or four steps, two rows behind a moving pointer (Discord, 2026-12-10: measured with the pointer of a
        // real hand, the first level drew every 3 ms and the submenu every 33 ms). A menu's window lives only while the menu is open.
        inactive_frame_interval: None,
        ..Default::default()
    };
    let r = cx.open_window_sync(opts, move |w, cx| {
        let hwnd = theme::style_popup(w, cx, dark, liquid);
        if surface == Popup::Card && os_corners {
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
        cx.new(|cx| LevelView::new(view, level, surface, dark, passive, w, cx))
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
        Self { menu, level, surface, passive, focus, glass, _watch: watch, _subs: subs }
    }
}

impl Render for LevelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let level = self.level;
        let vh = f32::from(window.viewport_size().height);
        let panel = self.menu.update(cx, |m, cx| {
            let levels = m.levels();
            levels.get(level).cloned().map(|items| m.render_level(level, &items, &p, Some(vh), cx))
        });
        // the highlight capsule is still gliding: draw again next frame (and only then)
        if self.menu.read(cx).glide_busy(level) {
            window.request_animation_frame();
        }
        self.surface.panel(div(), p.border)
            .size_full()
            .bg(p.popup_fill(self.surface, self.glass.as_ref()))
            .track_focus(&self.focus)
            // (a window of its own, opened without the main window's root: the font chosen in Settings is set here, issue 913)
            .font_family(cx.global::<rf_ui::Theme>().font_family.clone())
            .text_color(p.text)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                this.menu.update(cx, |m, cx| m.on_key(ev, window, cx));
            }))
            .children(panel)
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

fn level_height(items: &[Item], quick: bool, m: &Metrics) -> f32 {
    m.pad_y * 2. + if quick { quick_h(m) } else { 0. } + items.iter().map(|i| i.height(m)).sum::<f32>()
}

/// The height a level's own window is opened at: `level_height` counts the content only, but the opaque panel's `border_1`
/// sits inside that window, so the window needs a pixel more at the top and at the bottom or the border eats into the
/// padding (issue 1877: the last row's highlight 3 px from the bottom border against 5 px at the sides). The glass
/// panels have no border and open at `level_height` itself.
fn popup_height(items: &[Item], quick: bool, m: &Metrics, opaque: bool) -> f32 {
    level_height(items, quick, m) + if opaque { 2. * f32::from(rf_ui::tokens::BORDER) } else { 0. }
}

/// Where the first level of a menu of height `h` stands inside `ay..=bottom` when it is opened at `py`: under the pointer when it
/// fits there and only as far up as the bottom edge makes it go when it does not. Putting its bottom on the pointer instead sent
/// the whole menu a menu height away from the click near the bottom of the screen (issue 2539). A click within `EDGE` of the top
/// edge still hangs from the top edge (issue 1795).
fn menu_y(ay: f32, bottom: f32, py: f32, h: f32) -> f32 {
    py.clamp(ay + EDGE, (bottom - EDGE - h).max(ay + EDGE))
}

/// How much taller than its area a level may be before it scrolls: one pixel.
///
/// WHY (issues 3373 and 3384, 1.3.0-beta.2: "all right-click menus show a scroll bar" on one PC and not on another, at 175% on the
/// first). The area is the popup window's height as Windows made it, and a window is a whole number of device pixels high: at a
/// display scaling above 100% the height asked for loses up to one device pixel, which is 0.57 of ours at 175% and 0.8 at 125%.
/// With the half pixel allowed before, a menu whose height fell on the wrong side of that got a scroll bar for a sliver nobody
/// could scroll. One of ours is never less than one of the device's, so a level that fits its window never scrolls.
const FIT_SLACK: f32 = 1.0;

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
        self.pending_since.remove(key);
        let empty = matches!(&p, Pending::Ready(v) if v.is_empty());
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
        // Nothing came for a submenu that has nothing else to show: its row goes, rather than opening on "No other options"
        // (issue 368: "Show more options" with nothing under it)
        if empty {
            let pos = self.root.iter().position(|it| matches!(it, Item::Sub { items: Sub::Pending { key: k, fallback: None }, click: None, .. } if *k == key));
            if let Some(ix) = pos {
                let mut root: Vec<Item> = self.root.iter().cloned().collect();
                root.remove(ix);
                self.root = Rc::new(without_stray_separators(root));
                self.root_gen += 1;
                self.open.clear();
                self.hl = None;
                self.glides.borrow_mut().clear();
            }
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
        let key = ev.keystroke.key.as_str();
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
                match hit {
                    MnemonicMatch::None => return,
                    MnemonicMatch::Activate(ix) => self.activate_as(lv, ix, true, window, cx),
                    MnemonicMatch::Highlight(ix) => {
                        self.hl = Some((lv, ix));
                        cx.notify();
                    }
                }
            }
        }
        cx.stop_propagation();
    }

    fn render_quick(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let m = liquid::metrics(self.surface.glass());
        let explorer_toolbar = self.explorer_context && self.quick.len() >= 4;
        let mut row = h_flex().h(px(quick_row_h())).px_1().items_center();
        if explorer_toolbar {
            row = row.w_full();
        } else {
            row = row.gap_1();
        }
        for (i, q) in self.quick.iter().enumerate() {
            let run = q.run.clone();
            let tip = q.tip.clone();
            let icon = q.icon;
            let tint = (!self.original_icons && self.windows_icons).then(|| explorer_icon_color(icon, p.dark)).flatten();
            row = row.child(
                div()
                    .id(("mq", i))
                    .when(explorer_toolbar, |d| d.flex_1())
                    .when(!explorer_toolbar, |d| d.w(px(sized(36.))))
                    .h(px(sized(if crate::settings::compact_menus() { 28. } else { 32. })))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .tooltip(move |_, cx| menu_tooltip(tip.clone(), cx))
                    .text_color(if q.enabled { p.text } else { p.text_tertiary })
                    .when(q.enabled, |d| {
                        d.hover(|s| s.bg(p.hover))
                            .active(|s| s.bg(p.pressed))
                            .on_click(cx.listener(move |_, _, window, cx| run_in_main(run.clone(), window, cx)))
                    })
                    .child(if self.original_icons {
                        Icon::new(q.icon).size(icon_size()).into_any_element()
                    } else if self.windows_icons {
                        lucide_menu_icon(icon, true, false, tint)
                    } else {
                        Icon::new(q.icon).size(icon_size()).into_any_element()
                    }),
            );
            if explorer_toolbar && i + 1 < self.quick.len() {
                row = row.child(div().w(px(1.)).h(px(sized(30.))).bg(p.divider));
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
            Item::Action { label, icon, hint, enabled, checked, side, .. } => {
                let enabled = *enabled;
                let side = side_col.then(|| side.as_ref().filter(|_| enabled).map(|s| side_button(level, ix, s, p, cx)));
                let content = if self.surface.glass() {
                    // the tick is in the leading column and the icon keeps its place after it
                    row_content(
                        label.clone(),
                        icon.clone(),
                        hint.clone(),
                        false,
                        enabled,
                        liquid::tick_slot(column, *checked),
                        side,
                        p,
                        self.windows_icons,
                        self.original_icons,
                        cx,
                    )
                } else {
                    row_content(
                        label.clone(),
                        if *checked { MenuIcon::Lucide(L::Check) } else { icon.clone() },
                        hint.clone(),
                        false,
                        enabled,
                        liquid::TickSlot::None,
                        side,
                        p,
                        self.windows_icons,
                        self.original_icons,
                        cx,
                    )
                };
                div()
                    .id(("mr", level * 1000 + ix))
                    .h(px(m.row_h))
                    .flex_shrink_0()
                    // (the liquid highlight is the capsule behind the rows, not a fill of the row)
                    .when(!self.surface.glass(), |d| d.rounded(px(4.)).when(highlighted && enabled, |d| d.bg(p.hover)).when(enabled, |d| d.active(|s| s.bg(p.pressed))))
                    .on_hover(cx.listener(move |m, on: &bool, _, cx| {
                        if *on {
                            m.hover_row(level, ix, false, cx)
                        }
                    }))
                    .when(enabled, |d| d.on_click(cx.listener(move |m, _, window, cx| m.activate(level, ix, window, cx))))
                    .child(content)
                    .into_any_element()
            }
            Item::Pair { left, right } => {
                let half = |k: usize, h: &Half, cx: &mut Context<Self>| {
                    let run = h.run.clone();
                    h_flex()
                        .id(("mr-half", (level * 1000 + ix) * 2 + k))
                        .flex_1()
                        .min_w_0()
                        .h(px(if m.hl_h > 0.0 { m.hl_h } else { m.row_h - 4.0 }))
                        .px_2()
                        .map(|d| if crate::settings::compact_menus() { d.gap_2() } else { d.gap_3() })
                        .items_center()
                        .rounded(px(if self.surface.glass() { m.hl_h / 2.0 } else { 4.0 }))
                        .hover(|d| d.bg(p.hover))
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
            Item::Sub { label, icon, hint, .. } => div()
                .id(("mr", level * 1000 + ix))
                .h(px(m.row_h))
                .flex_shrink_0()
                .when(!self.surface.glass(), |d| d.rounded(px(4.)).when(highlighted, |d| d.bg(p.hover)))
                .on_hover(cx.listener(move |m, on: &bool, _, cx| {
                    if *on {
                        m.hover_row(level, ix, true, cx)
                    }
                }))
                .on_click(cx.listener(move |m, _, window, cx| m.activate(level, ix, window, cx)))
                .child(row_content(
                    label.clone(),
                    icon.clone(),
                    hint.clone(),
                    true,
                    true,
                    liquid::tick_slot(column, false),
                    side_col.then_some(None),
                    p,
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
    Item::Action { label: text.to_string().into(), icon: MenuIcon::None, hint: None, mnemonic: None, enabled: false, checked: false, run: Rc::new(|_, _| {}), side: None }
}

/// Every side button as a row of its own, right under its row (Settings › General › "Variants as buttons beside their command" off), in
/// submenus too.
fn expand_sides(items: Vec<Item>) -> Vec<Item> {
    let mut out = Vec::with_capacity(items.len() + 2);
    for item in items {
        match item {
            Item::Action { label, icon, hint, mnemonic, enabled, checked, run, side: Some(s) } => {
                out.push(Item::Action { label, icon, hint, mnemonic, enabled, checked, run, side: None });
                out.push(Item::Action { label: s.tip, icon: MenuIcon::Lucide(s.icon), hint: s.keys, mnemonic: None, enabled, checked: false, run: s.run, side: None });
            }
            // (a pair row's halves are rows of their own too: the right one first, as they stood before)
            Item::Pair { left, right } => {
                out.push(Item::Action { label: right.label, icon: MenuIcon::Lucide(right.icon), hint: None, mnemonic: None, enabled: true, checked: false, run: right.run, side: None });
                out.push(Item::Action { label: left.label, icon: MenuIcon::Lucide(left.icon), hint: None, mnemonic: None, enabled: true, checked: false, run: left.run, side: None });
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
    div()
        .id(("menu-side", id))
        .relative()
        .size(px(22.))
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

/// `side`: `None` when the level has no side column, `Some(None)` for a row of such a level without a button of its own.
#[allow(clippy::too_many_arguments)]
fn row_content(
    label: SharedString,
    icon: MenuIcon,
    hint: Option<SharedString>,
    sub: bool,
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
        .when(sub, |d| d.child(Icon::new(L::ChevronRight).size(px(sized(12.))).text_color(p.text_secondary)))
        .into_any_element()
}

/// A tooltip in a menu: with compact menus its text is the menu's 12 px, not the tooltips' usual 14. It folds inside the panel: a menu's
/// window is the menu and nothing more, so a tip wider than the menu was cut off at the window's edge (issue 1878).
fn menu_tooltip(tip: SharedString, cx: &mut App) -> AnyView {
    rf_ui::tooltip::menu(tip, px(menu_w()), crate::settings::compact_menus(), cx)
}

fn lucide_menu_icon(icon: L, explorer_context: bool, original_icons: bool, tint: Option<Hsla>) -> AnyElement {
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
    /// The width of every level: the usual one, or more for a menu opened with [`show_wide`].
    fn width(&self) -> f32 {
        menu_w().max(self.min_w)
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
            let wanted = popup_height(items, quick, &m, bordered);
            let h = wanted.min(max_h);
            // (remembered for `render_level`: a level that was given its whole height is never one that scrolls)
            {
                let mut fits = self.fits.borrow_mut();
                if fits.len() <= lv {
                    fits.resize(lv + 1, false);
                }
                fits[lv] = wanted <= max_h;
            }
            let (x, y) = match out.last() {
                None => {
                    let (px_, py_) = (f32::from(anchor.x), f32::from(anchor.y));
                    let mut x = if px_ + self.width() > right - EDGE { px_ - self.width() } else { px_ };
                    x = x.clamp(ax + EDGE, (right - EDGE - self.width()).max(ax + EDGE));
                    let y = menu_y(ay, bottom, py_, h);
                    (x, y)
                }
                Some(prev) => {
                    let (px0, py0) = (f32::from(prev.origin.x), f32::from(prev.origin.y));
                    let parent = &levels[lv - 1];
                    let ix = self.open[lv - 1];
                    let parent_quick = lv == 1 && !self.quick.is_empty();
                    // (a parent that scrolls: where the row is now; the offset is 0 or below)
                    let scrolled = f32::from(self.scroll_of(lv - 1).offset().y);
                    let row_y = py0 + m.pad_y + if parent_quick { quick_h(&m) } else { 0. } + parent[..ix].iter().map(|i| i.height(&m)).sum::<f32>() + scrolled;
                    let mut x = px0 + self.width() - 2.;
                    if x + self.width() > right - EDGE {
                        x = px0 - self.width() + 2.;
                    }
                    x = x.max(ax + EDGE);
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
            out.push(Bounds::new(point(px(x), px(y)), size(px(self.width()), px(h))));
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
        let full = level_height(items, quick, &m);
        // `max_h` is the window's height on the popup path, borders included (see `popup_height`): a level that exactly
        // fills its area is not more than the content, so it must not scroll (issue 1877)
        let bordered = self.bordered() && self.popup.is_some() && std::env::var_os("RF_INWINDOW_MENU").is_none();
        let cap = max_h.map(|mh| mh - if bordered { 2. } else { 0. });
        let scroll = level_scrolls(full, cap, self.fits.borrow().get(lv).copied());
        let list_max = cap.unwrap_or(full) - 2. * m.pad_y - if quick { quick_h(&m) } else { 0. };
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
                list = list.child(liquid::highlight_capsule(top, &m, p.dark));
            }
        }
        for (ix, item) in items.iter().enumerate() {
            list = list.child(self.render_row(lv, ix, item, column, side_col, p, cx));
        }
        // a level taller than the screen scrolls, and shows that it does (issue 175: "the context menu often gets cut off")
        let body: AnyElement = if scroll {
            div()
                .relative()
                .child(list)
                .child(Scrollbar::vertical(("menu-scrollbar", lv), &handle, ScrollbarMode::Always))
                .into_any_element()
        } else {
            list.into_any_element()
        };
        v_flex()
            .w_full()
            .px(px(m.pad_x))
            .py(px(m.pad_y))
            .when(quick, |d| d.child(self.render_quick(p, cx)))
            .child(body)
            .into_any_element()
    }
}

impl Render for MenuView {
    /// The in-window fallback (popup mode renders through `LevelView`s instead).
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let vp = window.viewport_size();
        let area = Bounds::new(point(px(0.), px(0.)), vp);
        let levels = self.levels();
        let rects = self.layout(area, self.pos);
        let mut panels: Vec<AnyElement> = Vec::new();
        for (lv, (items, r)) in levels.iter().zip(&rects).enumerate() {
            let (x, y) = (f32::from(r.origin.x), f32::from(r.origin.y));
            let content = self.render_level(lv, items, &p, Some(f32::from(r.size.height)), cx);
            panels.push(
                Popup::Card.panel(div(), p.border)
                    .id(("menu", lv))
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(self.width()))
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
        (it.next().is_none() && ch.is_alphanumeric()).then(|| ch.to_lowercase().next()).flatten()
    };
    let first = key_char.and_then(single);
    let second = single(key).filter(|c| Some(*c) != first);
    match (first, second) {
        (Some(a), b) => [Some(a), b],
        (None, Some(b)) => [Some(b), None],
        (None, None) => [None, None],
    }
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
    use super::{AfterClose, Capsule, Item, Menu, MenuIcon, Quick, quick_into_rows, split_tip, MnemonicMatch, after_close, capsule_target, expand_sides, level_height, level_scrolls, menu_put_away, mnemonic_candidates, mnemonic_match, popup_height, should_reactivate_menu_owner, without_stray_separators};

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

    #[test]
    fn the_classic_menu_keeps_its_measures() {
        let m = metrics(false);
        // 4 px above and below, 32 px rows, 9 px separators: what the menu always was
        assert_eq!(level_height(&rows(5, 2), false, &m), 8.0 + 5.0 * 32.0 + 2.0 * 9.0);
        // the quick row of icon buttons sits on top (44 px row + 1 px divider + 4 px bottom separator gap)
        assert_eq!(level_height(&rows(1, 0), true, &m), 8.0 + 49.0 + 32.0);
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
        assert_eq!(level_height(&rows(5, 2), false, &m), 12.0 + 5.0 * 34.0 + 2.0 * 9.0);
        assert_eq!(Item::Separator.height(&m), 9.0);
        assert_eq!(rows(1, 0)[0].height(&m), 34.0);
    }

    /// Issue 1877: the opaque panel's `border_1` sits inside its popup window, so a window opened at `level_height`
    /// had its bottom (and top) padding eaten by the border: the last row's highlight stood 3 px from the bottom
    /// border against 5 px at the sides. The bordered popup needs the content height plus the two border pixels;
    /// the borderless glass panels and (outside `popup_height`) the content itself keep `level_height`.
    #[test]
    fn a_bordered_popup_opens_two_pixels_taller_than_its_content() {
        for liquid in [false, true] {
            let m = metrics(liquid);
            assert_eq!(popup_height(&rows(5, 2), false, &m, true), level_height(&rows(5, 2), false, &m) + 2.0);
            assert_eq!(popup_height(&rows(5, 2), false, &m, false), level_height(&rows(5, 2), false, &m));
            assert_eq!(popup_height(&rows(1, 0), true, &m, true), level_height(&rows(1, 0), true, &m) + 2.0);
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

    #[test]
    fn mnemonic_candidates_handle_ime_alt_and_ignore_ctrl() {
        assert_eq!(mnemonic_candidates("g", Some("g"), false, false), [Some('g'), None]);
        assert_eq!(mnemonic_candidates("g", Some("ㅎ"), false, false), [Some('ㅎ'), Some('g')]);
        assert_eq!(mnemonic_candidates("7", Some("7"), false, false), [Some('7'), None]);
        assert_eq!(mnemonic_candidates("g", None, false, false), [Some('g'), None]);
        assert_eq!(mnemonic_candidates("g", Some("g"), true, false), [None, None]);
        assert_eq!(mnemonic_candidates("g", Some("g"), false, true), [None, None]);
        assert_eq!(mnemonic_candidates("enter", None, false, false), [None, None]);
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

    #[test]
    fn quick_bar_height_includes_separator_bottom_gap() {
        let m = super::liquid::metrics(false);
        assert_eq!(super::quick_sep_bottom(&m), (m.sep_h - 1.) / 2.);
        assert_eq!(super::quick_h(&m), super::quick_row_h() + 1. + (m.sep_h - 1.) / 2.);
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
}
