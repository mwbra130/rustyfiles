//! The Start button's own menu: what a right click on the logo offers.
//!
//! A right click on our Start button gave nothing, where Windows' gives its list of system tools ("Win+X"), and
//! ours should be at least that. So it is that list and a little more: the tools Windows' own menu has (installed apps, power
//! options, system, Device Manager, network connections, Disk Management, Computer Management, Event Viewer, Terminal, Task
//! Manager, Settings, Run), plus Services, the Control Panel and rustyfiles' own settings and file manager, and the power menu.
//!
//! THE WINDOW (issue 156): the menu lives in a pop-up window of its own above the left island (`popup_win`), like the dock's
//! app and island menus, instead of opening the Start panel behind it. It works both when rustyfiles' own Start panel is on
//! and when it is off. It is placed as that panel is, lined up with the island's left edge (`place_rect`).

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rf_win::apps::App as AppEntry;
use rf_win::dock::layout::{DockEdge, Rect};
use rf_win::dock::panel::{self as geo, CloseCause};
use rf_win::dock::power::{self, Action as PowerAction, Menu as PowerMenu, Step as PowerStep};
use rf_win::dock::startapps;
use rf_win::dock::startpage::room_above;

use super::backdrop::IslandGlass;
use super::host::{self, Kind, MonId};
use super::popup_win;
use super::start::{power_icon, power_label};
use crate::glass_watch::{self, PopupGlass};
use crate::t;
use crate::theme;

const MIN_WIDTH: f32 = 236.0;
const CONFIRM_WIDTH: f32 = 260.0;
const CONFIRM_HEIGHT: f32 = 132.0;
const ROW_H: f32 = 32.0;
const PAD: f32 = 6.0;
/// How often an open menu looks at the foreground and the mouse (the same as the dock's other menus).
const WATCH_EVERY: Duration = Duration::from_millis(50);

/// What a row does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// A page of Windows' Settings, or another URI the shell opens.
    Uri(&'static str),
    /// A tool the shell starts by its file name (a console, a Control Panel file, a program on the search path).
    Open(&'static str),
    /// Windows Terminal with administrator rights (Windows shows its consent prompt: the user asked with this click).
    TerminalAdmin,
    TaskManager,
    /// rustyfiles' own Settings window.
    OwnSettings,
    /// A rustyfiles window.
    Files,
    /// The power submenu (lock, sleep, sign out, restart, shut down).
    Power,
}

#[derive(Clone, Copy, Debug)]
pub struct Row {
    pub label: &'static str,
    pub icon: L,
    pub act: Act,
    /// Rows of one group stand together; a hairline separates the groups.
    pub group: u8,
}

/// The menu, top to bottom.
pub fn rows() -> Vec<Row> {
    let r = |label, icon, act, group| Row { label, icon, act, group };
    vec![
        r(t!("Yüklü uygulamalar"), L::AppWindow, Act::Uri("ms-settings:appsfeatures"), 0),
        r(t!("Güç seçenekleri"), L::Zap, Act::Uri("ms-settings:powersleep"), 0),
        r(t!("Sistem"), L::Monitor, Act::Uri("ms-settings:about"), 0),
        r(t!("Aygıt Yöneticisi"), L::Cpu, Act::Open("devmgmt.msc"), 0),
        r(t!("Ağ bağlantıları"), L::Network, Act::Open("ncpa.cpl"), 0),
        r(t!("Disk Yönetimi"), L::HardDrive, Act::Open("diskmgmt.msc"), 0),
        r(t!("Bilgisayar Yönetimi"), L::Server, Act::Open("compmgmt.msc"), 0),
        r(t!("Olay Görüntüleyicisi"), L::ScrollText, Act::Open("eventvwr.msc"), 0),
        r(t!("Hizmetler"), L::Cog, Act::Open("services.msc"), 0),
        r(t!("Terminal"), L::Terminal, Act::Open("wt.exe"), 1),
        r(t!("Terminal (Yönetici)"), L::ShieldCheck, Act::TerminalAdmin, 1),
        r(t!("Görev Yöneticisi"), L::Activity, Act::TaskManager, 1),
        r(t!("Denetim Masası"), L::SlidersHorizontal, Act::Open("control.exe"), 1),
        r(t!("Windows Ayarları"), L::Settings, Act::Uri("ms-settings:"), 1),
        r(t!("rustyfiles ayarları"), L::Settings2, Act::OwnSettings, 1),
        r(t!("Dosya yöneticisi"), L::Folder, Act::Files, 2),
        // (the shell's own Run dialog)
        r(t!("Çalıştır"), L::Play, Act::Open("shell:::{2559a1f3-21d7-11d4-bdaf-00c04f60b9f0}"), 2),
        r(t!("Güç"), L::Power, Act::Power, 3),
    ]
}

/// The row Windows' own Win+X menu reaches with this letter (its English access keys, which people type blind: Win+X, U, U shuts
/// the PC down). The rows Windows has no letter for (Services, the Control Panel, rustyfiles' own) have none here either.
fn letter_act(key: &str) -> Option<Act> {
    Some(match key {
        "f" => Act::Uri("ms-settings:appsfeatures"),
        "o" => Act::Uri("ms-settings:powersleep"),
        "y" => Act::Uri("ms-settings:about"),
        "m" => Act::Open("devmgmt.msc"),
        "w" => Act::Open("ncpa.cpl"),
        "k" => Act::Open("diskmgmt.msc"),
        "g" => Act::Open("compmgmt.msc"),
        "v" => Act::Open("eventvwr.msc"),
        "i" => Act::Open("wt.exe"),
        "a" => Act::TerminalAdmin,
        "t" => Act::TaskManager,
        "n" => Act::Uri("ms-settings:"),
        "e" => Act::Files,
        "r" => Act::Open("shell:::{2559a1f3-21d7-11d4-bdaf-00c04f60b9f0}"),
        "u" => Act::Power,
        _ => return None,
    })
}

/// The power action of the letter in Windows' "Shut down or sign out" submenu.
fn letter_power(key: &str) -> Option<PowerAction> {
    Some(match key {
        "i" => PowerAction::SignOut,
        "s" => PowerAction::Sleep,
        "h" => PowerAction::Hibernate,
        "u" => PowerAction::Shutdown,
        "r" => PowerAction::Restart,
        _ => return None,
    })
}

/// The menu's height for these rows: the rows, a hairline with its room between two groups, and the padding.
pub fn height(rows: &[Row], row_h: f32) -> f32 {
    let groups = rows.windows(2).filter(|w| w[0].group != w[1].group).count();
    rows.len() as f32 * row_h + groups as f32 * SEPARATOR_H + 2.0 * PAD
}

/// Room added to the window over its rows: the glass panel's 1 px border on each side and a pixel lost to rounding at a display scale
/// such as 125%. Sized exactly to the rows, the list was a few pixels short and showed a scroll bar although every row fit (2026-12-14).
const FIT_SLACK: f32 = 3.0;

/// A hairline between two groups and the room around it.
pub const SEPARATOR_H: f32 = 9.0;

/// Steps an index by `by` within `count` items, wrapping around.
fn step_index(now: usize, by: i32, count: usize) -> usize {
    if count == 0 {
        return 0;
    }
    (now as i32 + by).rem_euclid(count as i32) as usize
}

/// The child index in the scrollable column for `row_ix` (each group boundary adds a separator child before it).
fn scroll_child_index(rows: &[Row], row_ix: usize) -> usize {
    let seps = rows[..=row_ix.min(rows.len().saturating_sub(1))]
        .windows(2)
        .filter(|w| w[0].group != w[1].group)
        .count();
    row_ix + seps
}

// ---------------------------------------------------------------- opening and closing

#[derive(Clone, Copy, Debug, PartialEq)]
struct Basis {
    scale: f32,
    work: Rect,
    /// The left island's glass at rest (device px), as a panel is placed by it.
    glass: Rect,
    edge: DockEdge,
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
    basis: Option<Basis>,
    mon: Option<MonId>,
    previous: isize,
    opened_at: Option<Instant>,
    been_front: bool,
    mouse_was_down: bool,
    watcher: Option<Task<()>>,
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

/// Opens the Start button's right-click menu above the left island (issue 156). Safe from a click handler.
pub fn open(mon: MonId, glass: Rc<RefCell<IslandGlass>>, cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.update(|cx| open_now(mon, glass, cx));
    })
    .detach();
}

fn basis_of(mon: MonId, cx: &App) -> Option<Basis> {
    let (scale, work) = host::monitor_work(cx)?;
    let glass = host::visible_glass_rect_on(mon, Kind::Left, cx)?;
    Some(Basis { scale, work, glass, edge: host::dock_edge(cx) })
}

/// The height the menu may have (logical px): the room above the island, or beside a vertical dock the work area's height (what
/// `place_rect` shortens a taller menu to).
fn room_of(basis: Basis) -> f32 {
    match basis.edge {
        DockEdge::Bottom => room_above(basis.glass.top, basis.work.top, basis.scale, geo::GAP),
        DockEdge::Right => basis.work.height() as f32 / basis.scale.max(0.01),
    }
}

/// Where the menu goes (device px): where the Start panel the same button opens goes, above the left island and lined up with its
/// left edge (beside a vertical dock, with its top edge). Centred on the logo, it was pushed against the monitor's edge: the logo is
/// nearer to that edge than half the menu's width.
fn place_rect(basis: Basis, size: (f32, f32)) -> Rect {
    geo::place_on_edge(basis.glass, size, basis.scale, geo::Side::Left, basis.work, basis.edge)
}

fn on_window_close(cx: &mut App) {
    close(CloseCause::WindowClose, cx);
}

fn open_now(mon: MonId, glass: Rc<RefCell<IslandGlass>>, cx: &mut App) {
    if host::is_fullscreen(cx) {
        return;
    }
    // Capture what had foreground before closing any open dock panel so Escape returns to the user's window.
    let front = rf_win::dock::foreground_root();
    let previous_candidate = if super::panel::is_panel_window(front, cx) {
        super::panel::previous_window(cx).unwrap_or(0)
    } else if host::is_island_window(front, cx) {
        0
    } else {
        front
    };
    super::panel::close(CloseCause::Chosen, cx);
    super::island_menu::close(CloseCause::ForegroundLost, cx);
    super::app_menu::close(CloseCause::ForegroundLost, cx);

    host::set_active(mon, cx);
    let Some(basis) = basis_of(mon, cx) else { return };
    let made = cx.try_global::<MenuHost>().and_then(|h| h.made.as_ref().map(|m| (m.handle, m.hwnd)));
    let (handle, hwnd) = match made {
        Some(m) => m,
        None => {
            let Some((_, _, near)) = popup_win::anchor_basis(cx) else { return };
            let display = cx.primary_display().map(|d| d.id());
            let isl = glass.clone();
            let Some(handle) = popup_win::open_hidden((MIN_WIDTH, 300.0), display, near, basis.scale, on_window_close, move |window, cx| MenuView::new(isl, window, cx), cx) else {
                log::warn!("dock: cannot make the Start menu's pop-up window");
                return;
            };
            let Some(hwnd) = handle.update(cx, |_, window, _| crate::look::window::hwnd_of(window)).ok().filter(|h| *h != 0) else { return };
            host_g(cx).made = Some(Made { handle, hwnd, window: handle.window_id() });
            (handle, hwnd)
        }
    };
    let dark = glass.borrow().dark();
    let serial = {
        let was_open = cx.try_global::<MenuHost>().is_some_and(|h| h.open);
        let p = host_g(cx);
        p.serial += 1;
        if !was_open && p.made.as_ref().is_none_or(|m| m.hwnd != previous_candidate) {
            p.previous = previous_candidate;
        }
        p.open = true;
        p.opened_at = Some(Instant::now());
        p.been_front = false;
        p.mouse_was_down = geo::any_button_down();
        p.basis = Some(basis);
        p.mon = Some(mon);
        p.serial
    };
    let room = room_of(basis);
    let max_w = (basis.work.width() as f32 / basis.scale.max(0.01) - 16.0).max(MIN_WIDTH);
    let size = handle
        .update(cx, |v, window, cx| {
            v.on_open(glass.clone(), cx);
            v.desired_size(room, max_w, window)
        })
        .unwrap_or((MIN_WIDTH, 300.0));
    let rect = place_rect(basis, size);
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

fn reposition_to(size: (f32, f32), cx: &mut App) {
    let Some(h) = cx.try_global::<MenuHost>() else { return };
    let (Some(made), true, Some(basis)) = (h.made.as_ref(), h.open, h.basis) else { return };
    let hwnd = made.hwnd;
    let rect = place_rect(basis, size);
    if cx.global::<MenuHost>().rect == rect {
        return;
    }
    cx.global_mut::<MenuHost>().rect = rect;
    cx.spawn(async move |_| {
        geo::show_at(hwnd, rect);
    })
    .detach();
}

fn watch_once(serial: u64, cx: &mut App) -> bool {
    let Some(h) = cx.try_global::<MenuHost>() else { return false };
    let (Some(made), true) = (h.made.as_ref(), h.open && h.serial == serial) else { return false };
    let hwnd = made.hwnd;
    let (rect, opened_at, been_front, was_down, then, mon) = (h.rect, h.opened_at, h.been_front, h.mouse_was_down, h.basis, h.mon);
    if host::is_fullscreen(cx) {
        close(CloseCause::FullScreen, cx);
        return false;
    }
    if then.is_some() && mon.and_then(|m| basis_of(m, cx)) != then {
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
    let (hwnd, handle, previous) = (made.hwnd, made.handle, h.previous);
    let animate = crate::settings::animations();
    {
        let h = cx.global_mut::<MenuHost>();
        h.open = false;
        h.serial += 1;
        h.watcher = None;
    }
    let _ = handle.update(cx, |v, _, cx| v.on_close(cx));
    let restore = cause.restores_foreground();
    cx.spawn(async move |cx| {
        if animate {
            cx.background_executor().timer(Duration::from_millis(u64::from(geo::ANIM_MS) + 20)).await;
        }
        if cx.update(|cx| is_open(cx)) {
            return;
        }
        let fg = rf_win::dock::foreground_root();
        geo::hide(hwnd);
        cx.update(|cx| {
            let _ = handle.update(cx, |v, _, cx| v.on_hidden(cx));
        });
        if restore && let Some(target) = geo::restore_to(previous, fg, hwnd, geo::exists(previous)) {
            geo::give_back(target);
        }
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
    scroll: ScrollHandle,
    rows: Vec<Row>,
    hot: usize,
    power: PowerMenu,
    power_items: Vec<PowerAction>,
    power_hi: usize,
    power_since: Option<Instant>,
    confirm_yes: bool,
    _grace: Option<Task<()>>,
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
            scroll: ScrollHandle::new(),
            rows: rows(),
            hot: 0,
            power: PowerMenu::Closed,
            power_items: Vec::new(),
            power_hi: 0,
            power_since: None,
            confirm_yes: false,
            _grace: None,
        }
    }

    fn on_open(&mut self, island: Rc<RefCell<IslandGlass>>, cx: &mut Context<Self>) {
        self.island = island;
        self.rows = rows();
        self.hot = 0;
        self.power = PowerMenu::Closed;
        self.power_items.clear();
        self.power_hi = 0;
        self.power_since = None;
        self.confirm_yes = false;
        self._grace = None;
        self.shown = true;
        self.closing = false;
        self.anim = Some((Instant::now(), true));
        self.scroll.scroll_to_item(0);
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
        self._grace = None;
        cx.notify();
    }

    fn on_hidden(&mut self, cx: &mut Context<Self>) {
        self.shown = false;
        self.closing = false;
        self.anim = None;
        self.popup = None;
        self._watch = None;
        self.power = PowerMenu::Closed;
        self.power_since = None;
        self._grace = None;
        cx.notify();
    }

    fn live(&self) -> bool {
        self.shown && !self.closing
    }

    fn fit_w(labels: &[&str], at_least: f32, max_w: f32, window: &Window) -> f32 {
        let mut style = window.text_style();
        style.font_size = px(13.).into();
        let row_px = px(13.);
        let widest = labels
            .iter()
            .map(|l| f32::from(window.text_system().layout_line(*l, row_px, &[style.to_run(l.len())], None).width))
            .fold(0.0f32, f32::max);
        // column padding + row padding + icon + gap + slack
        (widest + 2.0 * PAD + 2.0 * 10.0 + 18.0 + 10.0 + 4.0).max(at_least).min(max_w.max(at_least))
    }

    fn desired_size(&self, room: f32, max_w: f32, window: &Window) -> (f32, f32) {
        match self.power {
            PowerMenu::Closed => {
                let labels: Vec<&str> = self.rows.iter().map(|r| r.label).collect();
                let w = Self::fit_w(&labels, MIN_WIDTH, max_w, window);
                let h = (height(&self.rows, ROW_H) + FIT_SLACK).min(room.max(ROW_H * 3.0));
                (w, h)
            }
            PowerMenu::Open => {
                let mut labels = vec![t!("Geri")];
                labels.extend(self.power_items.iter().map(|&a| power_label(a)));
                let w = Self::fit_w(&labels, MIN_WIDTH, max_w, window);
                let h = ((1 + self.power_items.len()) as f32 * ROW_H + SEPARATOR_H + 2.0 * PAD + FIT_SLACK).min(room.max(ROW_H * 3.0));
                (w, h)
            }
            PowerMenu::Confirming(action) => {
                let w = Self::fit_w(&[power_label(action), t!("Emin misiniz?")], CONFIRM_WIDTH, max_w, window);
                (w, CONFIRM_HEIGHT.min(room.max(CONFIRM_HEIGHT)))
            }
        }
    }

    fn set_power(&mut self, menu: PowerMenu, window: &Window, cx: &mut Context<Self>) {
        let before = self.power;
        self.power = menu;
        if matches!(menu, PowerMenu::Confirming(_)) {
            if before != menu {
                self.power_since = Some(Instant::now());
                self.confirm_yes = false;
                self._grace = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_millis(power::CONFIRM_GRACE_MS + 20)).await;
                    let _ = this.update(cx, |_, cx| cx.notify());
                }));
            }
        } else {
            self.power_since = None;
            self._grace = None;
        }
        if let Some(basis) = cx.try_global::<MenuHost>().and_then(|h| h.basis) {
            let room = room_of(basis);
            let max_w = (basis.work.width() as f32 / basis.scale.max(0.01) - 16.0).max(MIN_WIDTH);
            let size = self.desired_size(room, max_w, window);
            cx.defer(move |cx| reposition_to(size, cx));
        }
        cx.notify();
    }

    fn yes_counts(&self) -> bool {
        self.power_since.is_some_and(|t| power::yes_counts(t.elapsed().as_millis() as u64))
    }

    fn open_in_shell(path: PathBuf) {
        rf_win::look::win::allow_any_foreground();
        std::thread::spawn(move || {
            if rf_win::sta::call(Duration::from_secs(15), move || rf_win::openrules::open(&path)).and_then(Result::ok).is_none() {
                log::warn!("dock: a system tool could not be opened");
            }
        });
    }

    fn finish_chosen(&mut self, cx: &mut Context<Self>) {
        self.closing = true;
        cx.defer(|cx| close(CloseCause::Chosen, cx));
        cx.notify();
    }

    fn choose_main(&mut self, act: Act, window: &Window, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        match act {
            Act::Uri(uri) => {
                super::panel_parts::open_uri(uri);
                self.finish_chosen(cx);
            }
            Act::Open(file) => {
                Self::open_in_shell(PathBuf::from(file));
                self.finish_chosen(cx);
            }
            Act::TerminalAdmin => {
                rf_win::look::win::allow_any_foreground();
                let app = AppEntry { name: "Terminal".to_string(), id: "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App".to_string() };
                cx.background_spawn(async move {
                    if let Err(e) = startapps::launch_as_admin(&app) {
                        log::warn!("dock: Terminal (admin) could not be started: {e:#}");
                    }
                })
                .detach();
                self.finish_chosen(cx);
            }
            Act::TaskManager => {
                super::actions::open_task_manager();
                self.finish_chosen(cx);
            }
            Act::OwnSettings => {
                rf_win::look::win::allow_any_foreground();
                super::actions::run_rustyfiles(super::actions::settings_args());
                self.finish_chosen(cx);
            }
            Act::Files => {
                rf_win::look::win::allow_any_foreground();
                super::actions::run_rustyfiles(Vec::new());
                self.finish_chosen(cx);
            }
            Act::Power => {
                self.power_items = power::items(power::hibernate_offered());
                self.power_hi = 1;
                self.set_power(PowerMenu::Open, window, cx);
            }
        }
    }

    fn choose_power(&mut self, action: PowerAction, window: &Window, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        let (menu, step) = self.power.choose(action, super::skip_power_confirmation(cx));
        self.set_power(menu, window, cx);
        self.run_power(step, cx);
    }

    fn answer_power(&mut self, yes: bool, window: &Window, cx: &mut Context<Self>) {
        if !self.live() || (yes && !self.yes_counts()) {
            return;
        }
        let (menu, step) = self.power.answer(yes);
        self.set_power(menu, window, cx);
        self.run_power(step, cx);
    }

    fn run_power(&mut self, step: PowerStep, cx: &mut Context<Self>) {
        if let PowerStep::Run(action) = step {
            rf_win::look::win::allow_any_foreground();
            cx.background_spawn(async move {
                if let Err(e) = power::perform(action) {
                    log::warn!("dock: power action failed: {e:#}");
                }
            })
            .detach();
            self.finish_chosen(cx);
        }
    }

    /// A letter typed in the menu, as in Windows' Win+X menu: a row's access key chooses that row, and in the power submenu an
    /// action's key chooses that action (its confirmation, when that is on, still asks).
    fn letter(&mut self, key: &str, window: &Window, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        match self.power {
            PowerMenu::Closed => {
                if let Some(act) = letter_act(key).filter(|a| self.rows.iter().any(|r| r.act == *a)) {
                    self.choose_main(act, window, cx);
                }
            }
            PowerMenu::Open => {
                if let Some(action) = letter_power(key).filter(|a| self.power_items.contains(a)) {
                    self.choose_power(action, window, cx);
                }
            }
            PowerMenu::Confirming(_) => {}
        }
    }

    fn key(&mut self, key: &str, shift: bool, window: &Window, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        match self.power {
            PowerMenu::Closed => {
                let n = self.rows.len();
                match key {
                    "escape" => {
                        self.closing = true;
                        cx.defer(|cx| close(CloseCause::Escape, cx));
                        cx.notify();
                    }
                    "enter" | "space" => {
                        if let Some(row) = self.rows.get(self.hot) {
                            self.choose_main(row.act, window, cx);
                        }
                    }
                    "down" => {
                        self.hot = step_index(self.hot, 1, n);
                        self.scroll.scroll_to_item(scroll_child_index(&self.rows, self.hot));
                        cx.notify();
                    }
                    "up" => {
                        self.hot = step_index(self.hot, -1, n);
                        self.scroll.scroll_to_item(scroll_child_index(&self.rows, self.hot));
                        cx.notify();
                    }
                    "tab" => {
                        self.hot = step_index(self.hot, if shift { -1 } else { 1 }, n);
                        self.scroll.scroll_to_item(scroll_child_index(&self.rows, self.hot));
                        cx.notify();
                    }
                    "home" => {
                        self.hot = 0;
                        self.scroll.scroll_to_item(0);
                        cx.notify();
                    }
                    "end" => {
                        self.hot = n.saturating_sub(1);
                        self.scroll.scroll_to_item(scroll_child_index(&self.rows, self.hot));
                        cx.notify();
                    }
                    _ => {}
                }
            }
            PowerMenu::Open => {
                // index 0 is the "Back" row; 1..=len are the power actions
                let total = 1 + self.power_items.len();
                match key {
                    "escape" | "left" | "backspace" => self.set_power(PowerMenu::Closed, window, cx),
                    "down" => {
                        self.power_hi = step_index(self.power_hi, 1, total);
                        cx.notify();
                    }
                    "up" => {
                        self.power_hi = step_index(self.power_hi, -1, total);
                        cx.notify();
                    }
                    "tab" => {
                        self.power_hi = step_index(self.power_hi, if shift { -1 } else { 1 }, total);
                        cx.notify();
                    }
                    "home" => {
                        self.power_hi = 0;
                        cx.notify();
                    }
                    "end" => {
                        self.power_hi = total - 1;
                        cx.notify();
                    }
                    "enter" | "space" => {
                        if self.power_hi == 0 {
                            self.set_power(PowerMenu::Closed, window, cx);
                        } else if let Some(&action) = self.power_items.get(self.power_hi - 1) {
                            self.choose_power(action, window, cx);
                        }
                    }
                    _ => {}
                }
            }
            PowerMenu::Confirming(_) => match key {
                "escape" => self.set_power(PowerMenu::Open, window, cx),
                "left" | "right" | "up" | "down" | "tab" => {
                    self.confirm_yes = !self.confirm_yes;
                    cx.notify();
                }
                "enter" | "space" => self.answer_power(self.confirm_yes, window, cx),
                _ => {}
            },
        }
    }
}

impl Render for MenuView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.shown {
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
        let (hover, pressed, text, line) = (pal.hover_fill().hsla(), pal.pressed_fill().hsla(), pal.text().hsla(), pal.separator().hsla());
        let field = pal.field_fill().hsla();

        let body: AnyElement = match self.power {
            PowerMenu::Closed => {
                let mut col = v_flex().id("sys-menu-list").w_full().flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.scroll);
                for (i, row) in self.rows.iter().enumerate() {
                    if i > 0 && self.rows[i - 1].group != row.group {
                        col = col.child(div().h(px(SEPARATOR_H)).flex_shrink_0().flex().items_center().px(px(6.)).child(div().h(px(1.)).w_full().bg(line)));
                    }
                    let act = row.act;
                    col = col.child(
                        h_flex()
                            .id(("sys", i))
                            .h(px(ROW_H))
                            .flex_shrink_0()
                            .px(px(10.))
                            .gap(px(10.))
                            .items_center()
                            .rounded(px(8.))
                            .cursor_pointer()
                            .when(self.hot == i, move |d| d.bg(hover))
                            .child(div().size(px(18.)).flex_shrink_0().flex().items_center().justify_center().child(Icon::new(row.icon).size(px(16.)).text_color(text)))
                            .child(div().flex_1().min_w_0().truncate().child(row.label))
                            .on_hover(cx.listener(move |this, on: &bool, _, cx| {
                                if *on && this.hot != i {
                                    this.hot = i;
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(move |this, _, window, cx| this.choose_main(act, window, cx))),
                    );
                }
                v_flex().size_full().p(px(PAD)).opacity(frame.opacity).mt(px(frame.drop_px)).child(col).into_any_element()
            }
            PowerMenu::Open => {
                let mut col = v_flex().id("sys-power-list").w_full().flex_1().min_h_0().overflow_y_scroll();
                col = col.child(
                    h_flex()
                        .id("sys-power-back")
                        .h(px(ROW_H))
                        .flex_shrink_0()
                        .px(px(10.))
                        .gap(px(10.))
                        .items_center()
                        .rounded(px(8.))
                        .cursor_pointer()
                        .when(self.power_hi == 0, move |d| d.bg(hover))
                        .child(div().size(px(18.)).flex_shrink_0().flex().items_center().justify_center().child(Icon::new(L::ArrowLeft).size(px(16.)).text_color(text)))
                        .child(div().flex_1().min_w_0().truncate().child(t!("Geri")))
                        .on_hover(cx.listener(|this, on: &bool, _, cx| {
                            if *on && this.power_hi != 0 {
                                this.power_hi = 0;
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(|this, _, window, cx| this.set_power(PowerMenu::Closed, window, cx))),
                );
                col = col.child(div().h(px(SEPARATOR_H)).flex_shrink_0().flex().items_center().px(px(6.)).child(div().h(px(1.)).w_full().bg(line)));
                for (i, &action) in self.power_items.iter().enumerate() {
                    let hi_ix = i + 1;
                    col = col.child(
                        h_flex()
                            .id(("sys-power", i))
                            .h(px(ROW_H))
                            .flex_shrink_0()
                            .px(px(10.))
                            .gap(px(10.))
                            .items_center()
                            .rounded(px(8.))
                            .cursor_pointer()
                            .when(self.power_hi == hi_ix, move |d| d.bg(hover))
                            .child(div().size(px(18.)).flex_shrink_0().flex().items_center().justify_center().child(Icon::new(power_icon(action)).size(px(16.)).text_color(text)))
                            .child(div().flex_1().min_w_0().truncate().child(power_label(action)))
                            .on_hover(cx.listener(move |this, on: &bool, _, cx| {
                                if *on && this.power_hi != hi_ix {
                                    this.power_hi = hi_ix;
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(move |this, _, window, cx| this.choose_power(action, window, cx))),
                    );
                }
                v_flex().size_full().p(px(PAD)).opacity(frame.opacity).mt(px(frame.drop_px)).child(col).into_any_element()
            }
            PowerMenu::Confirming(action) => {
                let counts = self.yes_counts();
                let yes_on = self.confirm_yes;
                let answer = |id: &'static str, label: &'static str, yes: bool, hot: bool, faint: bool, cx: &mut Context<Self>| {
                    div()
                        .id(id)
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
                        .on_click(cx.listener(move |this, _, window, cx| this.answer_power(yes, window, cx)))
                };
                let no_button = answer("sys-power-no", t!("Hayır"), false, !yes_on, false, cx);
                let yes_button = answer("sys-power-yes", t!("Evet"), true, yes_on, !counts, cx);
                v_flex()
                    .size_full()
                    .p(px(14.))
                    .gap_2()
                    .justify_center()
                    .opacity(frame.opacity)
                    .mt(px(frame.drop_px))
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(power_label(action)))
                    .child(div().text_sm().child(t!("Emin misiniz?")))
                    .child(h_flex().gap_2().mt(px(4.)).child(no_button).child(yes_button))
                    .into_any_element()
            }
        };

        div()
            .id("sys-menu")
            .relative()
            .size_full()
            .bg(fill)
            .text_color(text)
            .text_size(px(13.))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let key = ev.keystroke.key.as_str();
                if matches!(key, "escape" | "enter" | "space" | "down" | "up" | "left" | "right" | "backspace" | "tab" | "home" | "end") {
                    cx.stop_propagation();
                    this.key(key, ev.keystroke.modifiers.shift, window, cx);
                } else if !ev.keystroke.modifiers.control && !ev.keystroke.modifiers.alt && !ev.keystroke.modifiers.platform {
                    // (a letter: Windows' access keys, see `letter_act`)
                    cx.stop_propagation();
                    this.letter(key, window, cx);
                }
            }))
            .child(body)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    // (not `super::*`: the toolkit's glob brings a `test` macro that would shadow `#[test]`)
    use super::{Act, PAD, SEPARATOR_H, height, letter_act, letter_power, rows, scroll_child_index, step_index};
    use rf_win::dock::power::Action as PowerAction;

    #[test]
    fn windows_access_keys_reach_their_rows_and_u_u_shuts_down() {
        let acts: Vec<Act> = rows().iter().map(|r| r.act).collect();
        let letters = "fymwkgvianteru";
        for k in letters.chars() {
            let act = letter_act(&k.to_string()).unwrap_or_else(|| panic!("{k} has no row"));
            assert!(acts.contains(&act), "{k}: {act:?} is not in the menu");
        }
        // (no two letters for one row)
        let all: Vec<Act> = letters.chars().filter_map(|k| letter_act(&k.to_string())).collect();
        for (i, a) in all.iter().enumerate() {
            assert!(!all[..i].contains(a), "{a:?} twice");
        }
        assert_eq!(letter_act("u"), Some(Act::Power));
        assert_eq!(letter_power("u"), Some(PowerAction::Shutdown));
        assert_eq!(letter_power("r"), Some(PowerAction::Restart));
        assert_eq!(letter_act("x"), None);
    }

    #[test]
    fn the_menu_has_windows_own_tools_and_ours_in_groups_and_no_row_twice() {
        let rows = rows();
        // (the labels are looked up in the display language of the moment: compare what does not depend on it)
        let acts: Vec<Act> = rows.iter().map(|r| r.act).collect();
        for want in [Act::Open("devmgmt.msc"), Act::Open("diskmgmt.msc"), Act::Open("compmgmt.msc"), Act::Open("eventvwr.msc"), Act::Open("ncpa.cpl"), Act::Uri("ms-settings:appsfeatures"), Act::Uri("ms-settings:"), Act::TaskManager, Act::TerminalAdmin, Act::OwnSettings, Act::Files, Act::Power] {
            assert!(acts.contains(&want), "{want:?}");
        }
        for (i, a) in acts.iter().enumerate() {
            assert!(!acts[..i].contains(a), "{a:?} twice");
        }
        // the groups only go up, and the power row is the last one, on its own
        assert!(rows.windows(2).all(|w| w[0].group <= w[1].group));
        assert_eq!(rows.last().map(|r| (r.act, r.group)), Some((Act::Power, 3)));
        assert_eq!(rows.iter().filter(|r| r.group == 3).count(), 1);
        assert!(rows.iter().all(|r| !r.label.is_empty()));
    }

    #[test]
    fn the_height_counts_the_rows_the_groups_and_the_padding() {
        let rows = rows();
        assert_eq!(height(&rows, 34.0), rows.len() as f32 * 34.0 + 3.0 * SEPARATOR_H + 2.0 * PAD);
        assert_eq!(height(&rows[..2], 34.0), 2.0 * 34.0 + 2.0 * PAD);
    }

    #[test]
    fn step_and_scroll_index_wrap_and_account_for_separators() {
        let rows = rows();
        assert_eq!(step_index(0, -1, rows.len()), rows.len() - 1);
        assert_eq!(step_index(rows.len() - 1, 1, rows.len()), 0);
        assert_eq!(scroll_child_index(&rows, 0), 0);
        // Group 0 has 9 rows (indices 0..=8), so index 9 (Terminal, group 1) has 1 separator before it.
        assert_eq!(scroll_child_index(&rows, 9), 10);
        // Last row (Power, group 3) has 3 separators before it.
        assert_eq!(scroll_child_index(&rows, rows.len() - 1), rows.len() - 1 + 3);
    }
}
