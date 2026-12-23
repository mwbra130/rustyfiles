//! Full-edge backdrop behind the Dock's floating islands when space is reserved and a maximised window is on that monitor (or always
//! one bar when `dock_backdrop_always` is enabled).
//!
//! * `MergeBar`: liquid HyperGlass bar that stretches smoothly from the middle island's rounded, bordered glass over 520 ms,
//!   dissolving the left and right islands' facing inner borders and wiping their individual glasses pixel-by-pixel as its curved
//!   ends glide off the screen edges while filling the entire reserved band from pixel 0 to the last pixel with zero gaps or borders.
//! * `Blur`: borderless GPU frosted blur (`rf_win::glass`) expanding smoothly behind the floating islands on a fixed full-band window
//!   with smooth opacity fade (zero per-frame window resizes or DWM Acrylic stalls).
//! * `Solid`: seamless opaque theme-matched bar expanding smoothly behind the floating islands with hardware alpha fade.
//!
//! Animations are paced by hardware DWM VSync (`DwmFlush`) while a transition is in flight (0% idle CPU when settled), nothing runs
//! while the setting is `Off`, and right-clicking anywhere on an active backdrop opens the Dock's own menu (`island_menu`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures::StreamExt;
use gpui::*;
use rf_win::dock::band_backdrop::{
    self, Spec, Style, blur_under_weights, merge_bar_frame, morph_rect, pill_wipe_effects, to_local_shape,
};
use rf_win::dock::layout::{DockEdge, Rect};
use rf_win::glass::GlassEffects;

use super::host::{self, MonId};

const MERGE_MS: u64 = 520;
const ARM_TIMEOUT_MS: u64 = 220;
const DISARM_TIMEOUT_MS: u64 = 120;
const DISARM_SOLID_TICKS: u8 = 3;
const WATCH_EVERY: Duration = Duration::from_secs(2);

/// False from [`stop`] on: an update still waiting in the message loop must not recreate the windows.
static ON: AtomicBool = AtomicBool::new(false);
/// True while at least one monitor has an active animation; drives the hardware VSync pacer thread (0% idle CPU when false).
static VSYNC_ON: AtomicBool = AtomicBool::new(false);

/// Snapshot of one monitor's dock state read from `host.rs`.
#[derive(Clone, Copy, Debug)]
pub(super) struct MonInput {
    pub mon: MonId,
    pub wanted: bool,
    /// A full-screen app is currently in front on this monitor (islands hide immediately, so the backdrop hides in lockstep).
    pub fullscreen: bool,
    /// Auto hide has tucked this dock away. The bar hides with it at once and stands again when the dock comes up.
    pub tucked: bool,
    /// Full monitor rectangle (device px) used for a one-shot full-screen check when starting a retract.
    pub monitor_rect: Rect,
    pub read_pending: bool,
    pub style: Style,
    pub dark: bool,
    pub use_glass: bool,
    pub edge: DockEdge,
    pub band: Rect,
    pub left_glass: Option<Rect>,
    pub middle_glass: Option<Rect>,
    pub right_glass: Option<Rect>,
    pub left_win: Option<Rect>,
    pub middle_win: Option<Rect>,
    pub right_win: Option<Rect>,
    pub radius_px: f32,
    /// The app theme's `(fill_rgb, border_rgb)` for a solid bar while the One bar follows the app's theme (None: the system's tones).
    pub solid_theme: Option<(u32, u32)>,
    pub behind_hwnd: isize,
    pub middle_hwnd: isize,
}

#[derive(Clone, Copy, Debug)]
struct DisarmState {
    since: Instant,
    mid_seq: u64,
    post_ticks: u8,
    use_glass: bool,
}

struct MonAnim {
    mon: MonId,
    style: Style,
    /// Queued style when the user changes backdrop modes: the current backdrop retracts to 0.0 first before swapping (issue 1065).
    pending_style: Option<Style>,
    progress: f32,
    from: f32,
    target: f32,
    started: Instant,
    dur_ms: u64,
    /// Waiting briefly for a newly-attached GPU glass backdrop window (`MergeBar` or `Blur`) to present its first frame before sweeping.
    arming_since: Option<Instant>,
    /// Symmetric retract-end handoff for `MergeBar`: keeps the backdrop alive behind `middle_hwnd` after unclipping/unmerging it until
    /// the middle island presents its restored frame, preventing a split-second Dock disappearance (issue 1065).
    disarming: Option<DisarmState>,
    /// The bar was put away at once for a fullscreen program. When that program leaves and the bar is wanted it stands
    /// whole again at once instead of merging back while the islands already show (issue 2916).
    fullscreen_hidden: bool,
    last: MonInput,
}

impl MonAnim {
    fn new(input: MonInput, now: Instant) -> Self {
        Self {
            mon: input.mon,
            style: input.style,
            pending_style: None,
            progress: 0.0,
            from: 0.0,
            target: 0.0,
            started: now,
            dur_ms: 0,
            arming_since: None,
            disarming: None,
            fullscreen_hidden: false,
            last: input,
        }
    }

    fn is_active(&self) -> bool {
        self.arming_since.is_some() || self.disarming.is_some() || self.progress > 0.001
    }

    fn is_animating(&self) -> bool {
        self.arming_since.is_some() || self.disarming.is_some() || self.pending_style.is_some() || (self.progress - self.target).abs() > 0.001
    }

    fn uses_glass_surface(&self) -> bool {
        matches!(self.style, Style::MergeBar | Style::Blur) && self.last.use_glass
    }
}

struct BackdropHost {
    mons: Vec<MonAnim>,
    /// True after switching to Off while a backdrop is visible: retracts smoothly to 0.0 and then tears down `BackdropHost`.
    stopping: bool,
    anim_alive: bool,
    anim_task: Option<Task<()>>,
    _right_clicks: Task<()>,
    _slow: Task<()>,
}

impl Global for BackdropHost {}

fn me(cx: &mut App) -> Option<&mut BackdropHost> {
    if cx.has_global::<BackdropHost>() { Some(cx.global_mut::<BackdropHost>()) } else { None }
}

fn backdrop_duration(_style: Style, animations_on: bool) -> u64 {
    if animations_on { MERGE_MS } else { 0 }
}

fn smooth_alpha(progress: f32, fade_end: f32) -> f32 {
    let t = (progress / fade_end.max(0.001)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Per-island adaptive tone lock while GPU `Style::Blur` covers that island (issue 1065).
fn blur_island_tone_lock(use_glass: bool, weight: f32, dark: bool) -> Option<bool> {
    (use_glass && weight > 0.15).then_some(dark)
}

/// When switching backdrop styles while the current backdrop is visible, queue the incoming style and retract the current one first
/// so the outgoing backdrop plays its normal retract animation before the incoming one expands (issue 1065).
fn resolve_style_change(current: Style, incoming: Style, active: bool, animations_on: bool) -> (Style, Option<Style>) {
    if incoming == current {
        (current, None)
    } else if active && animations_on {
        (current, Some(incoming))
    } else {
        (incoming, None)
    }
}

fn inset_start_rect(start_raw: Rect, win_rect: Rect, radius_px: f32, edge: DockEdge) -> Rect {
    let inset = (radius_px * 0.5).round() as i32;
    match edge {
        DockEdge::Bottom => {
            let l = (start_raw.left + inset).min((start_raw.left + start_raw.right) / 2);
            let r = (start_raw.right - inset).max(l + 1);
            Rect::new(
                l.clamp(win_rect.left, win_rect.right),
                start_raw.top.clamp(win_rect.top, win_rect.bottom),
                r.clamp(win_rect.left, win_rect.right),
                start_raw.bottom.clamp(win_rect.top, win_rect.bottom),
            )
        }
        DockEdge::Right => {
            let t = (start_raw.top + inset).min((start_raw.top + start_raw.bottom) / 2);
            let b = (start_raw.bottom - inset).max(t + 1);
            Rect::new(
                start_raw.left.clamp(win_rect.left, win_rect.right),
                t.clamp(win_rect.top, win_rect.bottom),
                start_raw.right.clamp(win_rect.left, win_rect.right),
                b.clamp(win_rect.top, win_rect.bottom),
            )
        }
    }
}

/// Full-screen windows hide the Dock islands immediately (0 ms), so the backdrop hides in lockstep instead of
/// retracting over a game or full-screen video. Probes `probe_fullscreen` at most once when starting a retract,
/// catching the brief gap before the periodic full-screen poll updates `dock.fullscreen`.
fn should_hide_immediately(
    fullscreen: bool,
    want: f32,
    active: bool,
    target: f32,
    arming: bool,
    probe_fullscreen: impl FnOnce() -> bool,
) -> bool {
    if fullscreen {
        return true;
    }
    want <= 0.5 && active && (target > 0.5 || arming) && probe_fullscreen()
}

fn hide_immediately(entry: &mut MonAnim, inp: MonInput) {
    let next_style = entry.pending_style.take().unwrap_or(inp.style);
    entry.style = next_style;
    entry.progress = 0.0;
    entry.from = 0.0;
    entry.target = 0.0;
    entry.dur_ms = 0;
    entry.arming_since = None;
    entry.disarming = None;
    entry.fullscreen_hidden = inp.fullscreen;
    entry.last = MonInput { style: next_style, ..inp };
}

/// The first look after a fullscreen program leaves. A wanted bar stands whole at once so the dock comes back in the
/// shape it went away in. A bar that is not wanted forgets the fullscreen stay so its next merge is a real merge. While
/// the maximised read is still out the stay is remembered until that read says whether the bar is wanted.
fn stand_whole_after_fullscreen(entry: &mut MonAnim, want: f32, read_pending: bool) {
    if !entry.fullscreen_hidden {
        return;
    }
    if want > 0.5 {
        entry.fullscreen_hidden = false;
        entry.progress = 1.0;
        entry.from = 1.0;
        entry.target = 1.0;
        entry.dur_ms = 0;
        entry.arming_since = None;
        entry.disarming = None;
    } else if !read_pending {
        entry.fullscreen_hidden = false;
    }
}

fn step_linear(progress: &mut f32, from: f32, target: f32, started: Instant, dur_ms: u64, now: Instant) {
    if (*progress - target).abs() <= 0.001 {
        return;
    }
    if dur_ms == 0 {
        *progress = target;
        return;
    }
    let frac = (now.saturating_duration_since(started).as_secs_f32() * 1000.0 / dur_ms as f32).clamp(0.0, 1.0);
    *progress = from + (target - from) * frac;
    if frac >= 1.0 {
        *progress = target;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LifecycleAction {
    Start,
    Refresh,
    Stop,
    Nothing,
}

/// Nothing runs while the setting is Off (issue 1065): start the watch/right-click tasks only when enabled and tear them down when
/// switched back off.
fn lifecycle_action(want_on: bool, running: bool) -> LifecycleAction {
    match (want_on, running) {
        (true, false) => LifecycleAction::Start,
        (true, true) => LifecycleAction::Refresh,
        (false, true) => LifecycleAction::Stop,
        (false, false) => LifecycleAction::Nothing,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StopAction {
    RunActive,
    AnimateOut,
    StopNow,
}

/// Reconciles live inputs (`Some` = backdrop setting on, `None` = Off) against current retract/active state so no early `refresh`
/// call (e.g., from `apply_reloaded`, `request_layout`, or `thin`) can ever wipe `h.mons` before the Off retract animation plays
/// (issue 1065).
fn reconcile_stop_state(has_inputs: bool, stopping: bool, any_active: bool, animations_on: bool) -> StopAction {
    if has_inputs {
        StopAction::RunActive
    } else if stopping || (any_active && animations_on) {
        StopAction::AnimateOut
    } else {
        StopAction::StopNow
    }
}

pub(super) fn start(cx: &mut App) {
    on_settings(cx);
}

/// Starts, refreshes, or tears down the backdrop tasks when `dock_maximized_backdrop` or related dock settings change (issue 1065).
pub(super) fn on_settings(cx: &mut App) {
    let want_on = cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_maximized_backdrop.is_on());
    match lifecycle_action(want_on, cx.has_global::<BackdropHost>()) {
        LifecycleAction::Start => start_running(cx),
        LifecycleAction::Refresh => {
            if let Some(h) = me(cx) {
                h.stopping = false;
            }
            refresh(cx);
        }
        LifecycleAction::Stop => {
            let animate_out = crate::settings::animations()
                && cx.try_global::<BackdropHost>().is_some_and(|h| h.mons.iter().any(MonAnim::is_active));
            if animate_out {
                if let Some(h) = me(cx) {
                    h.stopping = true;
                }
                refresh(cx);
            } else {
                stop_live(cx);
            }
        }
        LifecycleAction::Nothing => {}
    }
}

fn start_running(cx: &mut App) {
    let (rc_tx, mut rc_rx) = futures::channel::mpsc::unbounded::<(u32, i32, i32)>();
    band_backdrop::on_right_click(move |mon, x, y| {
        let _ = rc_tx.unbounded_send((mon, x, y));
    });
    let right_clicks = cx.spawn(async move |cx| {
        while let Some((mon, x, y)) = rc_rx.next().await {
            cx.update(|cx| host::open_backdrop_menu(MonId(mon), x, y, cx));
        }
    });
    let slow = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(WATCH_EVERY).await;
            cx.update(refresh);
        }
    });
    ON.store(true, Ordering::Relaxed);
    cx.set_global(BackdropHost {
        mons: Vec::new(),
        stopping: false,
        anim_alive: false,
        anim_task: None,
        _right_clicks: right_clicks,
        _slow: slow,
    });
    refresh(cx);
}

fn stop_live(cx: &mut App) {
    ON.store(false, Ordering::Relaxed);
    VSYNC_ON.store(false, Ordering::Release);
    band_backdrop::clear_right_click();
    host::sync_island_effects(&[], cx);
    host::sync_merged_islands(&[], cx);
    if cx.has_global::<BackdropHost>() {
        drop(cx.remove_global::<BackdropHost>());
    }
    host::on_message_loop(cx, || {
        if !ON.load(Ordering::Relaxed) {
            band_backdrop::clear();
        }
    });
}

/// Synchronises backdrop windows, per-island progressive clip effects, and solid-mode hand-offs with the docks' current state.
pub(super) fn refresh(cx: &mut App) {
    if !cx.has_global::<BackdropHost>() {
        return;
    }
    // (the islands go opaque while the switch is on and a window is maximized: the bar's own glass would still look translucent)
    super::host::sync_plain(cx);
    let inputs = host::backdrop_inputs(cx);
    let animations_on = crate::settings::animations();
    let now = Instant::now();

    let step = 'step: {
        let Some(h) = me(cx) else { return };
        let mut tone_refresh = false;
        let action = reconcile_stop_state(inputs.is_some(), h.stopping, h.mons.iter().any(MonAnim::is_active), animations_on);

        match action {
            StopAction::StopNow => break 'step None,
            StopAction::AnimateOut => {
                h.stopping = true;
                for entry in &mut h.mons {
                    entry.pending_style = None;
                    advance_mon(entry, None, 0.0, animations_on, now, &mut tone_refresh);
                }
            }
            StopAction::RunActive => {
                h.stopping = false;
                let inputs = inputs.unwrap();
                let active_ids: Vec<MonId> = inputs.iter().map(|i| i.mon).collect();
                h.mons.retain(|m| active_ids.contains(&m.mon));

                for &inp in &inputs {
                    let entry = match h.mons.iter_mut().find(|m| m.mon == inp.mon) {
                        Some(e) => e,
                        None => {
                            h.mons.push(MonAnim::new(inp, now));
                            h.mons.last_mut().unwrap()
                        }
                    };

                    if inp.fullscreen || inp.tucked {
                        hide_immediately(entry, inp);
                        continue;
                    }

                    let (next_style, pending) = resolve_style_change(entry.style, inp.style, entry.is_active(), animations_on);
                    if next_style != entry.style {
                        entry.style = next_style;
                        entry.arming_since = None;
                        entry.disarming = None;
                        entry.progress = 0.0;
                        entry.from = 0.0;
                        entry.target = 0.0;
                    }
                    entry.pending_style = pending;

                    if entry.pending_style.is_some() {
                        // Keep the outgoing style, surface kind, and adaptive tone while retracting, refreshing only live geometry/hwnds.
                        let keep_style = entry.style;
                        let keep_glass = entry.last.use_glass;
                        let keep_dark = entry.last.dark;
                        entry.last = MonInput { style: keep_style, use_glass: keep_glass, dark: keep_dark, ..inp };
                    } else if inp.wanted || entry.is_active() {
                        entry.last = inp;
                    }

                    let want: f32 = if entry.pending_style.is_some() {
                        0.0
                    } else if inp.read_pending && entry.is_active() {
                        entry.target
                    } else if inp.wanted {
                        1.0
                    } else {
                        0.0
                    };
                    if should_hide_immediately(
                        inp.fullscreen,
                        want,
                        entry.is_active(),
                        entry.target,
                        entry.arming_since.is_some(),
                        || rf_win::dock::fullscreen::on_monitor(inp.monitor_rect),
                    ) {
                        hide_immediately(entry, inp);
                        // the probe found the fullscreen program before the poll did
                        entry.fullscreen_hidden = true;
                        continue;
                    }
                    stand_whole_after_fullscreen(entry, want, inp.read_pending);
                    log::debug!("dock: backdrop of dock {}: wanted {} want {want} progress {:.2} behind {:#x}", inp.mon.0, inp.wanted, entry.progress, inp.behind_hwnd);
                    advance_mon(entry, Some(inp), want, animations_on, now, &mut tone_refresh);
                }
            }
        }

        let mut specs = Vec::new();
        let mut handovers: Vec<(MonId, bool, bool, bool)> = Vec::new();
        let mut effects: Vec<(MonId, GlassEffects, GlassEffects, GlassEffects, [Option<bool>; 3])> = Vec::new();
        let mut need_anim = false;
        // the New Year's snow along each bar that is fully out (snow_strip.rs)
        let mut snow: Vec<super::snow_strip::Want> = Vec::new();

        for m in &h.mons {
            need_anim |= m.is_animating();
            let inp = m.last;
            let visible = m.is_active() && inp.behind_hwnd != 0;
            if visible && m.progress >= 0.999 && !m.is_animating() {
                snow.push(super::snow_strip::Want { mon: m.mon, band: inp.band, dark: inp.dark, behind: inp.behind_hwnd });
            }
            if !visible {
                effects.push((m.mon, GlassEffects::default(), GlassEffects::default(), GlassEffects::default(), [None; 3]));
                handovers.push((m.mon, false, false, false));
                continue;
            }

            let mut l_fx = GlassEffects::default();
            let mut m_fx = GlassEffects::default();
            let mut r_fx = GlassEffects::default();
            let mut handover = (false, false, false);
            let mut tone_locks = [None; 3];

            match m.style {
                Style::MergeBar => {
                    let win_rect = inp.band;
                    let start_raw = inp.middle_glass.unwrap_or(win_rect);
                    let start_rect = Rect::new(
                        start_raw.left.clamp(win_rect.left, win_rect.right),
                        start_raw.top.clamp(win_rect.top, win_rect.bottom),
                        start_raw.right.clamp(win_rect.left, win_rect.right),
                        start_raw.bottom.clamp(win_rect.top, win_rect.bottom),
                    );
                    let (bar_ltrb, radius_px, rim_edges) =
                        merge_bar_frame(start_rect, win_rect, inp.radius_px, inp.edge, m.progress);
                    let shape = to_local_shape(bar_ltrb, win_rect);
                    let active_wipe = m.arming_since.is_none() && m.disarming.is_none() && m.progress > 0.001;

                    let (pl, pm, pr) = pill_wipe_effects(
                        active_wipe,
                        bar_ltrb,
                        inp.radius_px,
                        inp.left_glass.zip(inp.left_win),
                        inp.middle_win,
                        inp.right_glass.zip(inp.right_win),
                        inp.edge,
                    );
                    if inp.use_glass {
                        l_fx = pl;
                        m_fx = pm;
                        r_fx = pr;
                    } else {
                        handover = (pl.clip_rect == Some([0.0; 4]), pm.clip_rect == Some([0.0; 4]), pr.clip_rect == Some([0.0; 4]));
                    }

                    specs.push(Spec {
                        mon: m.mon.0,
                        rect: win_rect,
                        edge: inp.edge,
                        style: m.style,
                        dark: inp.dark,
                        use_glass: inp.use_glass,
                        shape,
                        radius_px,
                        rim_edges,
                        alpha: 1.0,
                        solid_theme: inp.solid_theme,
                        behind_hwnd: inp.behind_hwnd,
                    });
                }
                Style::Blur => {
                    let win_rect = inp.band;
                    let start_raw = inp.middle_glass.unwrap_or(win_rect);
                    let start_rect = inset_start_rect(start_raw, win_rect, inp.radius_px, inp.edge);
                    let (bar_ltrb, radius_px) = morph_rect(start_rect, win_rect, inp.radius_px, 0.0, m.progress);
                    let shape = to_local_shape(bar_ltrb, win_rect);
                    let alpha = smooth_alpha(m.progress, 0.28);
                    if inp.use_glass {
                        let (lw, mw, rw) = blur_under_weights(bar_ltrb, alpha, inp.left_glass, inp.right_glass, inp.edge);
                        let dark_f = if inp.dark { 1.0 } else { 0.0 };
                        if lw > 0.0 {
                            l_fx.blur_under = lw;
                            l_fx.blur_under_dark = dark_f;
                        }
                        if mw > 0.0 {
                            m_fx.blur_under = mw;
                            m_fx.blur_under_dark = dark_f;
                        }
                        if rw > 0.0 {
                            r_fx.blur_under = rw;
                            r_fx.blur_under_dark = dark_f;
                        }
                        tone_locks = [
                            blur_island_tone_lock(true, lw, inp.dark),
                            blur_island_tone_lock(true, mw, inp.dark),
                            blur_island_tone_lock(true, rw, inp.dark),
                        ];
                    }
                    specs.push(Spec {
                        mon: m.mon.0,
                        rect: win_rect,
                        edge: inp.edge,
                        style: m.style,
                        dark: inp.dark,
                        use_glass: inp.use_glass,
                        shape,
                        radius_px,
                        rim_edges: [0.0; 4],
                        alpha,
                        solid_theme: inp.solid_theme,
                        behind_hwnd: inp.behind_hwnd,
                    });
                }
                Style::Solid => {
                    let win_rect = inp.band;
                    let start_raw = inp.middle_glass.unwrap_or(win_rect);
                    let start_rect = inset_start_rect(start_raw, win_rect, inp.radius_px, inp.edge);
                    let (bar_ltrb, radius_px) = morph_rect(start_rect, win_rect, inp.radius_px, 0.0, m.progress);
                    let shape = to_local_shape(bar_ltrb, win_rect);
                    let alpha = smooth_alpha(m.progress, 0.35);
                    specs.push(Spec {
                        mon: m.mon.0,
                        rect: win_rect,
                        edge: inp.edge,
                        style: m.style,
                        dark: inp.dark,
                        use_glass: false,
                        shape,
                        radius_px,
                        rim_edges: [0.0; 4],
                        alpha,
                        solid_theme: inp.solid_theme,
                        behind_hwnd: inp.behind_hwnd,
                    });
                }
            }

            effects.push((m.mon, l_fx, m_fx, r_fx, tone_locks));
            handovers.push((m.mon, handover.0, handover.1, handover.2));
        }

        let finished_stopping = h.stopping && !need_anim;
        Some((specs, handovers, effects, need_anim, finished_stopping, tone_refresh, snow))
    };

    let Some((specs, handovers, effects, need_anim, finished_stopping, tone_refresh, snow)) = step else {
        super::snow_strip::stop(cx);
        stop_live(cx);
        return;
    };
    super::snow_strip::sync(snow, cx);

    if finished_stopping {
        stop_live(cx);
        if tone_refresh {
            host::poll_tones_now(cx);
        }
        return;
    }

    host::sync_island_effects(&effects, cx);
    host::sync_merged_islands(&handovers, cx);

    host::on_message_loop(cx, move || {
        if ON.load(Ordering::Relaxed) {
            band_backdrop::sync(&specs);
        }
    });

    if tone_refresh {
        host::poll_tones_now(cx);
    }

    sync_animator(need_anim, cx);
}

fn advance_mon(entry: &mut MonAnim, live_inp: Option<MonInput>, want: f32, animations_on: bool, now: Instant, tone_refresh: &mut bool) {
    if want > 0.5 && entry.disarming.is_some() {
        entry.disarming = None;
    }

    if (want - entry.target).abs() > 0.001 {
        let dur = backdrop_duration(entry.style, animations_on);
        entry.target = want;
        entry.from = entry.progress;
        entry.dur_ms = dur;
        entry.started = now;
        if want > 0.5 && entry.uses_glass_surface() && entry.progress <= 0.001 {
            entry.arming_since = Some(now);
        } else {
            entry.arming_since = None;
        }
    }

    let prev_progress = entry.progress;
    if let Some(since) = entry.arming_since {
        if entry.target <= 0.5 {
            entry.arming_since = None;
        } else {
            let ready = band_backdrop::glass_ready(entry.mon.0)
                || now.saturating_duration_since(since).as_millis() as u64 >= ARM_TIMEOUT_MS;
            if ready {
                entry.arming_since = None;
                entry.from = 0.0;
                entry.started = now;
                entry.dur_ms = backdrop_duration(entry.style, animations_on);
                entry.progress = if entry.dur_ms == 0 { entry.target } else { 0.01 };
            }
        }
    } else if let Some(mut d) = entry.disarming {
        let timed_out = now.saturating_duration_since(d.since).as_millis() as u64 >= DISARM_TIMEOUT_MS;
        let done = if d.use_glass {
            if rf_win::glass::present_seq(entry.last.middle_hwnd) > d.mid_seq {
                d.post_ticks = d.post_ticks.saturating_add(1);
            }
            d.post_ticks >= 2 || timed_out
        } else {
            d.post_ticks = d.post_ticks.saturating_add(1);
            d.post_ticks >= DISARM_SOLID_TICKS || timed_out
        };
        entry.disarming = if done { None } else { Some(d) };
    } else {
        step_linear(&mut entry.progress, entry.from, entry.target, entry.started, entry.dur_ms, now);
        if prev_progress > 0.001 && entry.progress <= 0.001 && entry.target <= 0.001 {
            if entry.style == Style::MergeBar && entry.last.behind_hwnd != 0 {
                entry.disarming = Some(DisarmState {
                    since: now,
                    mid_seq: rf_win::glass::present_seq(entry.last.middle_hwnd),
                    post_ticks: 0,
                    use_glass: entry.last.use_glass,
                });
            } else if entry.style == Style::Solid {
                *tone_refresh = true;
            }
        }
    }

    // Once the outgoing style finishes retracting and disarming, swap to the queued style and expand cleanly.
    if !entry.is_active()
        && let Some(next_style) = entry.pending_style.take()
    {
        entry.style = next_style;
        if let Some(inp) = live_inp {
            entry.last = inp;
            if inp.wanted {
                let dur = backdrop_duration(next_style, animations_on);
                entry.target = 1.0;
                entry.from = 0.0;
                entry.dur_ms = dur;
                entry.started = now;
                if entry.uses_glass_surface() {
                    entry.arming_since = Some(now);
                }
            }
        }
    }
}

fn sync_animator(wanted: bool, cx: &mut App) {
    let Some(h) = me(cx) else { return };
    if !wanted {
        VSYNC_ON.store(false, Ordering::Release);
        h.anim_task = None;
        h.anim_alive = false;
        return;
    }
    if h.anim_alive {
        return;
    }
    h.anim_alive = true;
    VSYNC_ON.store(true, Ordering::Release);
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
    let _ = std::thread::Builder::new().name("dock-vsync".into()).spawn(move || {
        while VSYNC_ON.load(Ordering::Acquire) {
            band_backdrop::wait_vsync();
            if !VSYNC_ON.load(Ordering::Acquire) || tx.unbounded_send(()).is_err() {
                break;
            }
        }
    });
    let task = cx.spawn(async move |cx| {
        while rx.next().await.is_some() {
            // Coalesce any extra VSync ticks queued while the UI thread was busy
            while rx.try_recv().is_ok() {}
            let keep = cx.update(|cx| {
                if !cx.has_global::<BackdropHost>() {
                    return false;
                }
                refresh(cx);
                cx.try_global::<BackdropHost>().is_some_and(|h| h.anim_alive)
            });
            if !keep {
                break;
            }
        }
    });
    if let Some(h) = me(cx) {
        h.anim_task = Some(task);
    }
}

pub(super) fn stop(cx: &mut App) {
    super::snow_strip::stop(cx);
    let was_on = ON.swap(false, Ordering::Relaxed) || cx.has_global::<BackdropHost>();
    VSYNC_ON.store(false, Ordering::Release);
    if !was_on {
        return;
    }
    band_backdrop::clear_right_click();
    host::sync_island_effects(&[], cx);
    host::sync_merged_islands(&[], cx);
    if cx.has_global::<BackdropHost>() {
        drop(cx.remove_global::<BackdropHost>());
    }
    band_backdrop::clear();
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use rf_win::dock::layout::{DockEdge, Rect};

    use super::{
        DisarmState, LifecycleAction, MonAnim, MonInput, StopAction, Style, blur_island_tone_lock, hide_immediately,
        lifecycle_action, reconcile_stop_state, resolve_style_change, should_hide_immediately, smooth_alpha,
        stand_whole_after_fullscreen,
    };
    use crate::dock::host::MonId;

    fn sample_input(style: Style, wanted: bool, fullscreen: bool) -> MonInput {
        let band = Rect::new(0, 1380, 2560, 1440);
        MonInput {
            mon: MonId::HOME,
            wanted,
            fullscreen,
            tucked: false,
            monitor_rect: Rect::new(0, 0, 2560, 1440),
            read_pending: false,
            style,
            dark: true,
            use_glass: true,
            edge: DockEdge::Bottom,
            band,
            left_glass: None,
            middle_glass: Some(Rect::new(900, 1388, 1660, 1436)),
            right_glass: None,
            left_win: None,
            middle_win: Some(Rect::new(900, 1388, 1660, 1436)),
            right_win: None,
            radius_px: 14.0,
            solid_theme: None,
            behind_hwnd: 100,
            middle_hwnd: 200,
        }
    }

    #[test]
    fn backdrop_tasks_run_only_while_the_setting_is_on() {
        assert_eq!(lifecycle_action(false, false), LifecycleAction::Nothing);
        assert_eq!(lifecycle_action(true, false), LifecycleAction::Start);
        assert_eq!(lifecycle_action(true, true), LifecycleAction::Refresh);
        assert_eq!(lifecycle_action(false, true), LifecycleAction::Stop);
    }

    #[test]
    fn reconcile_stop_state_retracts_on_off_and_cancels_if_reenabled() {
        // Off while active with animations: retract smoothly instead of wiping monitors
        assert_eq!(reconcile_stop_state(false, false, true, true), StopAction::AnimateOut);
        // Already stopping while Off: continue animating out
        assert_eq!(reconcile_stop_state(false, true, true, true), StopAction::AnimateOut);
        assert_eq!(reconcile_stop_state(false, true, false, false), StopAction::AnimateOut);
        // Off while idle or with animations disabled: tear down immediately
        assert_eq!(reconcile_stop_state(false, false, false, true), StopAction::StopNow);
        assert_eq!(reconcile_stop_state(false, false, true, false), StopAction::StopNow);
        assert_eq!(reconcile_stop_state(false, false, false, false), StopAction::StopNow);
        // Re-enabled while stopping or active: resume active mode
        assert_eq!(reconcile_stop_state(true, true, true, true), StopAction::RunActive);
        assert_eq!(reconcile_stop_state(true, false, false, false), StopAction::RunActive);
    }

    #[test]
    fn switching_styles_retracts_active_backdrop_before_swapping() {
        // Active with animations: keep current style and queue incoming so outgoing retracts smoothly first
        assert_eq!(resolve_style_change(Style::MergeBar, Style::Solid, true, true), (Style::MergeBar, Some(Style::Solid)));
        // Changing back mid-retract clears the queue
        assert_eq!(resolve_style_change(Style::MergeBar, Style::MergeBar, true, true), (Style::MergeBar, None));
        // Idle or animations off: swap immediately
        assert_eq!(resolve_style_change(Style::MergeBar, Style::Solid, false, true), (Style::Solid, None));
        assert_eq!(resolve_style_change(Style::MergeBar, Style::Blur, true, false), (Style::Blur, None));
    }

    #[test]
    fn smooth_alpha_fades_cleanly_at_endpoints() {
        assert_eq!(smooth_alpha(0.0, 0.35), 0.0);
        assert_eq!(smooth_alpha(0.35, 0.35), 1.0);
        assert_eq!(smooth_alpha(1.0, 0.35), 1.0);
        let mid = smooth_alpha(0.175, 0.35);
        assert!((mid - 0.5).abs() < 0.01, "smoothstep midpoint: {mid}");
    }

    #[test]
    fn blur_island_tone_lock_gates_on_glass_and_coverage_threshold() {
        assert_eq!(blur_island_tone_lock(false, 0.0, true), None);
        assert_eq!(blur_island_tone_lock(false, 1.0, true), None);
        assert_eq!(blur_island_tone_lock(false, 1.0, false), None);

        assert_eq!(blur_island_tone_lock(true, 0.0, true), None);
        assert_eq!(blur_island_tone_lock(true, 0.15, true), None);
        assert_eq!(blur_island_tone_lock(true, 0.15, false), None);

        assert_eq!(blur_island_tone_lock(true, 0.16, true), Some(true));
        assert_eq!(blur_island_tone_lock(true, 0.16, false), Some(false));
        assert_eq!(blur_island_tone_lock(true, 1.0, true), Some(true));
        assert_eq!(blur_island_tone_lock(true, 1.0, false), Some(false));
    }

    #[test]
    fn fullscreen_hides_immediately_and_probes_only_on_retract_start() {
        let probes = std::cell::Cell::new(0u32);
        let count_probe = |ans: bool| {
            probes.set(probes.get() + 1);
            ans
        };

        // Known fullscreen always hides immediately without probing.
        assert!(should_hide_immediately(true, 0.0, true, 1.0, false, || count_probe(false)));
        assert!(should_hide_immediately(true, 1.0, true, 0.0, false, || count_probe(false)));
        assert_eq!(probes.get(), 0);

        // Steady/expanding, idle, or already mid-retract never probes on VSync frames.
        assert!(!should_hide_immediately(false, 1.0, true, 1.0, false, || count_probe(true)));
        assert!(!should_hide_immediately(false, 0.0, false, 0.0, false, || count_probe(true)));
        assert!(!should_hide_immediately(false, 0.0, true, 0.0, false, || count_probe(true)));
        assert_eq!(probes.get(), 0);

        // Transitioning into a retract probes once: hides immediately if a full-screen window is already there,
        // otherwise lets the normal retract animation run.
        assert!(should_hide_immediately(false, 0.0, true, 1.0, false, || count_probe(true)));
        assert!(!should_hide_immediately(false, 0.0, true, 1.0, false, || count_probe(false)));
        assert!(should_hide_immediately(false, 0.0, true, 0.0, true, || count_probe(true)));
        assert_eq!(probes.get(), 3);
    }

    #[test]
    fn hide_immediately_clears_active_animation_disarm_and_pending_style() {
        let now = Instant::now();
        let mut entry = MonAnim::new(sample_input(Style::MergeBar, true, false), now);
        entry.progress = 0.85;
        entry.from = 0.0;
        entry.target = 1.0;
        entry.dur_ms = 520;
        entry.arming_since = Some(now);
        entry.disarming = Some(DisarmState { since: now, mid_seq: 7, post_ticks: 1, use_glass: true });
        entry.pending_style = Some(Style::Blur);

        hide_immediately(&mut entry, sample_input(Style::MergeBar, false, true));

        assert!(!entry.is_active());
        assert!(!entry.is_animating());
        assert_eq!(entry.progress, 0.0);
        assert_eq!(entry.from, 0.0);
        assert_eq!(entry.target, 0.0);
        assert_eq!(entry.dur_ms, 0);
        assert!(entry.arming_since.is_none());
        assert!(entry.disarming.is_none());
        assert_eq!(entry.style, Style::Blur, "queued style settles cleanly while hidden");
        assert!(entry.pending_style.is_none());
        assert!(entry.last.fullscreen);
        assert!(entry.fullscreen_hidden);
    }

    #[test]
    fn a_wanted_bar_stands_whole_when_a_fullscreen_program_leaves() {
        let now = Instant::now();
        let mut entry = MonAnim::new(sample_input(Style::MergeBar, true, false), now);
        entry.progress = 1.0;
        entry.target = 1.0;
        hide_immediately(&mut entry, sample_input(Style::MergeBar, true, true));
        stand_whole_after_fullscreen(&mut entry, 1.0, false);
        assert_eq!(entry.progress, 1.0, "the bar is whole at once and the islands never stand alone");
        assert_eq!(entry.target, 1.0);
        assert!(!entry.is_animating());
        assert!(!entry.fullscreen_hidden);
    }

    #[test]
    fn an_unwanted_bar_forgets_the_fullscreen_stay() {
        let now = Instant::now();
        let mut entry = MonAnim::new(sample_input(Style::MergeBar, true, false), now);
        hide_immediately(&mut entry, sample_input(Style::MergeBar, false, true));
        stand_whole_after_fullscreen(&mut entry, 0.0, true);
        assert!(entry.fullscreen_hidden, "the maximised read is still out so the stay is remembered");
        assert_eq!(entry.progress, 0.0);
        stand_whole_after_fullscreen(&mut entry, 0.0, false);
        assert!(!entry.fullscreen_hidden, "not wanted on the way back so the next merge runs as a merge");
        assert_eq!(entry.progress, 0.0);
    }
}
