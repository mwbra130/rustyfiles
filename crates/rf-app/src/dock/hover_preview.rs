//! The dock's hover previews (shell plan increment B8): resting the pointer on a RUNNING app's icon for the opening delay opens a small glass
//! preview above the icon with one card per window of the app: a live picture of the window (DWM, through the switcher's `ThumbApi`,
//! with this pop-up as the destination), the app's large icon for a minimised window, the title, and on the card under the pointer a
//! small x. A click on a card brings that window to the front with the switcher's activation sequence; the x asks the window to close,
//! and so does a middle click anywhere on the card when Settings says so.
//!
//! THE TIMING is `rf_win::dock::preview::Machine` (pure, tested): this file feeds it the icons' hover events and the preview's own, carries
//! out what it answers, and sleeps until its next deadline (no polling for the timing). Moving from the icon into the preview keeps it
//! open, resting on a neighbouring running icon swaps it (crossing one on the way to a card does not), leaving both closes it after the close delay (300 ms by default, issue 6202), a click on an icon closes it, a
//! right click replaces it with the menu (the menu blocks the machine while it is open), and it closes when the dock hides.
//!
//! IT IS NEVER ACTIVATED AND NEVER TAKES THE KEYBOARD. The dock's panels are activated (they need the keys); this is not a panel. Its
//! window is an island-styled one (`island::make_island`: a tool window with `WS_EX_NOACTIVATE` and an answer of `MA_NOACTIVATE` to
//! `WM_MOUSEACTIVATE`, so even a click on a card does not make it the active window), it is shown with `SWP_NOACTIVATE` and it is never
//! brought to the front: the program the user is typing in keeps the keyboard throughout. A click on a card is still input of OUR
//! process, which is what lets the activation sequence bring the chosen window forward.
//!
//! THE WINDOW is made when the first preview is due and kept hidden afterwards. While it is open one 100 ms look removes the cards of
//! windows that have closed (the x, or the program itself), closes the preview when the dock hides or the monitor changes, and reads the
//! real pointer: the toolkit's hover events do not report a pointer that leaves a window (Windows sends the window no last move), so
//! when the pointer is on neither the preview nor the dock's glass the look tells the machine that it left both and the close grace
//! runs from there. Closed, nothing runs. The cards themselves are not eased: DWM draws the pictures at full strength, so a fading card
//! would show its picture first. The whole window fades instead (`preview_fade`), and its pictures with it.
//!
//! THE WINDOWS OF THE APP are held as `winops::WinRef` (handle and process), taken when the pointer comes onto the icon: a card is
//! drawn, activated or closed only while its handle still belongs to the process it was seen in.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_ui::FluentBuilder as _;
use rf_win::dock::{island, toolbar};
use rf_win::sysstatus::media::{self, PreviewMedia, Transport};
use rf_win::dock::layout::Rect;
use rf_win::dock::panel as geo;
use rf_win::dock::preview::{self, Input, Layout, Machine, Output};
use rf_win::dock::winops::{self, WinRef};
use rf_win::dock::{DockApp, DockItem};
use rf_win::switcher::thumbs::{Dwm, Picture, ThumbSet, probe_size};

use super::backdrop::IslandGlass;
use super::host;
use super::popup_win;
use crate::glass_watch::{self, PopupGlass};
use crate::settings::Settings;

/// How often an open preview looks at its windows, the dock and the pointer. The pointer is read here because the toolkit does not
/// tell when it leaves a window (see `preview::pointer_away`), and the machine's close grace should not be followed by a long wait
/// for the next look.
const LOOK_EVERY: Duration = Duration::from_millis(100);

/// What the middle island tells about the icon the pointer is on.
#[derive(Clone)]
pub struct IconInfo {
    pub app: DockApp,
    /// The app's picture for the big icon of a window with no live picture (48 px), if the island has it by now.
    pub icon: Option<Arc<RenderImage>>,
    /// The same for the title row's small icon (16 px): a picture kept near that size, not the big one reduced.
    pub icon_small: Option<Arc<RenderImage>>,
    /// The icon's centre, device px, screen coordinates.
    pub anchor_x: f32,
    /// How far the icon reaches above the glass's top edge at its peak, dock units (`preview::icon_reach`).
    pub reach: f32,
    /// The middle island's glass (its tone is the preview's).
    pub glass: Rc<RefCell<IslandGlass>>,
}

// ---------------------------------------------------------------- the host side

struct Made {
    handle: WindowHandle<PreviewView>,
    hwnd: isize,
}

struct PreviewHost {
    machine: Machine<String>,
    /// The icon the pointer was last on (what an opening is made from).
    info: Option<IconInfo>,
    /// The windows of that app as seen when the pointer came onto its icon (handle and process; see `winops::WinRef`). The cards, the
    /// activation and the close request work from these, so a handle that was reused by another program is never acted on.
    refs: Vec<WinRef>,
    /// Where the open preview is on the screen (device px).
    rect: Rect,
    made: Option<Made>,
    /// Clock of the machine.
    t0: Instant,
    timer: Option<Task<()>>,
    looker: Option<Task<()>>,
    /// The window is on the screen.
    shown: bool,
    /// Bumped at every show and hide: a task of an earlier state sees that and does nothing.
    generation: u64,
    basis: Option<(f32, Rect, i32)>,
    /// Each app's windows in the order they were first seen (`preview::keep_order`): the cards keep their places.
    orders: std::collections::HashMap<String, Vec<isize>>,
}

impl Global for PreviewHost {}

fn preview_delays(cx: &App) -> (u64, u64, u64) {
    cx.try_global::<Settings>().map_or((preview::DWELL_MS, preview::SWAP_MS, preview::GRACE_MS), |s| {
        (s.dock_preview_open_ms.into(), s.dock_preview_switch_ms.into(), s.dock_preview_close_ms.into())
    })
}

fn host_g(cx: &mut App) -> &mut PreviewHost {
    if !cx.has_global::<PreviewHost>() {
        let mut machine = Machine::new();
        let (open, switch, close) = preview_delays(cx);
        machine.set_hover_delays(open, switch);
        machine.set_grace(close);
        cx.set_global(PreviewHost {
            machine,
            info: None,
            refs: Vec::new(),
            rect: Rect::default(),
            made: None,
            t0: Instant::now(),
            timer: None,
            looker: None,
            shown: false,
            generation: 0,
            basis: None,
            orders: std::collections::HashMap::new(),
        });
    }
    cx.global_mut::<PreviewHost>()
}

/// Keep the original hover time when settings change during a wait. Only replace a timer if its deadline moved.
pub fn sync_delays(cx: &mut App) {
    let (open, switch, close) = preview_delays(cx);
    if !cx.has_global::<PreviewHost>() {
        return;
    }
    let host = cx.global_mut::<PreviewHost>();
    let before = host.machine.deadline();
    host.machine.set_hover_delays(open, switch);
    host.machine.set_grace(close);
    if host.machine.deadline() != before {
        rearm(cx);
    }
}

fn enabled(cx: &App) -> bool {
    cx.try_global::<Settings>().is_none_or(|s| s.dock_hover_previews)
}

/// The pointer is on the icon of a running app (`Some`), or on nothing a preview belongs to (`None`).
pub fn icon_hover(info: Option<IconInfo>, cx: &mut App) {
    if !enabled(cx) {
        return;
    }
    let input = match info {
        Some(i) => {
            let key = i.app.key.clone();
            let mut refs = winops::refs(&i.app.windows);
            let host = host_g(cx);
            // (the app's list follows which of its windows was in front last; the cards do not)
            let now: Vec<isize> = refs.iter().map(|r| r.hwnd).collect();
            let order = preview::keep_order(host.orders.entry(key.clone()).or_default(), &now);
            refs.sort_by_key(|r| order.iter().position(|h| *h == r.hwnd).unwrap_or(usize::MAX));
            if refs.is_empty() {
                host.orders.remove(&key);
            }
            host.refs = refs;
            host.info = Some(i);
            Input::Icon(Some(key))
        }
        None => Input::Icon(None),
    };
    feed(input, cx);
}

/// DeleteTab can leave the window alive and visible while its card is open (#5642). Follow the same
/// island's task list, keeping the surviving cards in place even when the foreground window changes.
pub fn windows_changed(glass: &Rc<RefCell<IslandGlass>>, items: &[DockItem], cx: &mut App) {
    if !cx.has_global::<PreviewHost>() {
        return;
    }
    let h = host_g(cx);
    let Some(info) = h.info.as_mut().filter(|i| Rc::ptr_eq(glass, &i.glass)) else { return };
    if h.machine.shown().is_none() && h.machine.deadline().is_none() {
        return;
    }
    let Some(app) = items.iter().find_map(|item| match item {
        DockItem::App(a) if a.key == info.app.key && a.running() => Some(a),
        _ => None,
    }) else {
        dismiss(cx);
        return;
    };
    let before = &mut info.app.windows;
    if *before == app.windows {
        return;
    }
    let key = &info.app.key;
    let order = preview::keep_order(h.orders.entry(key.clone()).or_default(), &app.windows);
    let refs = updated_cards(&h.refs, before, &order, WinRef::of);
    before.clone_from(&app.windows);
    if refs != h.refs {
        h.refs = refs;
        if h.machine.shown() == Some(key) {
            act(Output::Swap(key.clone()), cx);
        }
    }
}

// Keep the original process check. Only a newly listed window gets a new reference: a card closed
// with the X may still have a live window while the app is shutting it down (#5175).
fn updated_cards(cards: &[WinRef], before: &[isize], order: &[isize], lookup: impl Fn(isize) -> Option<WinRef>) -> Vec<WinRef> {
    order.iter().filter_map(|&hwnd| {
        if before.contains(&hwnd) { cards.iter().find(|w| w.hwnd == hwnd).copied() } else { lookup(hwnd) }
    }).collect()
}

/// A button was pressed on an icon.
pub fn clicked(cx: &mut App) {
    if cx.has_global::<PreviewHost>() {
        feed(Input::Click, cx);
    }
}

/// A panel (Start, the calendar...) is being opened: a preview that is up or on its way closes at once, and the icon under the pointer
/// does not ask again until the pointer leaves it (issue 570: opening Start showed the terminal's preview for a moment, from an icon
/// the pointer rested on while the dock's layout moved under it).
pub fn panel_opening(cx: &mut App) {
    if cx.has_global::<PreviewHost>() {
        feed(Input::Click, cx);
    }
}

/// A menu is open (`true`) or no longer is: no preview meanwhile.
pub fn block(on: bool, cx: &mut App) {
    if on || cx.has_global::<PreviewHost>() {
        feed(Input::Block(on), cx);
    }
}

/// The pointer entered or left the preview window.
fn preview_hover(inside: bool, cx: &mut App) {
    feed(Input::Preview(inside), cx);
}

/// A preview is on the screen (the thin dock stays grown while it is).
pub fn is_shown(cx: &App) -> bool {
    cx.try_global::<PreviewHost>().is_some_and(|h| h.shown)
}

/// The toolkit's id of the window, when it has been made.
pub fn window_ids(cx: &App) -> Vec<WindowId> {
    cx.try_global::<PreviewHost>().and_then(|h| h.made.as_ref().map(|m| m.handle.window_id())).into_iter().collect()
}

/// The dock ends: the window goes with it.
pub fn shutdown(cx: &mut App) {
    if !cx.has_global::<PreviewHost>() {
        return;
    }
    let host = cx.remove_global::<PreviewHost>();
    if let Some(m) = host.made {
        let _ = m.handle.update(cx, |v, window, cx| {
            v.on_hidden(window, cx);
            window.remove_window();
        });
    }
}

fn feed(input: Input<String>, cx: &mut App) {
    let host = host_g(cx);
    let now = host.t0.elapsed().as_millis() as u64;
    let out = host.machine.input(now, input);
    act(out, cx);
    rearm(cx);
}

fn act(out: Output<String>, cx: &mut App) {
    match out {
        Output::Open(key) | Output::Swap(key) => {
            let started = Instant::now();
            // (a window is made, shown and styled from the message loop, not from the hover event that asked)
            cx.spawn(async move |cx| {
                // (a preview that is open fades out before it becomes the next app's)
                let open = cx.update(|cx| cx.try_global::<PreviewHost>().filter(|h| h.shown).and_then(|h| h.made.as_ref()).map(|m| m.hwnd).filter(|_| super::preview_fade::wanted(cx)));
                let dipped = match open {
                    Some(hwnd) => Some((hwnd, super::preview_fade::dip(hwnd, cx.background_executor().clone()).await)),
                    None => None,
                };
                cx.update(|cx| show_now(key, started, cx));
                if let Some((hwnd, run)) = dipped {
                    super::preview_fade::recover(hwnd, run, cx.background_executor().clone()).await;
                }
            })
            .detach();
        }
        Output::Close => {
            cx.spawn(async move |cx| {
                // Hiding makes Windows send the window messages at once, and the toolkit answers them by updating the app: the call is
                // made here, from the message loop and outside any update, as the panels do. Made inside an update it left "RefCell
                // already borrowed" errors in the log and the toolkit's idea of the window out of step (seen live).
                let Some((handle, hwnd)) = cx.update(hide_begin) else { return };
                let animate = cx.update(|cx| super::preview_fade::wanted(cx));
                if !super::preview_fade::fade_out(hwnd, animate, cx.background_executor().clone()).await {
                    return;
                }
                geo::hide(hwnd);
                cx.update(|cx| {
                    let _ = handle.update(cx, |v, window, cx| v.on_hidden(window, cx));
                });
            })
            .detach();
        }
        Output::Nothing => {}
    }
}

/// Sleeps until the machine's next deadline, if it has one. A new input replaces the sleep.
fn rearm(cx: &mut App) {
    let (due, now) = {
        let host = host_g(cx);
        (host.machine.deadline(), host.t0.elapsed().as_millis() as u64)
    };
    let timer = due.map(|due| {
        let wait = due.saturating_sub(now);
        cx.spawn(async move |cx| {
            cx.background_executor().timer(Duration::from_millis(wait)).await;
            cx.update(tick);
        })
    });
    host_g(cx).timer = timer;
}

fn tick(cx: &mut App) {
    let Some(host) = cx.try_global::<PreviewHost>() else { return };
    let now = host.t0.elapsed().as_millis() as u64;
    let out = cx.global_mut::<PreviewHost>().machine.tick(now);
    act(out, cx);
    rearm(cx);
}

/// Closes the preview now, whatever the pointer is doing.
fn dismiss(cx: &mut App) {
    if !cx.has_global::<PreviewHost>() {
        return;
    }
    let out = cx.global_mut::<PreviewHost>().machine.dismiss();
    act(out, cx);
    rearm(cx);
}

fn on_window_close(cx: &mut App) {
    dismiss(cx);
}

/// The window, made now if it was not. `None` when it cannot be made.
fn ensure_window(island: &Rc<RefCell<IslandGlass>>, cx: &mut App) -> Option<(WindowHandle<PreviewView>, isize, bool)> {
    if let Some(m) = cx.try_global::<PreviewHost>().and_then(|h| h.made.as_ref()) {
        return Some((m.handle, m.hwnd, false));
    }
    let (scale, _, glass) = popup_win::anchor_basis(cx)?;
    let display = cx.primary_display().map(|d| d.id());
    let isl = island.clone();
    let handle = popup_win::open_hidden(preview::layout(&[None], 1000.0).size(), display, glass, scale, on_window_close, move |_, _| PreviewView::new(isl), cx)?;
    let hwnd = handle.update(cx, |v, window, _| {
        let h = crate::look::window::hwnd_of(window);
        v.hwnd = h;
        h
    }).ok().filter(|h| *h != 0)?;
    // never activated: a tool window with no activation on a click (the same styling as the islands), and no frame: the system's round
    // corners and shadow go around what is drawn (`island::make_popup`)
    if let Err(e) = island::make_popup(hwnd) {
        log::warn!("dock: the preview window could not be styled: {e:#}");
    }
    host_g(cx).made = Some(Made { handle, hwnd });
    Some((handle, hwnd, true))
}

/// Shows the preview of the app `key` (or swaps to it): its cards, then the window, then the glass and the live pictures.
fn show_now(key: String, started: Instant, cx: &mut App) {
    let Some(h) = cx.try_global::<PreviewHost>() else { return };
    if h.machine.shown() != Some(&key) {
        // closed or swapped meanwhile
        return;
    }
    let Some(info) = h.info.clone().filter(|i| i.app.key == key) else { return };
    if host::is_fullscreen(cx) {
        dismiss(cx);
        return;
    }
    let Some((scale, work, glass)) = popup_win::anchor_basis(cx) else { return };
    let Some((handle, hwnd, made_now)) = ensure_window(&info.glass, cx) else {
        log::warn!("dock: cannot make the hover preview's window");
        return;
    };
    let alive: Vec<WinRef> = cx.try_global::<PreviewHost>().map(|h| h.refs.iter().copied().filter(|w| w.is_still()).collect()).unwrap_or_default();
    if alive.is_empty() {
        dismiss(cx);
        return;
    }
    let controls = cx.try_global::<Settings>().is_some_and(|s| s.dock_preview_controls);
    let grid = preview::grid(alive.len(), work.width() as f32 / scale);
    // (a window without a title, as some games' launchers have, is called by its app's name, as on Windows' taskbar)
    let title_of = |hwnd| Some(winops::window_title(hwnd)).filter(|t| !t.trim().is_empty()).unwrap_or_else(|| info.app.name.clone());
    let cards: Vec<Card> = alive.iter().take(grid.shown).map(|&w| Card { win: w, title: title_of(w.hwnd), minimized: winops::is_minimized(w.hwnd) }).collect();
    // The card's height follows the window's shape, so the shapes are asked BEFORE the window is sized: each source is registered to the
    // (hidden or shown) preview window for a moment, asked and given back (`probe_size`); the windows that get no card stay unknown.
    let probe_started = Instant::now();
    let mut dwm = Dwm;
    let mut sources: Vec<Option<(i32, i32)>> = cards.iter().map(|c| probe_size(&mut dwm, hwnd, c.win.hwnd, c.minimized)).collect();
    sources.resize(alive.len(), None);
    let unknown = sources.iter().take(cards.len()).filter(|s| s.is_none()).count();
    let probe_took = probe_started.elapsed();
    // Never taller than the room beside the dock: a layout that would not fit has its boxes capped (the rows are not cut off).
    use rf_win::dock::layout::DockEdge;
    let edge = host::dock_edge(cx);
    let dock = host::size_on(host::active(cx), cx);
    let near = cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_preview_near);
    // The near setting places the preview close to the glass (or clear of the grown icon under it) instead of the pop-up gap,
    // on the bottom, the top or a side edge alike.
    let near_gap = preview::preview_gap(info.reach, dock);
    let gap = if near { near_gap } else { preview::icon_gap(dock) };
    // (the room is measured along the way the preview stands off the dock; mirrored edges are measured as their twin)
    let (full_w, full_h) = (work.width() as f32 / scale, work.height() as f32 / scale);
    let room = |px: i32| ((px as f32 / scale) - gap).max(1.0);
    let (room_w, room_h) = match edge {
        DockEdge::Bottom => (full_w, room(glass.top - work.top)),
        DockEdge::Top => (full_w, room(work.bottom - glass.bottom)),
        DockEdge::Right => (room(glass.left - work.left), full_h),
        DockEdge::Left => (room(work.right - glass.right), full_h),
    };
    let layout = preview::layout_in(&sources, room_w, room_h);
    let size = layout.size();
    let at = info.anchor_x.round() as i32;
    let rect = match edge {
        DockEdge::Bottom => preview::above_icon_with_gap(at, glass.top, size, scale, gap, work),
        DockEdge::Top => preview::below_icon_with_gap(at, glass.bottom, size, scale, gap, work),
        DockEdge::Right => preview::beside_icon_with_gap(at, glass.left, size, scale, gap, work),
        DockEdge::Left => preview::beside_icon_right_with_gap(at, glass.right, size, scale, gap, work),
    };
    let dark = info.glass.borrow().dark();
    let (count, hidden, anchor) = (cards.len(), grid.hidden, info.anchor_x.round() as i32);
    let _ = handle.update(cx, |v, _, cx| v.set_cards(cards, layout, info.icon.clone(), info.icon_small.clone(), scale, cx));
    let generation = {
        let host = host_g(cx);
        host.generation += 1;
        host.shown = true;
        host.basis = Some((scale, work, glass.top));
        host.rect = rect;
        host.generation
    };
    if controls {
        let windows: Vec<_> = alive.iter().take(count).copied().collect();
        watch_controls(handle, generation, windows, key, alive.len() == 1, cx);
    }
    let animate = super::preview_fade::wanted(cx);
    // show without activating (never brought to the front: the program in front keeps the keyboard), then glass and pictures
    cx.spawn(async move |cx| {
        rf_win::window::set_dark_mode(hwnd, dark);
        super::preview_fade::before_show(hwnd, animate);
        geo::show_at(hwnd, rect);
        // (the pointer inside the window, logical px: it may be resting on a card already, and then no hover event comes)
        let pointer = geo::cursor().map(|(x, y)| ((x - rect.left) as f32 / scale, (y - rect.top) as f32 / scale));
        cx.update(|cx| {
            let live = handle.update(cx, |v, _, cx| v.on_shown(dark, pointer, cx)).unwrap_or(0);
            log::info!(
                "dock: hover preview shown in {:?} at x={anchor} ({count} cards, {live} live pictures, shapes asked in {probe_took:?}, {unknown} of unknown shape{}{})",
                started.elapsed(),
                if hidden > 0 { format!(", {hidden} windows not shown") } else { String::new() },
                if made_now { "; window made for it" } else { "" }
            );
            start_looking(generation, cx);
        });
        if animate {
            super::preview_fade::fade_in(hwnd, cx.background_executor().clone()).await;
        }
    })
    .detach();
}

/// The preview is going off the screen (unless it was opened again meanwhile): the host forgets it and gives the window to hide. The
/// caller hides it outside an update and then tells the view.
fn hide_begin(cx: &mut App) -> Option<(WindowHandle<PreviewView>, isize)> {
    let h = cx.try_global::<PreviewHost>()?;
    if h.machine.shown().is_some() || !h.shown {
        return None;
    }
    let made = h.made.as_ref()?;
    let (handle, hwnd) = (made.handle, made.hwnd);
    let h = cx.global_mut::<PreviewHost>();
    h.shown = false;
    h.generation += 1;
    h.looker = None;
    Some((handle, hwnd))
}

fn start_looking(generation: u64, cx: &mut App) {
    let task = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(LOOK_EVERY).await;
            if !cx.update(|cx| look_once(generation, cx)) {
                break;
            }
        }
    });
    let host = host_g(cx);
    if host.generation == generation {
        host.looker = Some(task);
    }
}

/// One look of the open preview: the dock hid or the screen changed (close it); the pointer left both the preview and the dock without
/// the toolkit saying so (the machine's grace starts); a window has closed (its card goes).
fn look_once(generation: u64, cx: &mut App) -> bool {
    let Some(h) = cx.try_global::<PreviewHost>() else { return false };
    if !h.shown || h.generation != generation {
        return false;
    }
    let then = h.basis;
    let key = h.machine.shown().cloned();
    let rect = h.rect;
    let now = popup_win::anchor_basis(cx).map(|(s, w, g)| (s, w, g.top));
    // (the setting switched off while it is open: the pointer's events are not followed any more, so it must not stay)
    if host::is_fullscreen(cx) || now != then || !enabled(cx) {
        dismiss(cx);
        return false;
    }
    let Some(key) = key else { return false };
    // The pointer. Windows tells a window that the pointer left it but sends no last move, so a pointer that goes from a card out of
    // the preview, or from an icon up out of the dock's window, is never reported by the toolkit's hover events. Read it here; the
    // machine ignores a repeat of what it already knows.
    if let (Some(cursor), Some((scale, _, glass))) = (geo::cursor(), popup_win::anchor_basis(cx))
        && {
            let edge = host::dock_edge(cx);
            let axes = |r| rf_win::dock::layout::edge_axes(r, edge);
            let pointer = host::logical_point(cursor, edge);
            // Every island glass counts as the dock here. A running app on the left island opens this same preview and
            // counting only the middle glass closed it while the pointer still rested on that icon (issue 5443).
            let mut glasses = vec![axes(glass)];
            glasses.extend([host::Kind::Left, host::Kind::Right].into_iter().filter_map(|kind| host::current_glass_rect(kind, cx)).map(|r| axes(r)));
            preview::pointer_away(pointer, axes(rect), &glasses, scale, host::size_on(host::active(cx), cx))
                // The hit region includes the narrow strips below the icons, even when the
                // glass floats above the screen edge. Only keep a strip the island owns.
                && !cx.try_global::<PreviewHost>().and_then(|h| h.info.as_ref())
                    .is_some_and(|i| rf_win::dock::hit::pointer_over_window(i.glass.borrow().hwnd()) == Some(true))
        }
    {
        feed(Input::Icon(None), cx);
        feed(Input::Preview(false), cx);
        if cx.try_global::<PreviewHost>().is_none_or(|h| h.generation != generation || h.machine.shown().is_none()) {
            return false;
        }
    }
    // The other way round: the toolkit reports the pointer coming onto the preview only when it knows that it had left. A leave it
    // missed (see above) made the next visit silent, and the preview closed under a pointer resting on it.
    if let Some((x, y)) = geo::cursor()
        && (rect.left..rect.right).contains(&x)
        && (rect.top..rect.bottom).contains(&y)
    {
        feed(Input::Preview(true), cx);
        let scale = then.map_or(1.0, |b| b.0);
        let point = ((x - rect.left) as f32 / scale, (y - rect.top) as f32 / scale);
        if let Some(handle) = cx.try_global::<PreviewHost>().and_then(|h| h.made.as_ref()).map(|m| m.handle) {
            let _ = handle.update(cx, |v, _, cx| v.mark_card_at(point, cx));
        }
    }
    // the windows that are gone: the list shrinks and the preview is made again from it
    let host = host_g(cx);
    let before = host.refs.len();
    host.refs.retain(|w| w.is_still());
    if host.refs.len() == before {
        return true;
    }
    if host.refs.is_empty() {
        dismiss(cx);
        return false;
    }
    show_now(key, Instant::now(), cx);
    false
}

/// A card was clicked: its window is brought forward with the switcher's activation sequence (it may wait up to a quarter of a second
/// for a minimised window to restore, so not on the UI thread), and the preview goes.
fn activate_window(win: WinRef, cx: &mut App) {
    // (the window the card showed is gone, or its number belongs to another program now: nothing is brought forward)
    if !win.is_still() {
        log::debug!("dock: the window of a preview card is gone");
        feed(Input::Click, cx);
        return;
    }
    let hwnd = win.hwnd;
    std::thread::spawn(move || {
        use rf_win::switcher::activate::{self, Outcome, Win32Ops};
        match activate::activate(&mut Win32Ops, hwnd) {
            Outcome::Done => {}
            Outcome::Gone => log::debug!("dock: the window of a preview card is gone"),
            Outcome::Flashed => log::info!("dock: the window would not come forward; its button flashes"),
        }
    });
    feed(Input::Click, cx);
}

/// Read at the click, so the switch works on a preview that is already open.
fn middle_closes(cx: &App) -> bool {
    cx.try_global::<Settings>().is_some_and(|s| s.dock_preview_middle_close)
}

/// The x of a card, or a middle click on it: the window is asked to close, and its card goes at once.
fn close_window(win: WinRef, cx: &mut App) {
    if !winops::close_window(win) {
        log::debug!("dock: a window could not be asked to close");
        return;
    }
    let Some(key) = cx.try_global::<PreviewHost>().and_then(|h| h.machine.shown().cloned()) else { return };
    let host = host_g(cx);
    let before = host.refs.len();
    host.refs.retain(|w| *w != win);
    if host.refs.len() == before {
        return;
    }
    if host.refs.is_empty() {
        dismiss(cx);
    } else {
        // The close request does not destroy a window at once: Chrome keeps it visible (with nothing left to draw) while it
        // tears it down. Waiting for `is_still` in the 100 ms look left its card blank under the pointer after an X click; a
        // fresh hover was the only thing that rebuilt the cards from the task list (issue 5175). Take the card out here.
        // (Like `act`: update the window from the message loop, not from inside this mouse event's update.)
        let started = Instant::now();
        cx.spawn(async move |cx| {
            cx.update(|cx| show_now(key, started, cx));
        })
        .detach();
    }
}

// ---------------------------------------------------------------- the view

#[derive(Clone, Debug)]
struct Card {
    win: WinRef,
    title: String,
    minimized: bool,
}

#[derive(Clone, PartialEq, Eq)]
enum Action {
    Native(toolbar::Button),
    Media(String, PreviewMedia, Transport),
}

impl Action {
    fn invoke(&self, win: WinRef, cx: &mut App) {
        if !cx.try_global::<Settings>().is_some_and(|s| s.dock_preview_controls) { return; }
        match self {
            Self::Native(b) => {
                if toolbar::click(win, b) && b.dismiss() { dismiss(cx); }
            }
            Self::Media(key, state, command) => {
                let (key, state, command) = (key.clone(), state.clone(), *command);
                cx.background_executor().spawn(async move {
                    media::preview_media(win, &key, Some((&state, command)));
                }).detach();
            }
        }
    }
}

fn actions(windows: &[WinRef], key: &str, single: bool) -> Vec<Vec<Action>> {
    windows.iter().map(|&win| {
        let native = toolbar::buttons(win);
        if native.is_empty() && single && let Some(s) = media::preview_media(win, key, None) {
            return s.actions.iter().map(|&t| Action::Media(key.to_owned(), s.clone(), t)).collect();
        }
        native.into_iter().map(Action::Native).collect()
    }).collect()
}

// Only poll while this preview is visible. A late reply cannot move a toolbar to the next app.
fn watch_controls(handle: WindowHandle<PreviewView>, generation: u64, windows: Vec<WinRef>, key: String, single: bool, cx: &mut App) {
    cx.spawn(async move |cx| {
        loop {
            let (wins, id) = (windows.clone(), key.clone());
            let next = cx.background_executor().spawn(async move { actions(&wins, &id, single) }).await;
            if !cx.update(|cx| {
                if !cx.try_global::<PreviewHost>().is_some_and(|h| h.shown && h.generation == generation) { return false; }
                let on = cx.try_global::<Settings>().is_some_and(|s| s.dock_preview_controls);
                let changed = handle.update(cx, |v, _, cx| v.set_actions(if on { next } else { Vec::new() }, cx));
                on && changed.is_ok()
            }) { break; }
            cx.background_executor().timer(Duration::from_millis(450)).await;
            if !cx.update(|cx| cx.try_global::<PreviewHost>().is_some_and(|h| h.shown && h.generation == generation)) { break; }
        }
    }).detach();
}

fn bar_height(picture: f32, populated: bool) -> f32 {
    if populated { (picture - 12.).clamp(0., 32.) } else { 0. }
}

pub struct PreviewView {
    actions: Vec<Vec<Action>>,
    images: Vec<Vec<Option<Arc<RenderImage>>>>,
    island: Rc<RefCell<IslandGlass>>,
    hwnd: isize,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    shown: bool,
    cards: Vec<Card>,
    /// Where everything of every card is: the drawing and the live pictures both take their rectangles from here.
    layout: Layout,
    icon: Option<Arc<RenderImage>>,
    icon_small: Option<Arc<RenderImage>>,
    scale: f32,
    thumbs: Option<ThumbSet<Dwm>>,
    pictures: Vec<Picture>,
    hover: Option<usize>,
}

impl PreviewView {
    fn new(island: Rc<RefCell<IslandGlass>>) -> Self {
        PreviewView {
            actions: Vec::new(),
            images: Vec::new(),
            island,
            hwnd: 0,
            popup: None,
            _watch: None,
            shown: false,
            cards: Vec::new(),
            layout: preview::layout(&[], 1000.0),
            icon: None,
            icon_small: None,
            scale: 1.0,
            thumbs: None,
            pictures: Vec::new(),
            hover: None,
        }
    }

    /// New cards: whatever pictures the last ones had are let go first (DWM thumbnails are unregistered before the window moves or
    /// changes size, and registered again once it has).
    fn set_cards(&mut self, cards: Vec<Card>, layout: Layout, icon: Option<Arc<RenderImage>>, icon_small: Option<Arc<RenderImage>>, scale: f32, cx: &mut Context<Self>) {
        self.thumbs = None;
        self.pictures.clear();
        self.actions.clear();
        self.let_go_images(cx);
        self.cards = cards;
        self.layout = layout;
        self.icon = icon;
        self.icon_small = icon_small;
        self.scale = scale;
        self.hover = None;
        self.shown = true;
        cx.notify();
    }

    /// The window is on the screen: the glass goes on, then the live pictures (after the glass, so that nothing of the engine can be
    /// above them). Returns how many cards have a live picture.
    fn on_shown(&mut self, dark: bool, pointer: Option<(f32, f32)>, cx: &mut Context<Self>) -> usize {
        // The card under a pointer that did not move: after a window was closed with the x the cards are laid out anew under it, and
        // the toolkit reports a card's hover only when the pointer comes onto it (the next card stayed unmarked until the pointer
        // left and came back).
        if self.shown {
            self.hover = pointer.and_then(|p| self.layout.card_at(p)).filter(|i| *i < self.cards.len());
        }
        if self.popup.is_none() && self.shown {
            self.popup = Some(PopupGlass::start_dock_panel_thin_rim(self.hwnd, dark, rim_cap()));
            self._watch = Some(glass_watch::watch(cx, |this: &mut Self| this.popup.as_mut()));
        }
        self.refresh_pictures(cx)
    }

    /// The buttons' pictures leave the GPU's atlas too, once the frame that still draws them is over: a preview is shown many times a day.
    fn let_go_images(&mut self, cx: &mut Context<Self>) {
        let old: Vec<_> = self.images.drain(..).flatten().flatten().collect();
        if !old.is_empty() {
            cx.defer(move |cx| old.into_iter().for_each(|img| cx.drop_image(img, None)));
        }
    }

    fn set_actions(&mut self, next: Vec<Vec<Action>>, cx: &mut Context<Self>) {
        if !self.shown || next == self.actions { return; }
        let resize = (0..self.cards.len()).any(|i| self.actions.get(i).is_none_or(Vec::is_empty) != next.get(i).is_none_or(Vec::is_empty));
        self.let_go_images(cx);
        self.images = next.iter().map(|row| row.iter().map(|a| {
            let Action::Native(b) = a else { return None };
            let icon = b.icon.as_ref()?;
            let buf = image::RgbaImage::from_raw(icon.width, icon.height, icon.bgra.clone())?;
            Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
        }).collect()).collect();
        self.actions = next;
        if resize { self.refresh_pictures(cx); } else { cx.notify(); }
    }

    fn refresh_pictures(&mut self, cx: &mut Context<Self>) -> usize {
        self.thumbs = None;
        // THE SAME BOX the card is painted with (`Layout::card(i).picture`), in device px. DWM measures its destination from the window's
        // own top left corner. This window has no frame (`island::make_popup`), so that is the client area's corner and the origin
        // reads (0, 0); while it still had the system's invisible frame (8 px at 100 % on the left) the pictures were drawn that far
        // left of their boxes. It is still read, with the window on the screen: a window whose frame came back is then only wrong in
        // its edges, not in its pictures too.
        let origin = thumb_origin(self.hwnd);
        let boxes: Vec<(isize, bool, Rect)> =
            self.cards.iter().enumerate().map(|(i, c)| {
                let mut rect = self.layout.card(i).picture;
                rect[3] -= bar_height(rect[3], self.actions.get(i).is_some_and(|r| !r.is_empty()));
                (c.win.hwnd, c.minimized, preview::to_device(rect, self.scale))
            }).collect();
        if let Some(first) = boxes.first() {
            log::info!(
                "dock: hover preview pictures: {} boxes, the first {}x{} at ({}, {}) in client px, client area starts at {:?} in the window",
                boxes.len(),
                first.2.width(),
                first.2.height(),
                first.2.left,
                first.2.top,
                origin
            );
        }
        let mut set = ThumbSet::new(Dwm, self.hwnd).with_origin(origin);
        self.pictures = set.show(&boxes);
        self.thumbs = Some(set);
        cx.notify();
        self.pictures.iter().filter(|p| matches!(p, Picture::Live(_))).count()
    }

    /// Hidden: the pictures are unregistered and the glass comes off.
    fn on_hidden(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.thumbs = None;
        self.pictures.clear();
        self.actions.clear();
        self.let_go_images(cx);
        self.popup = None;
        self._watch = None;
        self.cards.clear();
        self.hover = None;
        self.shown = false;
        self.icon = None;
        self.icon_small = None;
        cx.notify();
    }

    /// Marks the card at this point (its own hover event can be missing, as the preview's can).
    fn mark_card_at(&mut self, point: (f32, f32), cx: &mut Context<Self>) {
        let at = self.layout.card_at(point).filter(|i| *i < self.cards.len());
        if self.hover != at {
            self.hover = at;
            cx.notify();
        }
    }

    fn hover_card(&mut self, i: usize, on: bool, cx: &mut Context<Self>) {
        if on {
            if self.hover != Some(i) {
                self.hover = Some(i);
                cx.notify();
            }
        } else if self.hover == Some(i) {
            self.hover = None;
            cx.notify();
        }
    }
}

/// How wide the glass's bent rim band may be, CSS px. The window's own is a third of its short side (up to 44 px), which under 4 px of
/// padding read as a thick border; this is the thin edge. Tune it here.
const RIM_CAP: f32 = 8.0;

/// [`RIM_CAP`], or `RUSTYFILES_PREVIEW_RIM=<css px>` (1 to 44) to compare edges on the screen without a rebuild.
fn rim_cap() -> f32 {
    std::env::var("RUSTYFILES_PREVIEW_RIM").ok().and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| (1.0..=44.0).contains(v)).unwrap_or(RIM_CAP)
}

/// Where DWM measures a thumbnail's destination from, relative to the client area: the client area's offset inside the window (the
/// system's invisible frame). `RUSTYFILES_PREVIEW_THUMB_ORIGIN=0` sends the client rectangles as they are (to compare on the screen).
fn thumb_origin(hwnd: isize) -> (i32, i32) {
    if std::env::var("RUSTYFILES_PREVIEW_THUMB_ORIGIN").is_ok_and(|v| v == "0") {
        return (0, 0);
    }
    geo::client_origin_in_window(hwnd)
}

fn with_alpha(mut c: Hsla, a: f32) -> Hsla {
    c.a = a;
    c
}

impl Render for PreviewView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // hidden: nothing to build
        if !self.shown || self.cards.is_empty() {
            return div().size_full().into_any_element();
        }
        let (pal, _) = host::frame_palette(&self.island, window);
        let dark = pal.mix < 0.5;
        let fill = glass_watch::dock_panel_fill(dark, self.popup.as_ref().is_none_or(|g| g.fallback()));
        // ONE BACKGROUND: the window's glass. A card has no fill and no outline of its own while it rests (it had both, and one window's
        // preview read as a panel inside a panel); only the card under the pointer is
        // marked, as in Windows' own previews.
        let (card_hot, secondary, text) = (pal.hover_fill().hsla(), pal.text_secondary().hsla(), pal.text().hsla());
        // (the tile behind the app's large icon, for a window that has no live picture)
        let icon_tile = if dark { with_alpha(rgb(0x000000).into(), 0.28) } else { with_alpha(rgb(0x000000).into(), 0.10) };
        let font = host::dock_font(cx);
        let mut root = div()
            .id("hover-preview")
            .relative()
            .size_full()
            .when_some(font, |d, f| d.font_family(f))
            .bg(fill)
            .text_color(text)
            .text_size(px(12.))
            .on_hover(cx.listener(|_, on: &bool, _, cx| preview_hover(*on, cx)));
        for (i, card) in self.cards.iter().enumerate() {
            // every rectangle of the card comes from the layout, the same ones the live pictures are placed from
            let b = self.layout.card(i);
            let [x, y, w, h] = b.card;
            let live = matches!(self.pictures.get(i), Some(Picture::Live(_)));
            let hot = self.hover == Some(i);
            let title: SharedString = if card.title.trim().is_empty() { crate::t!("(adsız)").into() } else { card.title.clone().into() };
            let close_label = format!("{}: {}", crate::t!("Pencereyi kapat"), title);
            let card_label = title.clone();
            let win = card.win;
            // the picture box: DWM draws the live window in it, on the glass; a window with no live picture shows the app's large icon
            // on a tile of its own
            let actions = self.actions.get(i).map(Vec::as_slice).unwrap_or_default();
            let bar_h = bar_height(b.picture_in_card[3], !actions.is_empty());
            let picture_box = div()
                .absolute()
                .left(px(b.picture_in_card[0]))
                .top(px(b.picture_in_card[1]))
                .w(px(b.picture_in_card[2]))
                .h(px(b.picture_in_card[3] - bar_h))
                .rounded(px(4.))
                .flex()
                .items_center()
                .justify_center()
                .when(!live, |d| d.bg(icon_tile).when_some(self.icon.clone(), |d, img| d.child(gpui::img(img).size(px(48.)))));
            // the title row, above the picture: the small icon, the title, and the x at the card's top right corner, on every card and
            // all the time (not over the picture: DWM's picture is drawn over everything of ours that lies on it)
            let row = div()
                .absolute()
                .left(px(b.title_in_card[0]))
                .top(px(b.title_in_card[1]))
                .w(px(b.title_in_card[2]))
                .h(px(b.title_in_card[3]))
                .px(px(3.))
                .flex()
                .items_center()
                .gap(px(6.))
                .child(div().size(px(16.)).flex_shrink_0().when_some(self.icon_small.clone(), |d, img| d.child(gpui::img(img).size(px(16.)))))
                .child(div().flex_1().min_w_0().truncate().child(title))
                .child(
                    rf_ui::a11y::button(div().id(("pv-close", i)), close_label)
                        .size(px(preview::CLOSE_SIZE))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .cursor_pointer()
                        .hover(move |s| s.bg(card_hot))
                        .child(Icon::new(L::X).size(icon::XS).text_color(if hot { text } else { secondary }))
                        // the press is the x's: the card under it took the click as its own, brought the window forward and closed
                        // the preview, and the x never got it; the window closed only at a second try (issue 132)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        // on the release, as the taskbar does: a press that slides off the x closes nothing (issue 7680)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.stop_propagation();
                            close_window(win, cx);
                        })),
                );
            let mut bar = div().absolute().left(px(b.picture_in_card[0])).bottom(px(preview::CARD_PAD))
                .w(px(b.picture_in_card[2])).h(px(bar_h)).flex().items_center().justify_center()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation());
            for (j, action) in actions.iter().cloned().enumerate() {
                let (tip, enabled, content) = match &action {
                    Action::Native(btn) => {
                        let content = match self.images[i][j].clone() {
                            Some(img) => gpui::img(img).size(px(16.)).into_any_element(),
                            None => div().truncate().text_size(px(11.)).child(btn.tip.clone()).into_any_element(),
                        };
                        (btn.tip.clone(), btn.enabled(), content)
                    }
                    Action::Media(_, state, command) => {
                        let (icon_name, tip) = match command {
                            Transport::Previous => (L::SkipBack, crate::t!("Önceki")),
                            Transport::PlayPause if state.playing => (L::Pause, crate::t!("Duraklat")),
                            Transport::PlayPause => (L::Play, crate::t!("Oynat")),
                            Transport::Next => (L::SkipForward, crate::t!("Sonraki")),
                        };
                        (tip.to_owned(), true, Icon::new(icon_name).size(icon::SM).text_color(text).into_any_element())
                    }
                };
                let width = (b.picture_in_card[2] / actions.len() as f32).min(if self.images[i][j].is_none() { 56. } else { 36. });
                let action_base = div().id(("preview-action", i * 8 + j));
                let action_base = if tip.is_empty() { action_base } else { rf_ui::a11y::menu_button(action_base, tip.clone(), enabled) };
                bar = bar.child(action_base.w(px(width)).h(px((bar_h - 2.).max(0.)))
                    .flex().items_center().justify_center().rounded(px(6.)).overflow_hidden()
                    // (no tooltip: Windows draws the window's picture over everything in the card, so a tooltip lay behind it with a
                    // few letters looking out, issue 9379; a screen reader still gets the button's name)
                    .when(!enabled, |d| d.opacity(0.42))
                    .when(enabled, |d| d.cursor_pointer().hover(move |s| s.bg(card_hot))
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            cx.stop_propagation();
                            action.invoke(win, cx);
                        })).child(content));
            }
            root = root.child(
                rf_ui::a11y::button(div().id(("pv-card", i)), card_label)
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(w))
                    .h(px(h))
                    .rounded(px(7.))
                    .when(hot, |d| d.bg(card_hot))
                    .cursor_pointer()
                    .on_hover(cx.listener(move |this, on: &bool, _, cx| this.hover_card(i, *on, cx)))
                    .on_click(cx.listener(move |_, _, _, cx| activate_window(win, cx)))
                    // on the release, as the taskbar does
                    .on_mouse_up(MouseButton::Middle, cx.listener(move |_, _, _, cx| {
                        if middle_closes(cx) {
                            close_window(win, cx);
                        }
                    }))
                    .child(picture_box)
                    .child(row)
                    .when(bar_h > 0., |d| d.child(bar)),
            );
        }
        root.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::with_alpha;

    #[test]
    fn an_open_preview_tracks_taskbar_changes_without_reopening_a_closed_card() {
        use super::{WinRef, updated_cards};
        let main = WinRef { hwnd: 1, pid: 10 };
        let pet = WinRef { hwnd: 2, pid: 10 };
        let hidden = updated_cards(&[main, pet], &[1, 2, 3], &[1, 3], |_| panic!("no new window"));
        assert_eq!(hidden, [main]);
        let restored = updated_cards(&hidden, &[1, 3], &[1, 3, 2], |h| (h == 2).then_some(pet));
        assert_eq!(restored, [main, pet]);
    }

    #[test]
    fn the_previews_are_on_by_default_and_a_file_from_before_them_reads_as_on() {
        assert!(crate::settings::Settings::default().dock_hover_previews);
        assert!(crate::settings::Settings::parse_lenient_pub("theme = \"dark\"\n").unwrap().dock_hover_previews, "a file from before it: on");
        let off = crate::settings::Settings { dock_hover_previews: false, ..Default::default() };
        let back = crate::settings::Settings::parse_lenient_pub(&toml::to_string_pretty(&off).unwrap()).unwrap();
        assert!(!back.dock_hover_previews, "off survives a save and a load");
        assert!(crate::settings::Settings::parse_lenient_pub("dock_hover_previews = \"nein\"\n").unwrap().dock_hover_previews, "a wrong value falls back to the default");
    }

    #[test]
    fn preview_actions_are_opt_in_and_share_the_picture_box() {
        use crate::settings::Settings;
        assert!(!Settings::parse_lenient_pub("").unwrap().dock_preview_controls);
        let on = Settings { dock_preview_controls: true, ..Default::default() };
        assert!(Settings::parse_lenient_pub(&toml::to_string_pretty(&on).unwrap()).unwrap().dock_preview_controls);
        assert_eq!(super::bar_height(96., false), 0.);
        assert_eq!(super::bar_height(96., true), 32.);
        assert_eq!(super::bar_height(26., true), 14.);
        assert_eq!(super::bar_height(10., true), 0.);
    }

    #[test]
    fn preview_open_and_switch_delays_default_for_old_files_and_keep_zero_on_save() {
        use crate::settings::Settings;
        let old = Settings::parse_lenient_pub("dock_preview_close_ms = 400\n").unwrap();
        assert_eq!(u64::from(old.dock_preview_open_ms), rf_win::dock::preview::DWELL_MS);
        assert_eq!(u64::from(old.dock_preview_switch_ms), rf_win::dock::preview::SWAP_MS);
        let custom = Settings { dock_preview_open_ms: 0, dock_preview_switch_ms: 0, ..old };
        let back = Settings::parse_lenient_pub(&toml::to_string_pretty(&custom).unwrap()).unwrap();
        assert_eq!((back.dock_preview_open_ms, back.dock_preview_switch_ms, back.dock_preview_close_ms), (0, 0, 400));
    }

    #[test]
    fn the_preview_close_delay_defaults_to_300_and_survives_save_and_load() {
        assert_eq!(crate::settings::Settings::default().dock_preview_close_ms, 300);
        assert_eq!(crate::settings::Settings::parse_lenient_pub("theme = \"dark\"\n").unwrap().dock_preview_close_ms, 300, "a file without the key gives 300");
        assert_eq!(crate::settings::Settings::parse_lenient_pub("dock_preview_close_ms = \"fast\"\n").unwrap().dock_preview_close_ms, 300, "a wrong value falls back to the default");
        assert_eq!(crate::settings::Settings::parse_lenient_pub("dock_preview_close_ms = -50\n").unwrap().dock_preview_close_ms, 300, "a negative value falls back to the default");
        let custom = crate::settings::Settings { dock_preview_close_ms: 400, ..Default::default() };
        let back = crate::settings::Settings::parse_lenient_pub(&toml::to_string_pretty(&custom).unwrap()).unwrap();
        assert_eq!(back.dock_preview_close_ms, 400, "custom close delay survives a save and a load");
    }

    #[test]
    fn a_wash_keeps_its_colour_and_takes_the_opacity() {
        let c = with_alpha(gpui::rgb(0x000000).into(), 0.28);
        assert!((c.a - 0.28).abs() < 1e-6);
        assert_eq!(c.l, 0.0);
    }
}
