//! The thin dock, app side (the rules are `rf_win::dock::thin`, tested without a window): while a window the user can see stands on the
//! band on the dock's monitor (a maximised one, or one docked to the band's edge under the dock) the middle island is as high as the
//! side islands; the pointer coming near grows it back over the window; it goes thin again the moment the pointer has left and nothing
//! of the dock is open (in one motion with the magnification going out: a user saw two steps when it waited 400 ms). THE BAND the dock
//! reserves is the thin one for as long as the setting is on and does not follow the windows: a window is maximised into the room it
//! keeps, in one step (`rf_win::dock::thin::BandRule` says why).
//! Setting "Pencere büyütüldüğünde dock'u incelt" (`dock_thin_when_maximized`, on by default, a key of the running dock: off is the dock
//! of today and costs nothing but one atomic read per task-list event and per mouse move over the dock).
//!
//! EACH MONITOR ON ITS OWN. With a dock on every monitor each dock has its own thin state ([`MonThin`]): it is thin while a maximised
//! window is on ITS monitor, it grows when the pointer comes near ITS glass, and what is open counts for it only when the open panel, menu
//! or preview is on its monitor. The windows are read once for all of them (one walk over the windows for each dock's monitor), the
//! placement hook and the cursor look are shared. The BAND: the home dock's is the desktop toolbar's (or the primary monitor's work area
//! while Explorer's taskbar is hidden by us); a secondary dock's, thin or full by ITS state, is told to the host that holds the taskbar
//! hidden and reaches that monitor's work area only then (`host::apply_secondary_bands`).
//!
//! WHERE THE FACTS COME FROM.
//! * A maximised window: the task list's events the dock already follows (`MiddleIsland` calls [`task_changed`] from its watch) and the
//!   placement events of `rf_win::dock::zoomwatch` (maximise, restore, snap; started only while the setting is on). Either one asks for
//!   ONE walk over the windows on a worker thread (`zoomwatch::stands_on_band`), at most one at a time and one more if events came while it
//!   ran; the answer comes back to the UI thread only as a fact. No timer reads windows.
//! * The pointer: a window with a region is not told that the pointer is NEAR it, and the part above the thin glass is another
//!   program's window, so while the setting is on AND a maximised window is seen (and only then) the UI thread looks at the cursor
//!   every [`POLL_MS`] ms: two system calls, and the rest of the dock is touched only when `near` or `open` changed. The pointer on the
//!   island itself is known at once from its mouse events ([`pointer_on_island`]).
//! * Something of the middle island open (an app's menu, a hover preview, the island's right-click menu): asked of those modules at
//!   every look. The side islands' panels (Start, the tray, the control centre...) are not: they leave the middle island thin.
//!
//! WHAT IT DOES. The island's window never changes (it was always big enough for the full glass and the icons that grow out of it); only
//! the glass inside it and the icons do, in the frames the magnification already draws (`host::set_middle_frame` sends the glass and the
//! pointer region), so the growth costs what a pointer move over the dock costs and nothing moves under the user's hand: the icons keep
//! their centres, the glass keeps its bottom edge and its width. The band is another matter: it follows the setting alone
//! (`rf_win::dock::thin::BandRule`).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use gpui::*;
use rf_win::dock::hover::Slot;
use rf_win::dock::layout::MIDDLE_HEIGHT;
use rf_win::dock::magnify::{Frame, Presence};
use rf_win::dock::thin::{Model, Squeeze, Zone};
use rf_win::dock::zoomwatch::{self, ZoomWatch};

use super::host::{self, Kind, MonId};
use super::plan::{self, DockPicture};
use crate::settings::Settings;

/// How often the cursor is looked at while a maximised window is seen (ms).
const POLL_MS: u64 = 60;
/// ... and while the dock is grown under the pointer: the look that sees the pointer leave starts the way back to thin, and it must
/// come in the frame the magnification starts to go out, or the user sees two motions. Two system calls every frame, only for as
/// long as the pointer is at the dock.
const POLL_NEAR_MS: u64 = 16;
/// Events that arrive while a walk over the windows runs make one more walk, no sooner than this after the last one.
const READ_GAP_MS: u64 = 50;
/// Smooth height transition when switching between a maximized thin bar and floating islands (issue 2580).
const MAXIMIZED_TRANSITION_MS: u32 = 200;

fn transition_duration(animations: bool, maximized_transition: bool) -> u32 {
    if !animations {
        return 0;
    }
    if maximized_transition {
        MAXIMIZED_TRANSITION_MS
    } else {
        plan::hover_duration(true)
    }
}

/// The setting is on (read by the task-list callback on another thread: one atomic, nothing else, when it is off).
static ENABLED: AtomicBool = AtomicBool::new(false);

/// Settings > Dock > "Show window titles" in the One bar style on a bottom dock: the middle island is a row of task buttons that stays
/// as thin as the bar (read by the middle island, which has no `App` when it gives its width, and by the task feed's thread).
static TITLES: AtomicBool = AtomicBool::new(false);

/// The middle island shows task buttons with window titles in the thin One bar (see `TITLES`).
pub fn window_titles() -> bool {
    TITLES.load(Ordering::Relaxed)
}

/// What `TITLES` is for these settings: the switch, the One bar style, a dock at the bottom.
pub fn titles_wanted(s: &Settings) -> bool {
    s.dock_window_titles && s.dock_backdrop_always && s.dock_maximized_backdrop.is_on() && s.dock_position == crate::settings::DockPosition::Bottom
}

/// Called with the settings before the islands lay themselves out (the dock's start and each reading of the file).
pub fn set_window_titles(on: bool) {
    TITLES.store(on, Ordering::Relaxed);
}
/// Where the task-list callback leaves its news for the UI thread.
static KICK: Mutex<Option<UnboundedSender<()>>> = Mutex::new(None);

/// The task list changed (a window came, went, was shown, hidden, minimised, restored or took the front). Called on a background
/// thread. With the setting off this is one atomic read.
pub fn task_changed() {
    if ENABLED.load(Ordering::Relaxed)
        && let Some(tx) = KICK.lock().unwrap_or_else(|p| p.into_inner()).as_ref()
    {
        let _ = tx.unbounded_send(());
    }
}

/// One dock's thin state.
struct MonThin {
    mon: MonId,
    /// The facts (the setting, a maximised window seen, near, open) and the two rules; every sequence of them is tested in rf_win.
    model: Model,
    /// Where "near" is, from the last layout.
    zone: Option<Zone>,
    /// 1: the full dock, 0: the thin one. Starts full and settled.
    grow: Presence,
    /// Last seen maximized state, to give maximized/restore transitions a smoother 200 ms ease-out.
    last_maximized: bool,
    waker: Option<Task<()>>,
    wake_gen: u64,
}

impl MonThin {
    fn new(mon: MonId, enabled: bool, keep_thin_on_hover: bool) -> MonThin {
        let mut grow = Presence::new(plan::hover_duration(crate::settings::animations()));
        grow.enter(0);
        let mut model = Model::new();
        model.inputs.enabled = enabled;
        model.inputs.keep_thin_on_hover = keep_thin_on_hover;
        MonThin { mon, model, zone: None, grow, last_maximized: false, waker: None, wake_gen: 0 }
    }
}

struct ThinHost {
    mons: Vec<MonThin>,
    /// The thin-dock setting (`dock_thin_when_maximized`) is on.
    enabled: bool,
    /// The dock stays thin under the pointer while a maximised window stands on its band.
    keep_thin_on_hover: bool,
    /// Either the thin dock OR the maximised backdrop needs maximised-window tracking (`ZoomWatch`).
    watch_maximized: bool,
    /// True after `watch_maximized` turns on until the first `read_maximized` walk completes (`apply_maximized`), so
    /// `band_backdrop` holds its active state while the initial walk runs (issue 1065).
    first_read_pending: bool,
    /// The Dock's style is one bar (`dock_backdrop_always` with a backdrop chosen): every dock counts as having a window on its band, so
    /// the middle island is as thin as the bar. Prasad on Discord, 2026-12-12: with the bar always there and no window maximised, the
    /// middle island stayed at its full height inside the thin bar and its rounded ends stood out of it ("you can see the difference
    /// in the tool bar and real bar line"); with a window maximised it was thin and there was no step.
    one_bar: bool,
    t0: Instant,
    watch: Option<ZoomWatch>,
    reading: bool,
    read_again: bool,
    poll_alive: bool,
    poller: Option<Task<()>>,
}

impl Global for ThinHost {}

impl ThinHost {
    fn now_ms(&self) -> u64 {
        self.t0.elapsed().as_millis() as u64
    }

    fn mon(&self, mon: MonId) -> Option<&MonThin> {
        self.mons.iter().find(|m| m.mon == mon)
    }

    fn mon_mut(&mut self, mon: MonId) -> Option<&mut MonThin> {
        self.mons.iter_mut().find(|m| m.mon == mon)
    }
}

fn me(cx: &mut App) -> Option<&mut ThinHost> {
    if cx.has_global::<ThinHost>() { Some(cx.global_mut::<ThinHost>()) } else { None }
}

// ---------------------------------------------------------------- what the middle island's view asks

/// How thin the middle island of this dock is at this moment (the full dock when the feature never made it thin).
pub fn squeeze(mon: MonId, cx: &App) -> Squeeze {
    cx.try_global::<ThinHost>().and_then(|h| h.mon(mon).map(|m| Squeeze::at(m.grow.value(h.now_ms())))).unwrap_or(Squeeze::FULL)
}

/// Whether this maximised dock is set to stay thin under the pointer while its icon magnification remains active.
/// Whether a thin middle island sets its icons close together (`dock_compact_when_thin`). The middle island kept as low as the side
/// islands (`dock_middle_low`) always does: it never grows, so the room left between its icons for the magnified ones stayed empty
/// for good (the user, 2026-12-21: "in this mode only, no such gaps between the icons").
pub fn compact_wanted(s: &Settings) -> bool {
    s.dock_compact_when_thin || s.dock_middle_low
}

pub fn keep_thin_on_hover(mon: MonId, cx: &App) -> bool {
    cx.try_global::<ThinHost>().and_then(|h| h.mon(mon).map(|m| m.model.inputs.keep_thin_on_hover)).unwrap_or(false)
}

/// The island is growing or shrinking: another frame is wanted.
pub fn animating(mon: MonId, cx: &App) -> bool {
    cx.try_global::<ThinHost>().and_then(|h| h.mon(mon).map(|m| !m.grow.settled(h.now_ms()))).unwrap_or(false)
}

/// Whether a maximised (or edge-docked) window is currently seen on this monitor.
pub fn is_maximized_on(mon: MonId, cx: &App) -> bool {
    cx.try_global::<ThinHost>().and_then(|h| h.mon(mon).map(|m| m.model.inputs.maximized)).unwrap_or(false)
}

/// Whether a window the user can see is maximised on this monitor (a window only docked to the band does not count).
pub fn is_zoomed_on(mon: MonId, cx: &App) -> bool {
    cx.try_global::<ThinHost>().and_then(|h| h.mon(mon).map(|m| m.model.inputs.zoomed)).unwrap_or(false)
}

/// Whether the initial maximised-window walk after enabling tracking is still in flight (issue 1065).
pub fn is_read_pending(cx: &App) -> bool {
    cx.try_global::<ThinHost>().is_some_and(|h| h.first_read_pending)
}

/// The band the dock reserves is the thin one right now. The band is the home dock's.
pub fn band_is_thin(cx: &App) -> bool {
    band_is_thin_on(MonId::HOME, cx)
}

/// The band the dock on this monitor reserves is the thin one right now: the setting is on (every dock's band follows it alone). Asked
/// before the thin dock has started (the host sets its first band earlier), the answer is the setting's too, so that the first band is
/// the one that stays and no window is moved twice at the dock's start.
pub fn band_is_thin_on(_mon: MonId, cx: &App) -> bool {
    match cx.try_global::<ThinHost>() {
        Some(h) => h.enabled,
        None => cx.try_global::<Settings>().is_some_and(|s| s.dock_thin_when_maximized),
    }
}

/// The picture of a frame of the middle island at this squeeze: the glass lowers its top edge and keeps its bottom edge, the icons
/// shrink around their own centres (so the island is as wide as it was and nothing beside it moves), the rest is
/// `plan::picture`'s. At the full squeeze it IS `plan::picture`.
pub fn picture(frame: &Frame, slots: &[Slot], margins: [f32; 4], baseline: f32, sq: &Squeeze) -> DockPicture {
    let full = plan::picture(frame, slots, margins, baseline);
    if sq.is_full() {
        return full;
    }
    let mt = margins[1];
    let glass = [full.glass[0], mt + MIDDLE_HEIGHT - sq.glass_h, full.glass[2], sq.glass_h];
    let items: Vec<(f32, f32)> = slots
        .iter()
        .zip(&full.items)
        .map(|(s, &(x, w))| match s {
            Slot::Icon => {
                let w2 = w * sq.icon;
                (x + (w - w2) / 2.0, w2)
            }
            Slot::Separator => (x, w),
        })
        .collect();
    let bottom = mt + MIDDLE_HEIGHT - baseline;
    let out_of_glass = slots.iter().zip(&items).filter(|(s, _)| **s == Slot::Icon).map(|(_, &(x, w))| [x, bottom - w, w, w]).filter(|b| b[1] < glass[1]).collect();
    DockPicture { glass, items, out_of_glass }
}

/// The glass and icons contract together around the centre using the same squeeze as the height animation.
pub fn compact_picture(frame: &Frame, slots: &[Slot], margins: [f32; 4], baseline: f32, sq: &Squeeze) -> DockPicture {
    if sq.is_full() {
        return plan::picture(frame, slots, margins, baseline);
    }
    let compact = sq.compact_frame(frame, slots);
    let mut pic = plan::picture(&compact, slots, margins, baseline);
    let bottom = pic.glass[1] + pic.glass[3];
    pic.glass[1] = bottom - sq.glass_h;
    pic.glass[3] = sq.glass_h;
    let foot = bottom - baseline;
    pic.out_of_glass = slots.iter().zip(&pic.items).filter(|(s, _)| **s == Slot::Icon).map(|(_, &(x, w))| [x, foot - w, w, w]).filter(|b| b[1] < pic.glass[1]).collect();
    pic
}

/// Keep the hover-entry area in step with the compact row. The expanded hover area stays wide to prevent flicker during growth.
pub fn set_entry_width(mon: MonId, width_px: Option<f32>, cx: &mut App) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let Some(full) = host::visible_glass_rect_on(mon, Kind::Middle, cx) else { return };
    let full = rf_win::dock::layout::edge_axes(full, host::dock_edge(cx));
    if let Some(zone) = me(cx).and_then(|h| h.mon_mut(mon)).and_then(|m| m.zone.as_mut()) {
        zone.set_entry_width(full, width_px.map_or(full.width(), |width| width.round() as i32));
    }
}

/// The glass rectangle in device px for a squeeze that is not full: the bottom edge stays (`bottom_px`), the height is the thin one at
/// the thin end (exactly the side islands' pixels) and the full one (`full_h_px`) at the other.
pub fn fit_glass(glass_px: &mut [f32; 4], bottom_px: f32, sq: &Squeeze, unit: f32, full_h_px: f32) {
    if sq.is_full() {
        return;
    }
    let h = rf_win::dock::thin::glass_height_px(sq, unit, full_h_px);
    glass_px[3] = h;
    glass_px[1] = bottom_px - h;
}

// ---------------------------------------------------------------- the host's calls

/// At the dock's start, after the host exists.
pub fn start(cx: &mut App) {
    if cx.has_global::<ThinHost>() {
        return;
    }
    let (tx, mut rx) = unbounded::<()>();
    *KICK.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx);
    let mons: Vec<MonThin> = host::dock_monitors(cx).into_iter().map(|(id, _)| MonThin::new(id, false, false)).collect();
    log::info!("dock: the thin dock starts with docks {:?}", mons.iter().map(|m| m.mon.0).collect::<Vec<_>>());
    cx.set_global(ThinHost {
        mons,
        enabled: false,
        keep_thin_on_hover: false,
        watch_maximized: false,
        first_read_pending: false,
        one_bar: false,
        // (a clock that started long ago: the full dock is settled, not just arrived)
        t0: Instant::now().checked_sub(Duration::from_secs(5)).unwrap_or_else(Instant::now),
        watch: None,
        reading: false,
        read_again: false,
        poll_alive: false,
        poller: None,
    });
    cx.spawn(async move |cx| {
        while rx.next().await.is_some() {
            cx.update(read_maximized);
        }
    })
    .detach();
    layout_applied(cx);
    on_settings(cx);
}

/// The dock ends.
pub fn shutdown(cx: &mut App) {
    ENABLED.store(false, Ordering::Relaxed);
    *KICK.lock().unwrap_or_else(|p| p.into_inner()) = None;
    if cx.has_global::<ThinHost>() {
        cx.remove_global::<ThinHost>();
    }
}

/// The docks of the host changed (a monitor's dock came or went): each dock has a thin state of its own.
pub fn docks_changed(cx: &mut App) {
    if !cx.has_global::<ThinHost>() {
        return;
    }
    let ids: Vec<MonId> = host::dock_monitors(cx).into_iter().map(|(id, _)| id).collect();
    let Some(h) = me(cx) else { return };
    let enabled = h.enabled;
    let keep_thin_on_hover = h.keep_thin_on_hover;
    let watch_maximized = h.watch_maximized;
    h.mons.retain(|m| ids.contains(&m.mon));
    let have: Vec<MonId> = h.mons.iter().map(|m| m.mon).collect();
    for id in rf_win::dock::monitors::new_ids(&have, &ids) {
        h.mons.push(MonThin::new(id, enabled, keep_thin_on_hover));
    }
    log::info!("dock: the thin dock follows docks {:?}", h.mons.iter().map(|m| m.mon.0).collect::<Vec<_>>());
    layout_applied(cx);
    if watch_maximized {
        // (the new dock's monitor may have a maximised window already)
        read_maximized(cx);
    }
}

/// The settings were read: follow the thin-dock and maximised-backdrop switches.
pub fn on_settings(cx: &mut App) {
    let (want_thin, keep_thin_on_hover, want_backdrop, one_bar) = cx.try_global::<Settings>().map_or((false, false, false, false), |s| {
        // (task buttons live in the thin bar: the bar is thin with them whatever the thin-dock switch says)
        // ("Orta ada yan adalar kadar alçak": the thin dock with a window always on the band, as in the one bar, and no growing under
        // the pointer)
        (
            s.dock_thin_when_maximized || titles_wanted(s) || s.dock_middle_low,
            (s.dock_thin_when_maximized && s.dock_keep_thin_on_hover) || s.dock_middle_low,
            s.dock_maximized_backdrop.needs_maximized_watch(s.dock_backdrop_always, s.dock_backdrop_hide_maximized),
            ((s.dock_backdrop_always || s.dock_backdrop_hide_maximized) && s.dock_maximized_backdrop.is_on()) || s.dock_middle_low,
        )
    });
    let want_watch = want_thin || want_backdrop;
    let Some(h) = me(cx) else { return };
    if h.enabled == want_thin && h.keep_thin_on_hover == keep_thin_on_hover && h.watch_maximized == want_watch && h.one_bar == one_bar {
        return;
    }
    h.one_bar = one_bar;
    let was_thin = h.enabled;
    h.keep_thin_on_hover = keep_thin_on_hover;
    let was_watch = h.watch_maximized;
    h.enabled = want_thin;
    h.watch_maximized = want_watch;
    for m in &mut h.mons {
        m.model.inputs.enabled = want_thin;
        m.model.inputs.keep_thin_on_hover = keep_thin_on_hover;
    }
    ENABLED.store(want_watch, Ordering::Relaxed);
    if want_watch && !was_watch {
        h.first_read_pending = true;
        // (the watch starts its thread and returns: the UI thread does not wait for it)
        h.watch = ZoomWatch::start(task_changed).map_err(|e| log::warn!("dock: cannot watch window placement: {e:#}")).ok();
    } else if !want_watch && was_watch {
        h.first_read_pending = false;
        h.watch = None;
        for m in &mut h.mons {
            m.model.inputs.maximized = false;
            m.model.inputs.near = false;
        }
    }
    if want_thin {
        read_maximized(cx);
        reevaluate_all(cx);
        return;
    }
    if was_thin {
        // thin dock turned off: restore full dock and bands at once
        h.poller = None;
        h.poll_alive = false;
        let (mut home, mut other) = (false, false);
        for m in &mut h.mons {
            let thin_band = m.model.switch_off();
            home |= thin_band && m.mon.is_home();
            other |= thin_band && !m.mon.is_home();
        }
        reevaluate_all(cx);
        // the full bands are back: the home dock's is the desktop toolbar's, a second monitor's is told to the host that holds the taskbar hidden
        if home {
            host::apply_reserve(cx);
        }
        if other {
            host::apply_secondary_bands(cx);
        }
    }
    if want_watch {
        read_maximized(cx);
    }
}

/// The host's layout was worked out (or worked out again): "near" is worked out from the new rectangles.
pub fn layout_applied(cx: &mut App) {
    if !cx.has_global::<ThinHost>() {
        return;
    }
    let ids: Vec<MonId> = cx.global::<ThinHost>().mons.iter().map(|m| m.mon).collect();
    for id in ids {
        let zone = zone_now(id, cx);
        // (a rectangle that cannot be read for a moment does not take the last good zone away: the pointer resting on the dock would be
        // judged away at the next look)
        if let Some(h) = me(cx)
            && zone.is_some()
            && let Some(m) = h.mon_mut(id)
        {
            m.zone = zone;
        }
    }
}

fn zone_now(mon: MonId, cx: &App) -> Option<Zone> {
    let full = host::visible_glass_rect_on(mon, Kind::Middle, cx)?;
    let (left, right) = (host::visible_glass_rect_on(mon, Kind::Left, cx)?, host::visible_glass_rect_on(mon, Kind::Right, cx)?);
    let unit = host::dock_unit_on(mon, cx)?;
    let monitor = host::dock_monitors(cx).into_iter().find(|(id, _)| *id == mon)?.1.rect;
    let edge = host::dock_edge(cx);
    let axes = |r| rf_win::dock::layout::edge_axes(r, edge);
    Some(rf_win::dock::thin::zone(axes(full), axes(left), axes(right), axes(monitor), unit))
}

/// The pointer is on this dock's island (its mouse events say so): the cursor is looked at now, without waiting for the poller's
/// next turn. It does not make the dock near by itself any more: a pointer that only crosses the thin dock is on the island for a
/// moment too, and the dock grew for it (`rf_win::dock::thin::Intent`: it has to come to rest, or press).
pub fn pointer_on_island(mon: MonId, cx: &mut App) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let Some(h) = me(cx) else { return };
    let Some(m) = h.mon_mut(mon) else { return };
    if m.model.inputs.enabled && m.model.inputs.maximized && !m.model.inputs.near {
        let _ = poll(cx);
    }
}

// ---------------------------------------------------------------- the work

/// What a walk asks: each dock, its monitor, and the full glass a docked window is measured against (`host::full_glass_span_on`: the
/// middle island's, and the side islands' too when they are as tall as it).
fn what_to_ask(cx: &mut App) -> Vec<(MonId, isize, Option<rf_win::dock::layout::Rect>, rf_win::dock::layout::DockEdge)> {
    host::dock_monitors(cx).into_iter().map(|(id, m)| (id, m.handle, host::full_glass_span_on(id, cx), host::dock_edge(cx))).collect()
}

/// A walk over the windows, off the UI thread; at most one at a time. One question for each dock's monitor.
fn read_maximized(cx: &mut App) {
    let Some(h) = me(cx) else { return };
    if !h.watch_maximized {
        return;
    }
    if h.reading {
        h.read_again = true;
        return;
    }
    h.reading = true;
    cx.spawn(async move |cx| {
        loop {
            // (asked anew for every walk: a dock may have come, gone or changed its size since the last one)
            let asked = cx.update(what_to_ask);
            let seen: Vec<(MonId, bool, bool)> = cx
                .background_executor()
                .spawn(async move {
                    asked
                        .into_iter()
                        .map(|(id, handle, glass, edge)| {
                            // (the home dock follows the primary monitor, whichever handle it has now)
                            let handle = if id.is_home() { rf_win::dock::primary_monitor().map_or(handle, |p| p.handle) } else { handle };
                            let (on_band, zoomed) = zoomwatch::band_on_edge(handle, glass, edge);
                            (id, on_band, zoomed)
                        })
                        .collect()
                })
                .await;
            if !cx.update(|cx| apply_maximized(seen, cx)) {
                break;
            }
            cx.background_executor().timer(Duration::from_millis(READ_GAP_MS)).await;
        }
    })
    .detach();
}

/// The answer of a walk. True: events came meanwhile, walk again.
fn apply_maximized(seen: Vec<(MonId, bool, bool)>, cx: &mut App) -> bool {
    let Some(h) = me(cx) else { return false };
    let again = std::mem::take(&mut h.read_again);
    if !again || !h.watch_maximized {
        h.reading = false;
    }
    if !h.watch_maximized {
        return false;
    }
    let was_initial = std::mem::replace(&mut h.first_read_pending, false);
    let thin_on = h.enabled;
    let one_bar = h.one_bar;
    let mut changed = Vec::new();
    for (id, now, zoomed) in seen {
        // (the one-bar style: as if a window stood on every band, see `ThinHost::one_bar`)
        let now = now || one_bar;
        // (at info, and a dock the walk asked about but that has no thin state of its own at warn: on a second monitor the thin dock and
        // the one bar did not follow a maximised window that the walk itself does find, 2026-12-12, and this is where the two part)
        let Some(m) = h.mon_mut(id) else {
            log::warn!("dock: the walk asked about dock {} but the thin dock keeps no state for it", id.0);
            continue;
        };
        if m.model.inputs.maximized != now {
            m.model.inputs.maximized = now;
            if !now {
                m.model.inputs.near = false;
            }
            log::info!("dock: a window on the band is {} on the monitor of dock {}", if now { "there" } else { "gone" }, id.0);
            changed.push(id);
        }
        // (the bar's switch: a window only docked to the band is not a maximised one)
        if m.model.inputs.zoomed != zoomed {
            m.model.inputs.zoomed = zoomed;
            log::info!("dock: a maximised window is {} on the monitor of dock {}", if zoomed { "there" } else { "gone" }, id.0);
            if !changed.contains(&id) {
                changed.push(id);
            }
        }
    }
    if !changed.is_empty() || was_initial {
        if !changed.is_empty() && thin_on {
            sync_poller(cx);
            for id in changed {
                reevaluate(id, cx);
            }
        }
        super::band_backdrop::refresh(cx);
    }
    again
}

/// The cursor is looked at while, and only while, a dock can be thin: a window stands on its band (`Model::needs_polling`).
fn sync_poller(cx: &mut App) {
    let Some(h) = me(cx) else { return };
    let wanted = h.mons.iter().any(|m| m.model.needs_polling());
    if !wanted {
        h.poller = None;
        h.poll_alive = false;
        return;
    }
    if h.poll_alive {
        return;
    }
    h.poll_alive = true;
    let task = cx.spawn(async move |cx| {
        let mut wait = POLL_MS;
        loop {
            cx.background_executor().timer(Duration::from_millis(wait)).await;
            match cx.update(poll) {
                Some(next) => wait = next,
                None => break,
            }
        }
    });
    if let Some(h) = me(cx) {
        h.poller = Some(task);
    }
}

/// One look at the cursor and at what is open. Gives the time to the next look (ms); `None`: nothing more to look at.
fn poll(cx: &mut App) -> Option<u64> {
    let pointer = zoomwatch::pointer().map(|(x,y,down)| if host::vertical(cx) { (y,x,down) } else { (x,y,down) });
    let open = open_anything(cx);
    let active = host::active(cx);
    let h = me(cx)?;
    if !h.mons.iter().any(|m| m.model.needs_polling()) {
        h.poll_alive = false;
        return None;
    }
    let button = pointer.is_some_and(|(_, _, down)| down);
    let now = h.now_ms();
    let mut waiting = false;
    let mut changed = Vec::new();
    for m in &mut h.mons {
        if !m.model.needs_polling() {
            continue;
        }
        // (no zone known: neither near nor away; no cursor position, as on a locked desktop: away)
        // (the thin glass to become near, the whole grown dock to stay near: see `Zone`)
        let near = m.model.inputs.near;
        // (task buttons do not grow: the pointer and an open panel leave the bar thin, see `TITLES`)
        let titles = window_titles();
        let inside = if titles { Some(false) } else { m.zone.map(|z| pointer.is_some_and(|(x, y, _)| z.holds(x, y, near))) };
        // (a panel, a menu or a preview keeps the dock it belongs to grown, and no other)
        // (a pointer over the thin glass is near only once it has come to rest there, or pressed: `thin::Intent`)
        let at = pointer.map(|(x, y, _)| (x, y));
        let (moved, waits) = m.model.observe_pointer(now, at, inside, button, !titles && open && active == m.mon, m.zone.map_or(0, |z| z.slack));
        waiting |= waits;
        if moved {
            changed.push(m.mon);
        }
    }
    for id in changed {
        reevaluate(id, cx);
    }
    Some(next_poll(waiting || cx.try_global::<ThinHost>().is_some_and(|h| h.mons.iter().any(|m| m.model.inputs.near))))
}

/// The time to the next look at the cursor: every frame while the pointer is at a dock (grown under it, or over the thin glass
/// and not yet at rest), else [`POLL_MS`].
fn next_poll(near: bool) -> u64 {
    if near { POLL_NEAR_MS } else { POLL_MS }
}

/// Something of the MIDDLE island is open: an app's menu, a hover preview, the island's own right-click menu. The panels of the side
/// islands (the hidden tray icons, the control centre, the calendar, Start...) do not count: they grow out of their own island, and the
/// thin middle island grew back to full size whenever one of them opened over a full-screen window (the dock
/// should not grow when the tray opens).
/// Whether an open middle-island popup (app menu, island menu, or hover preview) should grow a thin dock.
/// WHY (issue 2431): when "Keep thin on hover" is on, opening a right-click menu on the dock should not
/// grow the island and its icons back to full size.
fn popup_grows_thin(keep_thin: bool, app_menu_open: bool, island_menu_open: bool, hover_preview_shown: bool) -> bool {
    !keep_thin && (app_menu_open || island_menu_open || hover_preview_shown)
}

fn open_anything(cx: &App) -> bool {
    let keep_thin = cx.try_global::<Settings>().is_some_and(|s| (s.dock_thin_when_maximized && s.dock_keep_thin_on_hover) || s.dock_middle_low);
    popup_grows_thin(
        keep_thin,
        super::app_menu::is_open(cx),
        super::island_menu::is_open_on(host::Kind::Middle, cx),
        super::hover_preview::is_shown(cx),
    )
}

fn reevaluate_all(cx: &mut App) {
    let ids: Vec<MonId> = cx.try_global::<ThinHost>().map(|h| h.mons.iter().map(|m| m.mon).collect()).unwrap_or_default();
    for id in ids {
        reevaluate(id, cx);
    }
}

/// Works out thin or full and the band for one dock from the facts as they are now, starts the motion if the answer changed, sets the band
/// if its rule says so (the home dock's) and asks for a look at the next deadline.
fn reevaluate(mon: MonId, cx: &mut App) {
    let open = open_anything(cx) && host::active(cx) == mon;
    let Some(h) = me(cx) else { return };
    let now = h.now_ms();
    let Some(m) = h.mon_mut(mon) else { return };
    m.model.inputs.open = open;
    let look = m.model.look(now);
    log::debug!("dock: thin look of dock {}: {:?} -> thin {} (wake {:?})", mon.0, m.model.inputs, look.thin, look.wake_at);
    let maximized_transition = m.last_maximized != m.model.inputs.maximized;
    m.last_maximized = m.model.inputs.maximized;
    let mut motion = false;
    if look.thin == m.grow.is_in() {
        m.grow.set_duration(transition_duration(crate::settings::animations(), maximized_transition));
        if look.thin {
            m.grow.leave(now);
        } else {
            m.grow.enter(now);
        }
        motion = true;
    }
    // (the band follows the setting alone: it changes here only when the setting was switched on)
    let (band, wake) = (look.band, look.wake_at);
    m.wake_gen += 1;
    let gen_now = m.wake_gen;
    let waker = wake.map(|at| {
        let wait = Duration::from_millis(at.saturating_sub(now));
        cx.spawn(async move |cx| {
            cx.background_executor().timer(wait).await;
            cx.update(|cx| {
                if cx.try_global::<ThinHost>().and_then(|h| h.mon(mon)).is_some_and(|m| m.wake_gen == gen_now) {
                    reevaluate(mon, cx);
                }
            });
        })
    });
    if let Some(m) = me(cx).and_then(|h| h.mon_mut(mon)) {
        m.waker = waker;
    }
    if motion {
        // (a view that is being updated right now must not be updated again: after the current effects)
        cx.defer(move |cx| {
            if let Some(m) = host::middle_island_on(mon, cx) {
                m.update(cx, |_, cx| cx.notify());
            }
        });
    }
    if band.changed {
        log::info!("dock: the reserved band{} is now the {} one", if mon.is_home() { "" } else { " of a second monitor" }, if band.thin { "thin" } else { "full" });
        if mon.is_home() {
            host::apply_reserve(cx);
        } else {
            // (a second monitor's dock: the band is its own, and only the host that holds the taskbar hidden is told)
            host::apply_secondary_bands(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    // (explicit names: `super::*` would bring the toolkit's own `test` attribute along and shadow the standard one)
    use super::{ENABLED, MAXIMIZED_TRANSITION_MS, Ordering, Slot, Squeeze, compact_picture, fit_glass, picture, plan, popup_grows_thin, task_changed, titles_wanted, transition_duration};

    #[test]
    fn maximized_transition_uses_200ms_and_hover_keeps_160ms() {
        assert_eq!(transition_duration(true, true), MAXIMIZED_TRANSITION_MS);
        assert_eq!(transition_duration(true, false), plan::hover_duration(true));
        assert_eq!(transition_duration(false, true), 0);
        assert_eq!(transition_duration(false, false), 0);
    }
    use rf_win::dock::layout::{self, ICON_REST};
    use rf_win::dock::magnify::{self, Frame};

    #[test]
    fn window_titles_count_only_in_the_one_bar_at_the_bottom() {
        use crate::settings::{DockPosition, Settings};
        let mut one_bar = Settings { dock_window_titles: true, ..Default::default() };
        assert!(!titles_wanted(&one_bar), "separate islands: the icons as always");
        one_bar.set_dock_backdrop_always(true);
        assert!(titles_wanted(&one_bar));
        assert!(!titles_wanted(&Settings { dock_position: DockPosition::Right, ..one_bar.clone() }), "a dock on the right has no room for titles");
        assert!(!titles_wanted(&Settings { dock_window_titles: false, ..one_bar }));
    }

    const BASELINE: f32 = 12.0;

    fn row() -> (Vec<Slot>, Vec<(f32, f32)>, f32) {
        let slots = vec![Slot::Icon, Slot::Icon, Slot::Separator, Slot::Icon, Slot::Icon];
        let width = plan::middle_width_at_rest(4, 1);
        (slots.clone(), plan::rest_layout(&slots, width), width)
    }

    #[test]
    fn at_the_full_squeeze_the_picture_is_the_one_of_today() {
        let (slots, rest, width) = row();
        let margins = [44.0, 12.0, 44.0, 4.0];
        for frame in [Frame::at_rest(&rest, width), magnify::frame(&slots, &rest, width, 60.0, 1.0, magnify::Strength::Full, width + 80.0)] {
            assert_eq!(picture(&frame, &slots, margins, BASELINE, &Squeeze::FULL), plan::picture(&frame, &slots, margins, BASELINE));
        }
    }

    #[test]
    fn the_thin_picture_keeps_the_bottom_edge_and_centre_and_closes_the_gaps() {
        let (slots, rest, width) = row();
        let margins = [44.0, 12.0, 44.0, 4.0];
        let frame = Frame::at_rest(&rest, width);
        let full = compact_picture(&frame, &slots, margins, BASELINE, &Squeeze::FULL);
        let thin = compact_picture(&frame, &slots, margins, BASELINE, &Squeeze::at(0.0));
        let removed = 4.0 * (ICON_REST - rf_win::dock::thin::THIN_ICON);
        assert!((thin.glass[0] - full.glass[0] - removed / 2.0).abs() < 1e-4);
        assert!((thin.glass[2] - (full.glass[2] - removed)).abs() < 1e-4);
        assert_eq!(thin.glass[1] + thin.glass[3], full.glass[1] + full.glass[3]);
        assert_eq!(thin.glass[3], 48.0);
        for (slot, &(_, w)) in slots.iter().zip(&thin.items) {
            let expected = if *slot == Slot::Icon { rf_win::dock::thin::THIN_ICON } else { layout::SEPARATOR_WIDTH };
            assert!((w - expected).abs() < 1e-4);
        }
        for pair in thin.items.windows(2) {
            assert!((pair[1].0 - (pair[0].0 + pair[0].1) - layout::ICON_GAP).abs() < 1e-4);
        }
        assert!((thin.items[0].0 - thin.glass[0] - layout::DOCK_PADDING).abs() < 1e-4);
        let (last_x, last_w) = *thin.items.last().unwrap();
        assert!((thin.glass[0] + thin.glass[2] - last_x - last_w - layout::DOCK_PADDING).abs() < 1e-4);
        assert!(thin.out_of_glass.is_empty());
    }

    #[test]
    fn the_compact_row_expands_smoothly_with_the_height_at_every_step() {
        let (slots, rest, width) = row();
        let margins = [44.0, 12.0, 44.0, 4.0];
        let frame = Frame::at_rest(&rest, width);
        let mut last_width = 0.0;
        for step in 0..=100 {
            let sq = Squeeze::at(step as f32 / 100.0);
            let p = compact_picture(&frame, &slots, margins, BASELINE, &sq);
            assert!(p.glass[2] >= last_width - 1e-4);
            assert!((p.glass[0] + p.glass[2] / 2.0 - (margins[0] + width / 2.0)).abs() < 1e-4);
            assert!((p.glass[1] + p.glass[3] - (margins[1] + layout::MIDDLE_HEIGHT)).abs() < 1e-4);
            for pair in p.items.windows(2) {
                assert!((pair[1].0 - pair[0].0 - pair[0].1 - layout::ICON_GAP).abs() < 1e-3);
            }
            last_width = p.glass[2];
        }
        assert_eq!(last_width, width);
    }

    #[test]
    fn compaction_preserves_fitted_gaps_and_padding_with_magnification() {
        let (slots, _, natural_width) = row();
        let margins = [44.0, 12.0, 44.0, 4.0];
        for width in [natural_width, 160.0, 110.0] {
            let rest = plan::rest_layout(&slots, width);
            for step in 0..=20 {
                let sq = Squeeze::at(step as f32 / 20.0);
                let x = sq.rest_pointer_x(width * 0.7, width, &slots, &rest);
                let frame = magnify::frame(&slots, &rest, width, x, sq.bell(1.0), magnify::Strength::Full, width + 40.0);
                let full = plan::picture(&frame, &slots, margins, BASELINE);
                let actual = compact_picture(&frame, &slots, margins, BASELINE, &sq);
                assert!((actual.glass[0] + actual.glass[2] / 2.0 - full.glass[0] - full.glass[2] / 2.0).abs() < 1e-3);
                for (before, after) in full.items.windows(2).zip(actual.items.windows(2)) {
                    let old_gap = before[1].0 - before[0].0 - before[0].1;
                    let new_gap = after[1].0 - after[0].0 - after[0].1;
                    assert!((old_gap - new_gap).abs() < 1e-3);
                }
                assert!(actual.glass[2] <= full.glass[2] + 1e-3);
            }
        }
    }

    #[test]
    fn compact_zone_enters_only_under_the_visible_row_and_holds_the_full_row() {
        let full = layout::Rect::new(100, 200, 600, 272);
        let monitor = layout::Rect::new(0, 0, 800, 276);
        let mut zone = rf_win::dock::thin::zone(full, layout::Rect::default(), layout::Rect::default(), monitor, 1.0);
        zone.set_entry_width(full, 338);
        assert_eq!((zone.enter.left, zone.enter.right), (181, 519));
        assert!(zone.enters(350, 270));
        assert!(!zone.enters(110, 270));
        assert!(zone.contains(110, 270));
    }

    #[test]
    fn the_thin_picture_keeps_the_bottom_edge_the_width_and_every_icons_centre() {
        let (slots, rest, width) = row();
        let margins = [44.0, 12.0, 44.0, 4.0];
        let frame = Frame::at_rest(&rest, width);
        let full = plan::picture(&frame, &slots, margins, BASELINE);
        let thin = picture(&frame, &slots, margins, BASELINE, &Squeeze::at(0.0));
        // the glass: the same bottom edge, the same left edge and width, 48 high instead of 72
        assert_eq!(thin.glass[0], full.glass[0]);
        assert_eq!(thin.glass[2], full.glass[2]);
        assert_eq!(thin.glass[1] + thin.glass[3], full.glass[1] + full.glass[3]);
        assert_eq!(thin.glass[3], 48.0);
        for ((s, a), b) in slots.iter().zip(&full.items).zip(&thin.items) {
            match s {
                Slot::Icon => {
                    assert!((a.0 + a.1 / 2.0 - (b.0 + b.1 / 2.0)).abs() < 1e-4, "the centre moved: {a:?} {b:?}");
                    assert!((b.1 - rf_win::dock::thin::THIN_ICON).abs() < 1e-4, "an icon is THIN_ICON units thin");
                }
                Slot::Separator => assert_eq!(a, b),
            }
        }
        // nothing sticks out of the thin glass, and the icons stand inside it
        assert!(thin.out_of_glass.is_empty());
        let foot = thin.glass[1] + thin.glass[3] - BASELINE;
        for (s, &(_, w)) in slots.iter().zip(&thin.items) {
            if *s == Slot::Icon {
                assert!(foot - w >= thin.glass[1], "the icon's top is inside the glass");
            }
        }
    }

    #[test]
    fn a_point_on_a_thin_icon_stays_on_that_icon_all_through_the_growth() {
        // "the icon the user aims at stays under the pointer": the icons grow about their own centres and up from the same foot, so
        // every point of a thin icon is a point of the same icon at every moment of the growth, and at the end
        let (slots, rest, width) = row();
        let margins = [44.0, 12.0, 44.0, 4.0];
        let frame = Frame::at_rest(&rest, width);
        let rect = |sq: &Squeeze, ix: usize| {
            let p = picture(&frame, &slots, margins, BASELINE, sq);
            let (x, w) = p.items[ix];
            let foot = margins[1] + layout::MIDDLE_HEIGHT - BASELINE;
            (x, foot - w, x + w, foot)
        };
        for ix in [0usize, 1, 3, 4] {
            let (l0, t0, r0, b0) = rect(&Squeeze::at(0.0), ix);
            for k in 1..=20 {
                let (l, t, r, b) = rect(&Squeeze::at(k as f32 / 20.0), ix);
                assert!(l <= l0 + 1e-3 && t <= t0 + 1e-3 && r >= r0 - 1e-3 && (b - b0).abs() < 1e-3, "icon {ix} at step {k}: ({l},{t},{r},{b}) does not cover ({l0},{t0},{r0},{b0})");
            }
        }
    }

    #[test]
    fn the_icon_under_the_pointer_does_not_move_sideways_while_the_dock_grows() {
        // the pointer is over the third icon: its centre has the same x from the thin dock to the full one (the bell aside)
        let (slots, rest, width) = row();
        let margins = [44.0, 12.0, 44.0, 4.0];
        let frame = Frame::at_rest(&rest, width);
        let centre = |sq: &Squeeze| {
            let p = picture(&frame, &slots, margins, BASELINE, sq);
            p.items[3].0 + p.items[3].1 / 2.0
        };
        let at_thin = centre(&Squeeze::at(0.0));
        for k in 0..=20 {
            assert!((centre(&Squeeze::at(k as f32 / 20.0)) - at_thin).abs() < 1e-3, "step {k}");
        }
    }

    #[test]
    fn the_icon_the_pointer_aims_at_is_still_under_it_at_every_step_with_the_bell_coming_in() {
        // The real growth: the squeeze AND the magnification's bell (`Squeeze::bell`) come in together, the glass widens around the
        // island's centre and the icons beside the pointer swell. Whatever icon the pointer is over when the dock is thin is under it
        // at every step to the full dock, wherever on the icon it is (the pointer's x is in the frame's coordinates).
        let (slots, rest, width) = row();
        let margins = [44.0, 12.0, 44.0, 4.0];
        for ix in [0usize, 1, 3, 4] {
            let (rx, rw) = rest[ix];
            for frac in [0.1f32, 0.3, 0.5, 0.7, 0.9] {
                let pointer = rx + rw * frac;
                // (thin, the icon is 30/36 of its rest size around the same centre: the pointer is over it for frac within that)
                let thin_w = rw * Squeeze::at(0.0).icon;
                let thin_l = rx + (rw - thin_w) / 2.0;
                if pointer < thin_l || pointer > thin_l + thin_w {
                    continue;
                }
                for k in 0..=20 {
                    let sq = Squeeze::at(k as f32 / 20.0);
                    let frame = magnify::frame(&slots, &rest, width, pointer, sq.bell(1.0), magnify::Strength::Full, width + 80.0);
                    let p = picture(&frame, &slots, margins, BASELINE, &sq);
                    let (l, w) = (p.items[ix].0 - margins[0], p.items[ix].1);
                    assert!(pointer >= l - 1e-3 && pointer <= l + w + 1e-3, "icon {ix}, pointer at {frac} of it, step {k}: the icon spans {l}..{} and the pointer is at {pointer}", l + w);
                }
            }
        }
    }

    #[test]
    fn the_glass_in_device_px_is_exactly_the_side_islands_when_thin_and_the_layouts_when_full() {
        for (unit, full_px) in [(1.0, 72.0), (1.25, 90.0), (1.5, 108.0), (0.85, 61.0), (1.4 * 1.1, 111.0)] {
            let bottom = 1000.0;
            let thin = Squeeze::at(0.0);
            let mut g = [10.0, bottom - full_px, 400.0, full_px];
            fit_glass(&mut g, bottom, &thin, unit, full_px);
            assert_eq!(g[3], layout::px(layout::SIDE_HEIGHT, unit) as f32, "unit {unit}");
            assert_eq!(g[1] + g[3], bottom);
            // full: untouched
            let mut f = [10.0, bottom - full_px, 400.0, full_px];
            fit_glass(&mut f, bottom, &Squeeze::FULL, unit, full_px);
            assert_eq!(f, [10.0, bottom - full_px, 400.0, full_px]);
            // in between: monotonic, bottom fixed
            let mut last = g[3];
            // (at 1.0 the squeeze is the full one and the glass is not touched at all)
            for k in 1..10 {
                let mut m = [10.0, 0.0, 400.0, 0.0];
                fit_glass(&mut m, bottom, &Squeeze::at(k as f32 / 10.0), unit, full_px);
                assert!(m[3] >= last - 1e-3 && m[3] <= full_px + 1e-3);
                assert!((m[1] + m[3] - bottom).abs() < 1e-3);
                last = m[3];
            }
        }
    }

    #[test]
    fn the_thin_icons_are_a_part_of_the_rest_size() {
        assert!((Squeeze::at(0.0).icon * ICON_REST - rf_win::dock::thin::THIN_ICON).abs() < 1e-4);
    }

    #[test]
    fn the_setting_is_on_by_default_and_a_file_from_before_it_reads_as_on_and_off_is_kept() {
        use crate::settings::Settings;
        assert!(Settings::default().dock_thin_when_maximized);
        assert!(Settings::parse_lenient_pub("theme = \"dark\"
").unwrap().dock_thin_when_maximized);
        let off = Settings { dock_thin_when_maximized: false, ..Default::default() };
        let back = Settings::parse_lenient_pub(&toml::to_string_pretty(&off).unwrap()).unwrap();
        assert!(!back.dock_thin_when_maximized);
        assert!(Settings::parse_lenient_pub("dock_thin_when_maximized = 3
").unwrap().dock_thin_when_maximized, "a wrong value falls back to the default");
    }

    #[test]
    fn compact_layout_is_off_by_default_and_round_trips() {
        use crate::settings::Settings;
        assert!(!Settings::default().dock_compact_when_thin);
        assert!(!Settings::parse_lenient_pub("dock_thin_when_maximized = true").unwrap().dock_compact_when_thin);
        let on = Settings { dock_compact_when_thin: true, ..Default::default() };
        let back = Settings::parse_lenient_pub(&toml::to_string_pretty(&on).unwrap()).unwrap();
        assert!(back.dock_compact_when_thin);
        // the middle island as low as the side islands is always compact; neither switch alone changes the other's value
        assert!(super::compact_wanted(&Settings { dock_middle_low: true, ..Default::default() }));
        assert!(super::compact_wanted(&on));
        assert!(!super::compact_wanted(&Settings::default()));
    }

    #[test]
    fn a_dock_with_the_setting_off_has_no_news_to_tell() {
        // nothing is listening: the call returns, and nothing is left behind
        ENABLED.store(false, Ordering::Relaxed);
        task_changed();
    }

    #[test]
    fn right_click_menus_do_not_grow_the_dock_when_keep_thin_on_hover_is_on() {
        // issue 2431: with keep_thin_on_hover off, any middle-island popup grows the thin bar
        assert!(!popup_grows_thin(false, false, false, false));
        assert!(popup_grows_thin(false, true, false, false));
        assert!(popup_grows_thin(false, false, true, false));
        assert!(popup_grows_thin(false, false, false, true));
        // with keep_thin_on_hover on, neither menus nor hover previews grow the thin bar
        assert!(!popup_grows_thin(true, true, false, false));
        assert!(!popup_grows_thin(true, false, true, false));
        assert!(!popup_grows_thin(true, false, false, true));
        assert!(!popup_grows_thin(true, true, true, true));
    }
}
