//! The dock retries lost glass. Popups keep their plain panel until they close.
//! This module owns the native attachments and the dock's separate material policy.

use std::time::Instant;

use gpui::{Context, Task, Window, WindowBackgroundAppearance};
use rf_ui::glass::{Phase as PopupPhase, poll_every};
use rf_win::glass::GlassState;

/// How long to wait before trying again after the 1st, 2nd and 3rd failure. After the third retry fails the surface keeps its own fill
/// for good (the dock's island until the dock is restarted, a popup until it closes): a glass that cannot be kept should not be
/// retried forever.
pub const RETRY_AFTER_MS: [u64; 3] = [5_000, 30_000, 120_000];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Attached, the engine has not drawn yet.
    Starting,
    /// The glass is on the screen.
    Running,
    /// Gone wrong at this time (ms on the caller's clock); waiting to retry.
    Failed { at_ms: u64 },
}

/// What the caller has to do after looking at the engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Act {
    Nothing,
    /// The engine gave up (or let go): detach the window from it, log the reason. The surface paints its own fill meanwhile.
    GiveUp(String),
    /// The wait is over: attach again.
    Retry,
}

#[derive(Clone, Debug)]
pub struct Machine {
    pub phase: Phase,
    /// How many retries have been made.
    pub retries: usize,
}

impl Default for Machine {
    fn default() -> Self {
        Machine { phase: Phase::Starting, retries: 0 }
    }
}

impl Machine {
    /// Whether the surface must paint its own fill: everything but a running glass (starting, failed, waiting to retry).
    pub fn fallback(&self) -> bool {
        self.phase != Phase::Running
    }

    /// Whether another look at the engine can still change anything soon (a running glass is looked at slowly, a failed one only
    /// when a retry is due).
    pub fn settled(&self) -> bool {
        matches!(self.phase, Phase::Running)
    }

    /// The attach itself failed (the window has no handle, the engine thread did not start): the same as a failure reported later.
    pub fn attach_failed(&mut self, now_ms: u64) {
        self.phase = Phase::Failed { at_ms: now_ms };
    }

    /// Resets a failed glass state machine after a display wake so it retries immediately with a fresh retry budget (#4729).
    ///
    /// Leaves healthy (`Running`) and in-flight (`Starting`) machines untouched and returns `true` only when a retry should start.
    pub fn recover_after_wake(&mut self) -> bool {
        if matches!(self.phase, Phase::Failed { .. }) {
            self.retries = 0;
            self.phase = Phase::Starting;
            true
        } else {
            false
        }
    }

    /// One look at the engine's report (`state` is what `rf_win::glass::state` says) at `now_ms`.
    pub fn observe(&mut self, engine: &GlassState, now_ms: u64) -> Act {
        match self.phase {
            Phase::Failed { at_ms } => match RETRY_AFTER_MS.get(self.retries) {
                Some(&wait) if now_ms.saturating_sub(at_ms) >= wait => {
                    self.retries += 1;
                    self.phase = Phase::Starting;
                    Act::Retry
                }
                _ => Act::Nothing,
            },
            Phase::Starting | Phase::Running => match engine {
                GlassState::Running => {
                    self.phase = Phase::Running;
                    Act::Nothing
                }
                GlassState::Starting => Act::Nothing,
                GlassState::Failed(why) => {
                    self.phase = Phase::Failed { at_ms: now_ms };
                    Act::GiveUp(why.clone())
                }
                // taken off from elsewhere: no glass, whatever the reason
                GlassState::Off => {
                    self.phase = Phase::Failed { at_ms: now_ms };
                    Act::GiveUp("the engine no longer holds this window".into())
                }
            },
        }
    }
}

pub fn panel_fill(dark: bool, fallback: bool) -> gpui::Hsla {
    rf_ui::glass::panel_fill(dark, fallback, crate::settings::glass_available(), None)
}

/// [`panel_fill`] for the dock's popups: with Settings > Dock > "Flat background" a popup that has no glass is a solid panel, not
/// the dense see-through one (there is nothing blurred behind it, and the switch asks for no glass at all).
pub fn dock_panel_fill(dark: bool, fallback: bool) -> gpui::Hsla {
    let plain = crate::dock::look::plain();
    let flat = plain || crate::dock::look::popup_no_glass();
    if crate::dock::look::follows_app_theme() {
        if !fallback {
            let theme_dark = match crate::settings::theme_override() {
                crate::settings::ThemePref::Light => false,
                crate::settings::ThemePref::Dark | crate::settings::ThemePref::Black => true,
                crate::settings::ThemePref::System => dark,
            };
            return rf_ui::glass::panel_fill(dark, false, true, crate::themes::popup_card(theme_dark));
        }
        let p = crate::dock::look::app_theme(dark);
        let mut c = if !flat && p.custom_card {
            p.card_bg
        } else {
            gpui::rgb(crate::dock::look::solid_bar_rgb(&p).0).into()
        };
        c.a = if plain || !crate::settings::glass_available() { 1.0 } else { rf_ui::tokens::popup::DOCK_WASH };
        return c;
    }
    flat_panel_fill(dark, fallback, flat)
}

fn flat_panel_fill(dark: bool, fallback: bool, flat: bool) -> gpui::Hsla {
    let mut c = panel_fill(dark, fallback);
    if fallback && flat {
        c.a = 1.0;
    }
    c
}

/// The glass behind one popup window (menu level, dropdown list, flyout). Lives in the popup's view: dropping it, or [`release`],
/// takes the glass off the window.
///
/// [`release`]: PopupGlass::release
pub struct PopupGlass {
    hwnd: isize,
    phase: PopupPhase,
    started: Instant,
}

impl PopupGlass {
    /// Marks the window as a liquid popup (its controls take the liquid look), asks for the system's small round corners and attaches
    /// the glass. A window that cannot get glass is not an error: [`fallback`](Self::fallback) stays true.
    pub fn start(hwnd: isize, dark: bool) -> PopupGlass {
        Self::start_with(hwnd, dark, false)
    }

    /// [`start`](Self::start) for a large panel (the dock's Start and control centre): the system's ordinary round corners (8 px at
    /// 100 %, what Windows' own Start has) instead of the small ones a menu gets.
    pub fn start_panel(hwnd: isize, dark: bool) -> PopupGlass {
        Self::start_with(hwnd, dark, true)
    }

    /// [`start_panel`](Self::start_panel) for a small panel that wants a THIN edge: the glass's rim band is at most `rim_cap` CSS px
    /// wide (`rf_win::glass::set_rim_cap`, set before the window is attached; it goes when the glass is released).
    pub fn start_panel_thin_rim(hwnd: isize, dark: bool, rim_cap: f32) -> PopupGlass {
        rf_win::glass::set_rim_cap(hwnd, Some(rim_cap));
        Self::start_with(hwnd, dark, true)
    }

    /// [`start_panel`](Self::start_panel) for a panel that is a SHAPE inside its window while an island grows into it (the dock's
    /// `grow_host.rs`): the glass is `shape` (x, y, w, h in the window's device px) with `radius_px`, cuts its own corners, and the
    /// caller moves both with `rf_win::glass::set_options`. The system's rounding is not asked for here: the caller has put it away
    /// (`rf_win::dock::grow::set_frameless`).
    pub fn start_panel_shaped(hwnd: isize, dark: bool, shape: [f32; 4], radius_px: f32) -> PopupGlass {
        let opts = rf_win::glass::GlassOptions { dark, radius_px: Some(radius_px), cut_corners: true, shape: Some(shape), shadow: None, notch_ear: None };
        Self::start_with_options(hwnd, dark, true, Some(opts))
    }

    /// [`start_panel`](Self::start_panel) for a popup of the dock: with "Flat background" on there is no glass, the popup keeps its
    /// solid fill ([`dock_panel_fill`]).
    pub fn start_dock_panel(hwnd: isize, dark: bool) -> PopupGlass {
        Self::round_first(hwnd);
        Self::flat_or(hwnd, || Self::start_panel(hwnd, dark))
    }

    /// [`start_panel_thin_rim`](Self::start_panel_thin_rim) for a popup of the dock, see [`start_dock_panel`](Self::start_dock_panel).
    pub fn start_dock_panel_thin_rim(hwnd: isize, dark: bool, rim_cap: f32) -> PopupGlass {
        Self::round_first(hwnd);
        Self::flat_or(hwnd, || Self::start_panel_thin_rim(hwnd, dark, rim_cap))
    }

    /// The dock's popups ask for round corners whether or not they get glass: with a solid Dock nothing else asked for them, and the
    /// panels and the hover preview were square (issue 9391).
    fn round_first(hwnd: isize) {
        if hwnd != 0 {
            rf_win::window::set_round_corners(hwnd);
        }
    }

    /// [`start_dock_panel`](Self::start_dock_panel) for a panel of an island (Start, the calendar...) that opens in a window of its own,
    /// whose corners the system cuts: the nearest it has to Settings > Dock > "Corner roundness of the panels", 8 px at most. The glass
    /// follows them. (A panel that grows out of an island cuts its own, `grow_host.rs`. Menus, tips and the panels of others keep theirs.)
    pub fn start_island_panel(hwnd: isize, dark: bool) -> PopupGlass {
        let radius = rf_win::dock::layout::panel_radius();
        if hwnd != 0 {
            rf_win::window::set_corners_near(hwnd, radius);
        }
        Self::flat_or(hwnd, || Self::start_panel(hwnd, dark))
    }

    /// [`start_panel_shaped`](Self::start_panel_shaped) for a popup of the dock, see [`start_dock_panel`](Self::start_dock_panel).
    pub fn start_dock_panel_shaped(hwnd: isize, dark: bool, shape: [f32; 4], radius_px: f32) -> PopupGlass {
        Self::flat_or(hwnd, || Self::start_panel_shaped(hwnd, dark, shape, radius_px))
    }

    /// Whether a panel of the dock opened now gets glass (see [`start_dock_panel`](Self::start_dock_panel)).
    pub fn dock_panel_gets_glass() -> bool {
        crate::settings::glass_available() && !crate::dock::look::plain() && !crate::dock::look::popup_no_glass()
    }

    fn flat_or(hwnd: isize, glassy: impl FnOnce() -> PopupGlass) -> PopupGlass {
        if crate::dock::look::plain() || crate::dock::look::popup_no_glass() {
            return Self::without_glass(hwnd);
        }
        glassy()
    }

    /// A popup that never gets glass: it keeps its plain fill and the engine is not asked.
    /// While the dock follows the app's theme a dock panel's window is reused across opens and may still hold the glass of a HyperGlass material the
    /// user just switched away from, so that glass is taken off first.
    fn without_glass(hwnd: isize) -> PopupGlass {
        if hwnd != 0 {
            rf_win::glass::detach(hwnd);
            crate::glass::set_liquid_popup(hwnd, false);
        }
        // (a window kept from an earlier glass may still carry its capture exclusion: issue 2125)
        rf_win::glass::lift_leftover_exclusion(hwnd);
        PopupGlass { hwnd, phase: PopupPhase::Failed, started: Instant::now() }
    }

    fn start_with(hwnd: isize, dark: bool, round: bool) -> PopupGlass {
        Self::start_with_options(hwnd, dark, round, None)
    }

    fn start_with_options(hwnd: isize, dark: bool, round: bool, shaped: Option<rf_win::glass::GlassOptions>) -> PopupGlass {
        let mut g = PopupGlass { hwnd, phase: PopupPhase::Failed, started: Instant::now() };
        // (respect `RUSTYFILES_NO_BACKDROP` without tying HyperGlass to Windows 11's `DWMWA_SYSTEMBACKDROP_TYPE`, see `dock/backdrop.rs`)
        if hwnd == 0 || !crate::settings::glass_available() {
            return g;
        }
        crate::glass::set_liquid_popup(hwnd, true);
        if shaped.is_some() {
            // (the window cuts its own corners)
        } else if round {
            rf_win::window::set_round_corners(hwnd);
        } else {
            rf_win::window::set_small_corners(hwnd);
        }
        let attached = match shaped {
            Some(opts) => rf_win::glass::attach_with(hwnd, opts),
            None => rf_win::glass::attach(hwnd, dark),
        };
        if attached {
            g.phase = PopupPhase::Starting;
        } else {
            let why = match rf_win::glass::state(hwnd) {
                GlassState::Failed(why) => why,
                _ => "the glass engine did not accept the window".into(),
            };
            log::warn!("popup glass: {why}");
            crate::glass::note_failure(&why);
            rf_win::glass::detach(hwnd); // clears the failed entry
        }
        g
    }

    /// True while the popup has to paint its plain fill (the glass failed or never was, or has been starting for too long).
    pub fn fallback(&self) -> bool {
        self.phase.fallback()
    }

    pub fn done(&self) -> bool {
        self.phase == PopupPhase::Failed
    }

    /// Looks at the engine now, not at the next turn of [`watch`]: whether the glass is still on its way (not drawn yet, not given up).
    pub fn starting(&mut self) -> bool {
        self.tick();
        self.phase == PopupPhase::Starting
    }

    fn tick(&mut self) -> bool {
        if self.done() {
            return false;
        }
        let report = match rf_win::glass::state(self.hwnd) {
            GlassState::Running => PopupPhase::Running,
            GlassState::Starting => PopupPhase::Starting,
            GlassState::Failed(why) => {
                log::warn!("popup glass: {why}");
                crate::glass::note_failure(&why);
                PopupPhase::Failed
            }
            GlassState::Off => {
                log::warn!("popup glass: the engine no longer holds this window");
                PopupPhase::Failed
            }
        };
        if report == PopupPhase::Failed {
            rf_win::glass::detach(self.hwnd);
        }
        self.phase.observe(report, self.started.elapsed())
    }

    /// Takes the glass off the window and the liquid mark with it. Safe to call twice, and without glass.
    pub fn release(&mut self) {
        if !self.done() {
            rf_win::glass::detach(self.hwnd);
            self.phase = PopupPhase::Failed;
        }
        if self.hwnd != 0 {
            crate::glass::set_liquid_popup(self.hwnd, false);
            self.hwnd = 0;
        }
    }
}

impl Drop for PopupGlass {
    fn drop(&mut self) {
        self.release();
    }
}

/// The glass behind a whole window of ours that is not the main window and not a popup (Properties, HyperDownload). It follows what
/// the main window does (`Workspace::start_glass`): the window opens on its own material (Mica), the glass is attached, and only
/// when the engine reports it is running does the window turn see-through. If the engine fails or lets go, the window goes back to
/// its material at once, so it is never see-through with nothing behind it. A popup's [`PopupGlass`] is not used here: it rounds
/// the corners small and marks the window as a popup, and these windows keep the system's own corners.
///
/// The view keeps one in a field, calls [`sync`](Self::sync) from every render and gives its own pointer to that field. Dropping it
/// (the window closed) takes the glass off the window.
#[derive(Default)]
pub struct WindowGlass {
    hwnd: isize,
    /// The engine has been told about the window (and must be told to let go of it).
    attached: bool,
    /// The glass has drawn and the window is see-through.
    shown: bool,
    /// The glass failed for this window: it stays on its material until the setting is left and chosen again, like the main window.
    failed: bool,
    dark: bool,
    /// Ends the watching task of an earlier attach.
    generation: u32,
    /// The material the window goes back to.
    base: WindowBackgroundAppearance,
}

impl WindowGlass {
    /// Tells the glass engine that this window was just brought back to view, so its capture
    /// exclusion is resent before the next frame (#2780, #4147).
    pub fn notify_shown(&self) {
        if self.attached && self.hwnd != 0 {
            rf_win::glass::shown(self.hwnd);
        }
    }

    /// One look from the view's render. `want`: the window should have glass (`theme::window_glass`); `base`: the material the window
    /// has without it (what it opened with). Starts the glass, follows the theme, takes it off when no longer wanted.
    pub fn sync<T: 'static>(
        &mut self,
        want: bool,
        dark: bool,
        base: WindowBackgroundAppearance,
        window: &mut Window,
        cx: &mut Context<T>,
        field: fn(&mut T) -> &mut WindowGlass,
    ) {
        self.base = base;
        if !want {
            // (choosing the glass again later tries again)
            self.failed = false;
            if self.attached {
                self.stop(window);
            }
            return;
        }
        if self.failed {
            return;
        }
        if self.attached {
            if self.dark != dark {
                self.dark = dark;
                rf_win::glass::set_dark(self.hwnd, dark);
            }
            return;
        }
        let hwnd = crate::look::window::hwnd_of(window);
        self.generation = self.generation.wrapping_add(1);
        if hwnd == 0 || !rf_win::glass::attach(hwnd, dark) {
            let why = match rf_win::glass::state(hwnd) {
                GlassState::Failed(why) => why,
                _ => "the window has no handle or the engine did not accept it".into(),
            };
            log::warn!("window glass: the window keeps its material: {why}");
            if hwnd != 0 {
                rf_win::glass::detach(hwnd); // clears the failed entry
            }
            self.failed = true;
            return;
        }
        self.hwnd = hwnd;
        self.attached = true;
        self.dark = dark;
        // this is a window the user works in: its glass may freeze while it is not in front, if the setting is on (as the main window's)
        rf_win::glass::set_freezable(hwnd, true);
        // The engine reports from its own thread, so ask it: every 50 ms until it has drawn (then the window turns see-through), and
        // after that every 500 ms, so a glass that is lost later is noticed within half a second.
        let generation = self.generation;
        cx.spawn_in(window, async move |this, cx| {
            loop {
                let Ok(shown) = this.update_in(cx, |t, _, _| field(t).shown) else { break };
                cx.background_executor().timer(poll_every(shown)).await;
                let Ok(go_on) = this.update_in(cx, |t, window, cx| field(t).check(generation, window, cx)) else { break };
                if !go_on {
                    break;
                }
            }
        })
        .detach();
    }

    /// One look at the engine's report. False when there is nothing more to watch.
    fn check<T: 'static>(&mut self, generation: u32, window: &mut Window, cx: &mut Context<T>) -> bool {
        if generation != self.generation || !self.attached {
            return false;
        }
        match rf_win::glass::state(self.hwnd) {
            GlassState::Failed(why) => {
                self.give_up(why, window, cx);
                false
            }
            // the engine no longer holds the window: it must not stay see-through
            GlassState::Off => {
                self.give_up("the engine no longer holds this window".into(), window, cx);
                false
            }
            GlassState::Running => {
                if !self.shown {
                    // the glass is on the window: now the scene may be see-through
                    self.shown = true;
                    crate::glass::forget_window(self.hwnd); // a glass that shows now has no lens yet: send them all again
                    crate::glass::set_shown(self.hwnd, true); // the palette thins its washes over the glass
                    window.set_background_appearance(WindowBackgroundAppearance::Transparent);
                    cx.notify();
                }
                true
            }
            // still starting: the window keeps its material
            GlassState::Starting => true,
        }
    }

    fn give_up<T: 'static>(&mut self, why: String, window: &mut Window, cx: &mut Context<T>) {
        log::warn!("window glass: giving up on this window, its own material is used: {why}");
        crate::glass::note_failure(&why);
        self.stop(window);
        self.failed = true;
        cx.notify();
    }

    /// Takes the glass off and puts the window's own material back. Safe to call without glass.
    fn stop(&mut self, window: &mut Window) {
        self.generation = self.generation.wrapping_add(1);
        let was_shown = self.shown;
        self.release();
        if was_shown {
            // "Transparent" turns on a window accent policy that the Mica calls do not turn off: clear it first so the material is clean
            window.set_background_appearance(WindowBackgroundAppearance::Opaque);
            window.set_background_appearance(self.base);
        }
    }

    /// Lets the engine go of the window and clears the app's marks of it (no window needed: also what a closing window does).
    fn release(&mut self) {
        if self.attached {
            rf_win::glass::detach(self.hwnd);
            crate::glass::set_shown(self.hwnd, false);
            crate::glass::forget_window(self.hwnd); // the engine drops the lenses with the glass
        }
        self.attached = false;
        self.shown = false;
    }
}

impl Drop for WindowGlass {
    fn drop(&mut self) {
        self.release();
    }
}

pub fn watch<T: 'static>(cx: &mut Context<T>, glass: fn(&mut T) -> Option<&mut PopupGlass>) -> Task<()> {
    rf_ui::glass::watch(cx, move |view| {
        let g = glass(view)?;
        let changed = g.tick();
        Some((g.phase, changed))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_starts_with_the_fallback_fill_and_loses_it_when_the_glass_runs() {
        let mut m = Machine::default();
        assert!(m.fallback(), "while starting the surface paints its own fill");
        assert_eq!(m.observe(&GlassState::Starting, 10), Act::Nothing);
        assert!(m.fallback());
        assert_eq!(m.observe(&GlassState::Running, 60), Act::Nothing);
        assert!(!m.fallback());
        assert!(m.settled());
    }

    #[test]
    fn a_failure_brings_the_fill_back_and_says_why_once() {
        let mut m = Machine::default();
        m.observe(&GlassState::Running, 0);
        let act = m.observe(&GlassState::Failed("lost the device".into()), 1_000);
        assert_eq!(act, Act::GiveUp("lost the device".into()));
        assert!(m.fallback());
        // the next looks (the window is detached, so the engine says Off) do not report it again
        assert_eq!(m.observe(&GlassState::Off, 1_500), Act::Nothing);
        assert_eq!(m.observe(&GlassState::Off, 2_000), Act::Nothing);
    }

    #[test]
    fn the_engine_letting_go_is_a_failure_too() {
        let mut m = Machine::default();
        m.observe(&GlassState::Running, 0);
        assert!(matches!(m.observe(&GlassState::Off, 10), Act::GiveUp(_)));
        assert!(m.fallback());
    }

    #[test]
    fn it_retries_after_the_waits_and_then_stops_trying() {
        let mut m = Machine::default();
        m.attach_failed(0);
        assert_eq!(m.observe(&GlassState::Off, 4_999), Act::Nothing);
        assert_eq!(m.observe(&GlassState::Off, 5_000), Act::Retry);
        assert!(m.fallback(), "still no glass until the engine says so");
        // fails again
        assert!(matches!(m.observe(&GlassState::Failed("x".into()), 5_100), Act::GiveUp(_)));
        assert_eq!(m.observe(&GlassState::Off, 5_100 + 29_999), Act::Nothing);
        assert_eq!(m.observe(&GlassState::Off, 5_100 + 30_000), Act::Retry);
        assert!(matches!(m.observe(&GlassState::Failed("y".into()), 40_000), Act::GiveUp(_)));
        assert_eq!(m.observe(&GlassState::Off, 40_000 + 120_000), Act::Retry);
        assert!(matches!(m.observe(&GlassState::Failed("z".into()), 170_000), Act::GiveUp(_)));
        // three retries are all there are
        assert_eq!(m.observe(&GlassState::Off, 10_000_000), Act::Nothing);
        assert!(m.fallback());
        assert_eq!(m.retries, 3);
    }

    #[test]
    fn a_retry_that_works_ends_the_fallback() {
        let mut m = Machine::default();
        m.attach_failed(0);
        assert_eq!(m.observe(&GlassState::Off, 6_000), Act::Retry);
        assert_eq!(m.observe(&GlassState::Starting, 6_050), Act::Nothing);
        assert_eq!(m.observe(&GlassState::Running, 6_100), Act::Nothing);
        assert!(!m.fallback());
    }

    #[test]
    fn wake_recovery_restarts_failed_or_exhausted_machine_without_touching_running() {
        // Exhaust all retries while the monitor is asleep.
        let mut m = Machine::default();
        m.attach_failed(0);
        assert_eq!(m.observe(&GlassState::Off, 5_000), Act::Retry);
        assert!(matches!(m.observe(&GlassState::Failed("asleep".into()), 5_100), Act::GiveUp(_)));
        assert_eq!(m.observe(&GlassState::Off, 35_100), Act::Retry);
        assert!(matches!(m.observe(&GlassState::Failed("asleep".into()), 35_200), Act::GiveUp(_)));
        assert_eq!(m.observe(&GlassState::Off, 155_200), Act::Retry);
        assert!(matches!(m.observe(&GlassState::Failed("asleep".into()), 155_300), Act::GiveUp(_)));
        assert_eq!(m.retries, 3);
        assert_eq!(m.observe(&GlassState::Off, 10_000_000), Act::Nothing);

        // Waking the display resets the retry budget and transitions back to Starting.
        assert!(m.recover_after_wake());
        assert_eq!(m.phase, Phase::Starting);
        assert_eq!(m.retries, 0);
        // Calling again while Starting or Running is a no-op.
        assert!(!m.recover_after_wake());
        assert_eq!(m.observe(&GlassState::Running, 10_000_100), Act::Nothing);
        assert!(!m.fallback());
        assert!(!m.recover_after_wake());
    }

    #[test]
    fn with_a_flat_dock_a_popup_without_glass_is_solid_and_one_over_glass_is_not_touched() {
        for dark in [true, false] {
            assert_eq!(flat_panel_fill(dark, true, true).a, 1.0);
            assert_eq!(flat_panel_fill(dark, true, false), panel_fill(dark, true));
            assert_eq!(flat_panel_fill(dark, false, true), panel_fill(dark, false));
        }
    }

    #[test]
    fn a_popup_window_without_a_handle_keeps_its_fill_and_does_not_crash() {
        let mut g = PopupGlass::start(0, true);
        assert!(g.fallback() && g.done());
        assert!(!g.tick(), "nothing changes");
        g.release();
        g.release();
        assert!(!crate::glass::liquid(0));
    }
}
