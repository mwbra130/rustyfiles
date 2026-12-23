//! Popup glass gets one attempt. Only a change of fill needs a repaint.

use std::time::Duration;

use gpui::{Context, Hsla, Task};

use crate::tokens::popup;

pub fn panel_fill(dark: bool, fallback: bool, available: bool, tint: Option<Hsla>) -> Hsla {
    let mut colour = match (dark, fallback) {
        (true, true) => popup::PANEL_DARK,
        (false, true) => popup::PANEL_LIGHT,
        (true, false) => popup::GLASS_DARK,
        (false, false) => popup::GLASS_LIGHT,
    };
    if fallback && !available {
        colour.a = 1.;
    }
    match tint {
        Some(card) => Hsla { a: colour.a, ..card },
        None => colour,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Starting,
    Delayed,
    Running,
    Failed,
}

impl Phase {
    pub fn fallback(self) -> bool {
        matches!(self, Self::Delayed | Self::Failed)
    }

    /// Allow capture to start without flashing a dense panel (issue 2147).
    /// Remember crossing the deadline so a slow start invalidates the view once.
    pub fn observe(&mut self, report: Self, elapsed: Duration) -> bool {
        let before = self.fallback();
        *self = match (*self, report) {
            (Self::Failed, _) => Self::Failed,
            (Self::Running, Self::Starting) => Self::Running,
            (_, Self::Starting) if elapsed >= Duration::from_millis(250) => Self::Delayed,
            (_, next) => next,
        };
        self.fallback() != before
    }
}

pub fn poll_every(settled: bool) -> Duration {
    Duration::from_millis(if settled { 500 } else { 50 })
}

/// The view owns the task and the attachment. Closing the view cancels both.
pub fn watch<T: 'static>(cx: &mut Context<T>, poll: impl Fn(&mut T) -> Option<(Phase, bool)> + 'static) -> Task<()> {
    cx.spawn(async move |this, cx| {
        loop {
            let Ok(Some(phase)) = this.update(cx, |view, cx| {
                let (phase, changed) = poll(view)?;
                if changed {
                    cx.notify();
                }
                Some(phase)
            }) else { break };
            if phase == Phase::Failed {
                break;
            }
            cx.background_executor().timer(poll_every(phase == Phase::Running)).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_start_and_recovery_each_redraw_once() {
        use Phase::*;
        let mut phase = Starting;
        assert!(!phase.fallback());
        assert!(!phase.observe(Starting, Duration::from_millis(249)));
        assert!(phase.observe(Starting, Duration::from_millis(250)));
        assert!(phase.fallback());
        assert!(!phase.observe(Starting, Duration::from_millis(300)));
        assert!(phase.observe(Running, Duration::from_millis(350)));
        assert!(!phase.fallback());
        assert!(phase.observe(Failed, Duration::from_secs(1)));
        assert!(!phase.observe(Running, Duration::from_secs(2)));
        assert!(phase.fallback());
    }

    #[test]
    fn a_quick_start_needs_no_redraw_and_failure_is_immediate() {
        let mut phase = Phase::Starting;
        assert!(!phase.observe(Phase::Running, Duration::from_millis(50)));
        assert!(!phase.observe(Phase::Starting, Duration::from_secs(10)));
        assert!(!phase.fallback());
        let mut phase = Phase::Starting;
        assert!(phase.observe(Phase::Failed, Duration::ZERO));
        assert!(phase.fallback());
        assert_eq!(panel_fill(false, true, false, None).a, 1.);
        assert!(poll_every(false) < poll_every(true));
    }

    #[test]
    fn a_popup_without_glass_paints_a_plain_fill_and_over_glass_a_wash() {
        let panel_fill = |dark, fallback| super::panel_fill(dark, fallback, true, None);
        let near = |c: gpui::Hsla, a: f32| (c.a - a).abs() < 1e-6;
        // no glass yet (or never): the plain panel, dark 0x1C1C1E at 82 %, light 0xF5F5F7 at 86 %
        let (d, l) = (panel_fill(true, true), panel_fill(false, true));
        assert!(near(d, 0.82) && near(l, 0.86));
        let (d, l) = (gpui::Rgba::from(d), gpui::Rgba::from(l));
        let ch = |v: u32| v as f32 / 255.0;
        for (got, want) in [(d.r, ch(0x1C)), (d.g, ch(0x1C)), (d.b, ch(0x1E)), (l.r, ch(0xF5)), (l.g, ch(0xF5)), (l.b, ch(0xF7))] {
            assert!((got - want).abs() < 0.004, "{got} vs {want}");
        }
        // over the glass: black at 28 % (dark), white at 45 % (light)
        let (d, l) = (panel_fill(true, false), panel_fill(false, false));
        assert!(near(d, 0.28) && near(l, 0.45));
        assert_eq!((d.l, l.l), (0.0, 1.0));
        // the fallback is always the denser one: a popup is never see-through with nothing behind it
        assert!(panel_fill(true, true).a > panel_fill(true, false).a && panel_fill(false, true).a > panel_fill(false, false).a);
    }
}
