//! HyperSearch's "bar" look (Settings > HyperSearch, off by default): a narrow card with large round corners that opens in the
//! upper part of the screen, its top edge at a fixed height, and springs open out of a small drop.
//!
//! What is searched, the keys and the rows' actions are the ordinary HyperSearch's (`quick_search.rs`). Here are the measures, the
//! opening motion (pure: the time is an argument) and the small pieces only this look draws.

use std::ops::Range;

use rf_ui::{h_flex, v_flex};
use gpui::*;

use crate::theme::Palette;

pub const WIDTH: f32 = 560.;
/// The transparent band around the card: room for its shadow, for the drop above it and for the spring's overshoot.
pub const MARGIN: f32 = 44.;
pub const FIELD_H: f32 = 50.;
pub const FOOTER_H: f32 = 28.;
pub const RADIUS: f32 = 22.;
pub const ROW_RADIUS: f32 = 10.;
/// Where the card's top edge is, as a part of the work area's height. The top edge stays there: the list grows below the field.
const TOP: f32 = 0.28;
/// What stays free between the card and the work area's edges.
const GAP: f32 = 16.;
/// The list scrolls from this height on.
pub const LIST_MAX: f32 = 452.;
/// A bar moved far down still has this much height for its results.
const LEAST_H: f32 = 280.;

/// The card's top left corner and its greatest height in a work area (x, y, w, h, logical px), `moved` (right, down) from its
/// own place by the user and never out of the work area.
pub fn place(work: [f32; 4], moved: [f32; 2]) -> (f32, f32, f32) {
    let [left, top, w, h] = work;
    let within = |v: f32, low: f32, high: f32| v.min(high).max(low);
    let x = within(left + (w - WIDTH) / 2. + moved[0], left + GAP, left + w - GAP - WIDTH);
    let y = within(top + h * TOP + moved[1], top + GAP, top + h - GAP - LEAST_H);
    (x, y, (top + h - GAP - y).max(200.))
}

// ---------------------------------------------------------------------------------------------
// The opening motion

const DROP: f32 = 26.;
/// How long the drop falls (ms), and when the last spring has settled.
const FALL_MS: f32 = 90.;
pub const OPEN_MS: f32 = 520.;

/// The card while it opens: its size, how far its top is from its resting place, and how much of its content shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    pub w: f32,
    pub h: f32,
    pub dy: f32,
    pub content: f32,
}

/// A damped spring from 0 to 1: `period` ms, `bounce` 0 (none) to 1 (never at rest).
fn spring(ms: f32, period: f32, bounce: f32) -> f32 {
    if ms <= 0. {
        return 0.;
    }
    let (w, damp) = (std::f32::consts::TAU / period, 1. - bounce);
    let wd = w * (1. - damp * damp).sqrt();
    1. - (-damp * w * ms).exp() * ((wd * ms).cos() + damp * w / wd * (wd * ms).sin())
}

/// The card `ms` after the shortcut, for content `h` tall. `None`: at rest.
pub fn opening(ms: f32, h: f32) -> Option<Shape> {
    if ms >= OPEN_MS {
        return None;
    }
    // the drop comes down to the middle of the field's place
    let land = (FIELD_H - DROP) / 2.;
    if ms < FALL_MS {
        let t = (ms / FALL_MS).max(0.);
        return Some(Shape { w: DROP, h: DROP, dy: -DROP + (land + DROP) * t * t, content: 0. });
    }
    let t = ms - FALL_MS;
    let (wide, tall) = (spring(t, 300., 0.18), spring(t, 240., 0.2));
    Some(Shape {
        w: DROP + (WIDTH - DROP) * wide,
        h: DROP + (h - DROP) * tall,
        dy: land * (1. - tall),
        content: ((t - 60.) / 120.).clamp(0., 1.),
    })
}

// ---------------------------------------------------------------------------------------------
// The matched letters

/// Where the typed text is in `title` (byte ranges), folded as the search folds it: the whole query if it is there, else each of
/// its words. Nothing is marked in a title found another way (by its initials or its path).
pub fn matched(title: &str, query: &str) -> Vec<Range<usize>> {
    // folded letter by letter, so that a place in the folded text leads back to the title (one letter may fold to several)
    let mut folded = String::new();
    let mut from: Vec<Range<usize>> = Vec::new();
    for (i, c) in title.char_indices() {
        let end = i + c.len_utf8();
        let f = super::fold(c.encode_utf8(&mut [0; 4]));
        from.extend(std::iter::repeat_n(i..end, f.len()));
        folded.push_str(&f);
    }
    let q = super::fold(query.trim());
    let find = |what: &str| folded.find(what).map(|i| from[i].start..from[i + what.len() - 1].end);
    if q.is_empty() {
        return Vec::new();
    }
    if let Some(r) = find(&q) {
        return vec![r];
    }
    let words: Option<Vec<_>> = q.split_whitespace().map(find).collect();
    let mut found = words.unwrap_or_default();
    found.sort_by_key(|r| r.start);
    let mut out: Vec<Range<usize>> = Vec::new();
    for r in found {
        match out.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => out.push(r),
        }
    }
    out
}

pub fn title(text: SharedString, query: &str, p: &Palette) -> impl IntoElement {
    let mark = HighlightStyle { color: Some(p.accent), font_weight: Some(FontWeight::BOLD), ..Default::default() };
    let marks: Vec<_> = matched(&text, query).into_iter().map(|r| (r, mark)).collect();
    div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).truncate().child(StyledText::new(text).with_highlights(marks))
}

// ---------------------------------------------------------------------------------------------
// Pieces

/// The card's own ground: this look has no system material (Windows rounds a window with one at 8 px only).
pub fn fill(p: &Palette) -> Hsla {
    let mut c = p.card_bg;
    c.a = 1.;
    c
}

pub fn shadow() -> Vec<BoxShadow> {
    vec![BoxShadow::new(px(0.), px(8.), hsla(0., 0., 0., 0.32)).blur_radius(px(22.))]
}

/// The tile behind a drawn icon (files and apps bring a picture of their own).
pub fn tile(p: &Palette) -> Hsla {
    p.text.opacity(0.06)
}

pub fn footer(shortcut: String, hints: Vec<SharedString>, p: &Palette) -> impl IntoElement {
    h_flex()
        .h(px(FOOTER_H))
        .flex_shrink_0()
        .px_4()
        .gap_3()
        .items_center()
        .border_t_1()
        .border_color(p.divider)
        .text_size(px(10.))
        .text_color(p.text_tertiary)
        .child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child(shortcut))
        .children(hints)
}

/// The card in its window: `shape` while it opens, else at rest around `content`. The content keeps its full width and its place
/// while the card grows over it, so no text wraps or moves on the way.
pub fn card(shape: Option<Shape>, p: &Palette, content: AnyElement) -> Div {
    let card = v_flex().relative().overflow_hidden().bg(fill(p)).border_1().border_color(p.border).shadow(shadow());
    match shape {
        None => card.ml(px(MARGIN)).mt(px(MARGIN)).w(px(WIDTH)).rounded(px(RADIUS)).child(content),
        Some(s) => {
            let side = (WIDTH - s.w) / 2.;
            card.ml(px(MARGIN + side))
                .mt(px(MARGIN + s.dy))
                .w(px(s.w))
                .h(px(s.h))
                .rounded(px(RADIUS.min(s.w.min(s.h) / 2.)))
                .child(div().absolute().top_0().left(px(-side)).w(px(WIDTH)).opacity(s.content).child(content))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FIELD_H, GAP, LEAST_H, MARGIN, OPEN_MS, WIDTH, matched, opening, place};

    #[test]
    fn the_card_opens_in_the_upper_middle_and_leaves_the_lower_edge_free() {
        let (x, y, max_h) = place([100., 0., 1920., 1000.], [0., 0.]);
        assert_eq!((x, y), (100. + (1920. - WIDTH) / 2., 280.));
        assert_eq!(y + max_h, 984.);
    }

    #[test]
    fn a_moved_card_keeps_its_place_and_stays_on_the_screen() {
        let work = [100., 0., 1920., 1000.];
        let (x0, y0, _) = place(work, [0., 0.]);
        let (x, y, _) = place(work, [-40., 25.]);
        assert_eq!((x, y), (x0 - 40., y0 + 25.));
        // moved on a larger screen
        let (x, y, max_h) = place(work, [9000., 9000.]);
        assert_eq!((x + WIDTH, y + max_h), (2020. - GAP, 1000. - GAP));
        assert!(max_h >= LEAST_H);
        let (x, y, _) = place(work, [-9000., -9000.]);
        assert_eq!((x, y), (100. + GAP, GAP));
    }

    #[test]
    fn the_drop_opens_into_the_whole_card_and_stays_inside_its_window() {
        for h in [FIELD_H, 500.] {
            for ms in 0..OPEN_MS as i32 {
                let s = opening(ms as f32, h).unwrap();
                assert!(s.w > 0. && s.w <= WIDTH + 2. * MARGIN, "{ms} ms: {s:?}");
                assert!(s.dy >= -MARGIN && s.dy + s.h <= h + MARGIN, "{ms} ms: {s:?}");
            }
            // no visible jump when the motion ends
            let last = opening(OPEN_MS - 1., h).unwrap();
            assert!((last.w - WIDTH).abs() < 1. && (last.h - h).abs() < 1. && last.dy.abs() < 1. && last.content == 1., "{last:?}");
            assert_eq!(opening(OPEN_MS, h), None);
        }
    }

    #[test]
    fn the_typed_letters_are_marked_whatever_their_case_and_accents() {
        let shown = |t: &str, q: &str| matched(t, q).into_iter().map(|r| t[r].to_string()).collect::<Vec<_>>();
        assert_eq!(shown("Screen brightness", "BRI"), ["bri"]);
        assert_eq!(shown("Şarkılar", "sarki"), ["Şarkı"]);
        assert_eq!(shown("Report of March", "march rep"), ["Rep", "March"]);
        assert_eq!(shown("Visual Studio Code", "vsc"), Vec::<String>::new());
        assert_eq!(shown("Notes", "  "), Vec::<String>::new());
        assert_eq!(shown("İstanbul 😀 plan", "plan"), ["plan"]);
    }
}
