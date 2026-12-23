//! The islands say where the thing in the hand can go. While an icon is dragged (out of the Start panel, out of the middle island,
//! out of the left one), every island that would take it wears a dashed outline from the moment the drag begins, and the one under
//! the pointer wears the dock's highlight with a full outline: where it can be let go is seen before the pointer gets there, and
//! where it will land is seen when it does.
//!
//! The drags switch it on and off ([`show`], [`clear`]); the islands draw it ([`overlay`], one call in each one's render). It is
//! two small values and nothing else: at rest nothing is drawn and no frame is asked for.

use gpui::*;

use super::look::Palette;

/// What an island shows while something is in the hand.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Hint {
    /// Nothing is in the hand, or nothing this island takes.
    #[default]
    Off,
    /// The island takes what is in the hand, and the pointer is somewhere else: a dashed outline.
    Can,
    /// The pointer is over it: letting go lands here. The highlight and a full outline.
    Over,
}

/// What an island shows for a thing it takes (`takes`), with the pointer over it or not. Pure.
pub fn hint(takes: bool, over: bool) -> Hint {
    match (takes, over) {
        (false, _) => Hint::Off,
        (true, false) => Hint::Can,
        (true, true) => Hint::Over,
    }
}

/// The two islands that take drops.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct DropHints {
    middle: Hint,
    left: Hint,
}

impl Global for DropHints {}

fn now(cx: &App) -> DropHints {
    cx.try_global::<DropHints>().copied().unwrap_or_default()
}

/// What the middle island shows.
pub fn middle(cx: &App) -> Hint {
    now(cx).middle
}

/// What the left island shows.
pub fn left(cx: &App) -> Hint {
    now(cx).left
}

/// Sets what the two islands show. An island draws again only when its own value changed.
///
/// The islands are told by their ids, not through an update of their own: this is called from inside an island's update (the island
/// the icon was taken out of), and an island updated from its own update ends the program.
pub fn show(middle: Hint, left: Hint, cx: &mut App) {
    let was = now(cx);
    let next = DropHints { middle, left };
    if was == next {
        return;
    }
    cx.set_global(next);
    // (every monitor's dock: the drop may come to any of them)
    if was.middle != middle {
        for (_, island) in super::host::middle_islands(cx) {
            cx.notify(island.entity_id());
        }
    }
    if was.left != left {
        for island in super::host::left_islands(cx) {
            cx.notify(island.entity_id());
        }
    }
}

/// The drag is over: nothing is shown.
pub fn clear(cx: &mut App) {
    show(Hint::Off, Hint::Off, cx);
}

/// The outline (and under the pointer the highlight) over an island's glass (`glass`: left, top, width, height in the island's
/// window; `None` when the glass is the whole box), `None` when the island has nothing to say. Drawn under the icons.
///
/// "It can go here" is a dashed outline of our own drawing, not GPUI's dashed border: that one's dashes are twice the border's
/// width and cannot move, which read as a faint dotted line on glass (the user, 2026-12-19: longer, thicker dashes that move). With
/// the animations on the dashes march round the island; off, they stand still. `plus`: the island adds what is dropped at its end
/// (the left island, whose outline also wraps Start and the search field and read as "drag here to search"), so a "+" at that end
/// says where it goes.
pub fn overlay(hint: Hint, pal: Palette, glass: Option<[Pixels; 4]>, radius: Pixels, plus: bool) -> Option<Div> {
    let frame = || {
        let d = div().absolute().rounded(radius);
        match glass {
            Some(g) => d.left(g[0]).top(g[1]).w(g[2]).h(g[3]),
            None => d.inset_0(),
        }
    };
    let badge = |alpha: f32| {
        plus.then(|| {
            div()
                .absolute()
                .right(px(6.))
                .top_0()
                .bottom_0()
                .flex()
                .items_center()
                .child(
                    div()
                        .size(px(18.))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(outline(pal, alpha))
                        .child(rf_ui::Icon::new(rf_ui::IconName::Plus).size(px(13.)).text_color(pal.fallback_fill().hsla())),
                )
        })
    };
    match hint {
        Hint::Off => None,
        Hint::Can => {
            let color = outline(pal, CAN_ALPHA);
            let r = f32::from(radius);
            let moving = crate::settings::animations();
            Some(
                frame()
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, window, _| {
                                let shift = if moving { march_offset(START.with(|s| s.elapsed()).as_secs_f32()) } else { 0.0 };
                                for (x, y) in dash_points(f32::from(bounds.size.width), f32::from(bounds.size.height), r, shift) {
                                    let at = point(bounds.origin.x + px(x - DASH_W / 2.0), bounds.origin.y + px(y - DASH_W / 2.0));
                                    window.paint_quad(fill(Bounds::new(at, size(px(DASH_W), px(DASH_W))), color));
                                }
                                if moving {
                                    window.request_animation_frame();
                                }
                            },
                        )
                        .absolute()
                        .size_full(),
                    )
                    .children(badge(CAN_ALPHA)),
            )
        }
        Hint::Over => Some(frame().border_2().bg(pal.hover_fill().hsla()).border_color(outline(pal, OVER_ALPHA)).children(badge(OVER_ALPHA))),
    }
}

thread_local! {
    /// The clock the dashes march by (any start does: only the offset's change is seen).
    static START: std::time::Instant = std::time::Instant::now();
}

/// The dashes: this long, this far apart, this thick (logical pixels), and this fast round the island (pixels a second).
const DASH: f32 = 9.0;
const GAP: f32 = 6.0;
const DASH_W: f32 = 2.0;
const MARCH: f32 = 18.0;

/// How far the pattern has moved round the outline after `secs`. Pure.
fn march_offset(secs: f32) -> f32 {
    (secs * MARCH).rem_euclid(DASH + GAP)
}

/// The points of the dashes round a rounded box `w` by `h` (corner radius `r`), a pixel apart, the pattern moved on by `shift`: each
/// point gets a `DASH_W` square, so the corners are dashed too. Inside the box by half a dash's width. Pure.
fn dash_points(w: f32, h: f32, r: f32, shift: f32) -> Vec<(f32, f32)> {
    let inset = DASH_W / 2.0;
    let (w, h) = (w - 2.0 * inset, h - 2.0 * inset);
    if w <= 0.0 || h <= 0.0 {
        return Vec::new();
    }
    let r = r.clamp(0.0, w.min(h) / 2.0);
    let (sx, sy) = (w - 2.0 * r, h - 2.0 * r);
    let arc = std::f32::consts::FRAC_PI_2 * r;
    let total = 2.0 * (sx + sy) + 4.0 * arc;
    // a point `d` along the outline, clockwise from the top edge's left end
    let at = |mut d: f32| -> (f32, f32) {
        let corner = |cx: f32, cy: f32, from: f32, d: f32| {
            let a = from + d / r.max(0.001);
            (cx + r * a.cos(), cy + r * a.sin())
        };
        use std::f32::consts::{FRAC_PI_2, PI};
        if d < sx {
            return (r + d, 0.0);
        }
        d -= sx;
        if d < arc {
            return corner(w - r, r, -FRAC_PI_2, d);
        }
        d -= arc;
        if d < sy {
            return (w, r + d);
        }
        d -= sy;
        if d < arc {
            return corner(w - r, h - r, 0.0, d);
        }
        d -= arc;
        if d < sx {
            return (w - r - d, h);
        }
        d -= sx;
        if d < arc {
            return corner(r, h - r, FRAC_PI_2, d);
        }
        d -= arc;
        if d < sy {
            return (0.0, h - r - d);
        }
        d -= sy;
        corner(r, r, PI, d.min(arc))
    };
    let period = DASH + GAP;
    let mut out = Vec::with_capacity(total as usize);
    let mut d = 0.0;
    while d < total {
        if (d - shift).rem_euclid(period) < DASH {
            let (x, y) = at(d);
            out.push((x + inset, y + inset));
        }
        d += 1.0;
    }
    out
}

/// How strong the outline is: the dashed one must be seen at a glance on glass over any wallpaper, the full one says "here".
const CAN_ALPHA: f32 = 0.8;
const OVER_ALPHA: f32 = 0.9;

/// The outline's colour: the island's text colour (light on dark glass, dark on light), so it is seen on either.
fn outline(pal: Palette, alpha: f32) -> Hsla {
    let mut c = pal.text().hsla();
    c.a *= alpha;
    c
}

#[cfg(test)]
mod tests {
    // (not `super::*`: gpui's own `test` attribute would come with it)
    use super::{DASH, DASH_W, DropHints, GAP, Hint, dash_points, hint, march_offset};

    #[test]
    fn nothing_is_shown_until_a_drag_says_so() {
        // (no app here: only the pure default can be looked at)
        assert_eq!(DropHints::default(), DropHints { middle: Hint::Off, left: Hint::Off });
    }

    #[test]
    fn the_dashes_go_round_the_whole_box_corners_included_and_march() {
        let (w, h, r) = (300.0, 50.0, 12.0);
        let pts = dash_points(w, h, r, 0.0);
        // about DASH / (DASH + GAP) of the outline is drawn, a point a pixel
        let perimeter = 2.0 * ((w - DASH_W) + (h - DASH_W)) - (8.0 - 2.0 * std::f32::consts::PI) * r;
        let share = pts.len() as f32 / perimeter;
        assert!((share - DASH / (DASH + GAP)).abs() < 0.05, "{share}");
        // every point is on the rounded outline: the radius away from the box shrunk by the radius (on a straight edge and on a
        // corner's arc alike); none in the middle of the box
        let inset = DASH_W / 2.0;
        let on_outline = |x: f32, y: f32| {
            let (cx, cy) = (x.clamp(inset + r, w - inset - r), y.clamp(inset + r, h - inset - r));
            (((x - cx).powi(2) + (y - cy).powi(2)).sqrt() - r).abs() <= 1.5
        };
        assert!(pts.iter().all(|&(x, y)| on_outline(x, y)), "{:?}", pts.iter().find(|&&(x, y)| !on_outline(x, y)));
        assert!(pts.iter().any(|&(x, y)| x < r && y < r), "the top left corner is dashed too");
        // the pattern moves with the offset, and comes back after one period
        assert_ne!(dash_points(w, h, r, 3.0), pts);
        assert_eq!(march_offset(0.0), 0.0);
        assert!((march_offset((DASH + GAP) / 18.0) - 0.0).abs() < 1e-3 || (march_offset((DASH + GAP) / 18.0) - (DASH + GAP)).abs() < 1e-3);
        assert!(dash_points(1.0, 1.0, 4.0, 0.0).is_empty(), "a box with no room draws nothing");
    }

    #[test]
    fn an_island_that_takes_the_drop_is_outlined_and_lit_under_the_pointer() {
        assert_eq!(hint(true, false), Hint::Can);
        assert_eq!(hint(true, true), Hint::Over);
        // an island that does not take it says nothing, wherever the pointer is
        assert_eq!(hint(false, false), Hint::Off);
        assert_eq!(hint(false, true), Hint::Off);
    }
}
