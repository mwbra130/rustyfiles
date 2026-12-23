//! Sample at the elapsed time. The caller owns the clock and requests frames only while moving.

use std::time::Duration;

use crate::tokens::motion::REVEAL;

/// The same ease-out for opacity and for a control moving between two positions.
#[inline]
pub fn fade(from: f32, to: f32, elapsed: Duration, duration: Duration, animate: bool) -> f32 {
    if !animate || elapsed >= duration {
        return to;
    }
    let t = elapsed.as_secs_f32() / duration.as_secs_f32();
    from + (to - from) * (1.0 - (1.0 - t).powi(3))
}

/// Fraction of the distance still to travel on a critically damped reveal.
/// Start already moving and settle without overshooting, even after a missed frame.
#[inline]
pub fn reveal_remaining(seconds: f32, animate: bool) -> f32 {
    if !animate || seconds >= REVEAL.as_secs_f32() {
        return 0.;
    }
    let t = seconds.max(0.) / REVEAL.as_secs_f32();
    (1. + 5.6 * t) * (-7. * t).exp()
}

#[cfg(test)]
mod tests {
    use super::{fade, reveal_remaining};
    use crate::tokens::motion::{QUICK, REVEAL};
    use std::time::Duration;

    #[test]
    fn fades_finish_exactly_even_when_disabled_or_instant() {
        assert_eq!(fade(1., 0., QUICK / 2, QUICK, true), 0.125);
        assert_eq!(fade(0., 1., QUICK, QUICK, true), 1.);
        assert_eq!(fade(0., 1., Duration::ZERO, QUICK, false), 1.);
        assert_eq!(fade(1., 0., Duration::ZERO, Duration::ZERO, true), 0.);
    }

    #[test]
    fn reveal_settles_without_bouncing() {
        let end = REVEAL.as_secs_f32();
        assert_eq!(reveal_remaining(0., false), 0.);
        assert_eq!(reveal_remaining(0., true), 1.);
        let mut previous = 1.;
        for i in 1..=100 {
            let remaining = reveal_remaining(end * (i as f32 / 100.), true);
            assert!((0.0..=previous).contains(&remaining));
            previous = remaining;
        }
        assert_eq!(previous, 0.);
    }
}
