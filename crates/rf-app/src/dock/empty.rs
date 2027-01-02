//! The boxes of the islands' controls, in dock units from the island's glass corner, and what a right click on the island's empty glass
//! does. The decision is `rf_win::dock::empty_spot`; this file knows where the controls of each island are (from the numbers the views
//! are built from, `plan.rs` and the tray strip's) so that a right click on the logo, the field, a symbol, the clock, the bell, a tray
//! icon or a dock icon is theirs and a right click on any other glass starts Windows' Task Manager (`actions::open_task_manager`).
//!
//! The weather and the thin separators are drawn but are not controls: a right click on them is a right click on the glass. The running
//! mark under an icon is part of the icon (the user sees it as the icon's): a right click on it is the icon's, see [`IconBox`].

use rf_win::dock::empty_spot::{self, Box4};
use rf_win::dock::layout::{radius, SIDE_HEIGHT};
use rf_win::dock::tray_strip as ts;

use super::plan;

/// The left island's controls: the logo and the search field, centred in the island's height.
pub fn left_controls() -> Vec<Box4> {
    left_controls_secondary(rf_win::dock::monitors::Search::Field)
}

/// A secondary monitor's left island's controls: the logo and the search (a field, or a button as big as the logo).
pub fn left_controls_secondary(search: rf_win::dock::monitors::Search) -> Vec<Box4> {
    use rf_win::dock::monitors::Search;
    let y = |h: f32| (SIDE_HEIGHT - h) / 2.0;
    let logo = [plan::SIDE_PAD, y(plan::LOGO), plan::LOGO, plan::LOGO];
    // (the search as the setting shows it: none when it is hidden, see `plan::shown_search`)
    let (w, h) = match plan::shown_search(search) {
        Some(Search::Field) => (plan::SEARCH_W, plan::SEARCH_H),
        Some(Search::Button) => (plan::SEARCH_BUTTON, plan::SEARCH_BUTTON),
        None => return vec![logo],
    };
    vec![logo, [plan::SIDE_PAD + plan::LOGO + plan::LOGO_GAP, y(h), w, h]]
}

/// A secondary monitor's right island's controls: the clock and, when there is one, the bell, in the order and at the distances
/// `right.rs` builds them (padding, clock, gap, bell).
pub fn right_controls_secondary(clock_width: f32, bell: bool) -> Vec<Box4> {
    let y = |h: f32| (SIDE_HEIGHT - h) / 2.0;
    let mut out = vec![[plan::SIDE_PAD, y(plan::CLOCK_H), clock_width, plan::CLOCK_H]];
    if bell {
        out.push([plan::SIDE_PAD + clock_width + plan::RIGHT_GAP, y(plan::BUTTON), plan::BUTTON, plan::BUTTON]);
    }
    out
}

/// What the tray strip shows in the right island: how many icon cells and whether there is a chevron.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrayShape {
    pub visible: usize,
    pub chevron: bool,
}

/// The right island's controls: the tray strip's cells and chevron (when there is a strip, which makes the island `tray_extra` units
/// wider), the island's own `buttons` (network, volume, Windows Security, safe removal: as many as it shows now, whichever they are),
/// the clock and the bell, in the order and at the distances `right.rs` builds them.
pub fn right_controls(clock_width: f32, tray: Option<TrayShape>, tray_extra: f32, buttons: usize) -> Vec<Box4> {
    right_controls_with(clock_width, tray, tray_extra, &vec![plan::BUTTON; buttons])
}

/// As [`right_controls`], with each of the island's own buttons as wide as `widths` says (the battery block's is wider).
pub fn right_controls_with(clock_width: f32, tray: Option<TrayShape>, tray_extra: f32, widths: &[f32]) -> Vec<Box4> {
    right_controls_with_bell(clock_width, tray, tray_extra, widths, true)
}

/// As [`right_controls_with`], omitting the notification bell box when `bell` is false (issue 8332).
pub fn right_controls_with_bell(clock_width: f32, tray: Option<TrayShape>, tray_extra: f32, widths: &[f32], bell: bool) -> Vec<Box4> {
    let y = |h: f32| (SIDE_HEIGHT - h) / 2.0;
    let mut out = Vec::new();
    let mut x = plan::SIDE_PAD;
    if let Some(t) = tray {
        for j in 0..t.visible {
            // The hit cells include the padding around the visible icons.
            let [bx, by, bw, bh] = ts::hit_cell_box_with_chevron(j, t.chevron);
            out.push([x + bx, by, bw, bh]);
        }
        if t.chevron {
            out.push([x + ts::chevron_x_for(t.visible, ts::chevron_left()), y(ts::CELL), ts::CHEVRON_W, ts::CELL]);
        }
        x += tray_extra;
    }
    // the island's own buttons, a gap between two of them, then (when there is any) the separator between its gaps: `right.rs`
    let mut at = x;
    for w in widths {
        out.push([at, y(plan::BUTTON), *w, plan::BUTTON]);
        at += w + plan::RIGHT_GAP;
    }
    let clock = x + plan::status_block_of(widths);
    out.push([clock, y(plan::CLOCK_H), clock_width, plan::CLOCK_H]);
    if bell {
        let bell_x = clock + clock_width + plan::RIGHT_GAP;
        out.push([bell_x, y(plan::BUTTON), plan::BUTTON, plan::BUTTON]);
    }
    out
}

/// A side island's empty glass at `point` (dock units from its glass's top left corner)? `width` and `height` are the glass's as it
/// is drawn now (`host::side_height_on`: the usual `SIDE_HEIGHT`, or more for the setting that makes the side islands as tall as the
/// dock). The `controls` are worked out for the usual height; they are centred in the glass, so in a taller one they stand lower by
/// half the difference.
pub fn side_is_empty(width: f32, height: f32, controls: &[Box4], point: (f32, f32)) -> bool {
    let down = (height - SIDE_HEIGHT) / 2.0;
    let moved: Vec<Box4> = controls.iter().map(|b| [b[0], b[1] + down, b[2], b[3]]).collect();
    empty_spot::is_empty([0.0, 0.0, width, height], radius(), &moved, point)
}

/// One icon of the middle island as a right click sees it: the icon's own square and, under it, the strip down to the running mark's
/// lower edge. The mark is a child of the icon in the view but drawn outside the icon's square, so the toolkit does not count a click on
/// it as a click on the icon; here it is the icon's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IconBox {
    /// The index of the icon's item (the slot index; slots and items run in step).
    pub ix: usize,
    /// The icon's square.
    pub icon: Box4,
    /// The strip under the square down to the mark's lower edge, as wide as the square.
    pub mark: Box4,
}

impl IconBox {
    /// The icon and the strip under it as one box.
    pub fn whole(&self) -> Box4 {
        [self.icon[0], self.icon[1], self.icon[2], self.icon[3] + self.mark[3]]
    }
}

/// The middle island's empty glass at `point` (dock units in the window's own coordinates, like `plan::DockPicture`): on the glass as
/// it is drawn at this moment and on none of the icons or the marks under them (an icon grown out of the glass is a control over the
/// glass too).
pub fn middle_is_empty(glass: Box4, icons: &[IconBox], point: (f32, f32)) -> bool {
    let wholes: Vec<Box4> = icons.iter().map(IconBox::whole).collect();
    empty_spot::is_empty(glass, radius(), &wholes, point)
}

/// How far the room of the icon at `i` reaches past its square on the left and on the right: half the gap to the next icon and, when the
/// icon is drawn smaller than at rest, what it has shrunk by. In the thin Dock the icons get smaller and keep their centres, so the glass
/// between two of them is much wider than the gap, and most of it was nobody's (issue 5796). Never past the middle to a neighbour: with
/// "compact when thin" the icons stand closer together.
fn room_sides(icons: &[IconBox], i: usize) -> (f32, f32) {
    let (x, w) = (icons[i].icon[0], icons[i].icon[2]);
    let want = rf_win::dock::layout::icon_gap() / 2.0 + shrunk_by(&icons[i]);
    let left = i.checked_sub(1).map_or(want, |p| want.min((x - icons[p].icon[0] - icons[p].icon[2]) / 2.0));
    let right = icons.get(i + 1).map_or(want, |n| want.min((n.icon[0] - x - w) / 2.0));
    (left.max(0.0), right.max(0.0))
}

/// What an icon has lost on each side against its size at rest.
fn shrunk_by(icon: &IconBox) -> f32 {
    ((rf_win::dock::layout::ICON_REST - icon.icon[2]) / 2.0).max(0.0)
}

/// The part of each icon's hit area that reaches from the icon's bottom (including its running mark) to the window edge. As wide
/// as its room ([`cell_owner`]): under the glass only these boxes are in the window's region, so half a gap left out on each side
/// stayed dead at the screen's edge although the click would have been the icon's (issue 5796).
pub fn edge_boxes(icons: &[IconBox], edge: f32) -> Vec<Box4> {
    icons
        .iter()
        .enumerate()
        .filter_map(|(i, b)| {
            let (left, right) = room_sides(icons, i);
            let bottom = b.icon[1] + b.icon[3];
            let height = edge - bottom;
            (height.is_finite() && height > 0.0).then_some([b.icon[0] - left, bottom, b.icon[2] + left + right, height])
        })
        .collect()
}

/// The item whose room `point` is in, its square aside (that has clicks of its own): from the glass's upper edge (`top`) down to the
/// window edge, and half the gap to the next icon on each side, as a button of Windows' taskbar takes a click anywhere in its room
/// (issue 5796). The glass at the row's ends and round a separator is nobody's. In the gap between two icons the double click and the
/// dock's menu come first ([`in_gap`]).
pub fn cell_owner(icons: &[IconBox], point: (f32, f32), top: f32, edge: f32) -> Option<usize> {
    icons
        .iter()
        .enumerate()
        .find(|(i, b)| {
            let (left, right) = room_sides(icons, *i);
            empty_spot::contains([b.icon[0] - left, top, b.icon[2] + left + right, edge - top], point)
        })
        .map(|(_, b)| b)
        .filter(|b| !empty_spot::contains(b.icon, point))
        .map(|b| b.ix)
}

/// The empty glass beside the icons, not above or below one: a double click there shows the desktop and a right click opens the dock's
/// menu, though a single click is the nearer icon's. Beside an icon that is drawn smaller than at rest, the place it has at rest is still
/// the icon's: only what is a gap at rest is one here.
pub fn in_gap(glass: Box4, icons: &[IconBox], point: (f32, f32)) -> bool {
    middle_is_empty(glass, icons, point) && !icons.iter().any(|b| {
        let more = shrunk_by(b);
        point.0 >= b.icon[0] - more && point.0 < b.icon[0] + b.icon[2] + more
    })
}

/// Where the icons' rooms begin above the glass `glass`. The window takes the pointer a little beyond the glass's outline
/// (`rf_win::dock::hit::EDGE_SLACK`, after rounding outward: under 2 px), and a click in that line landed on the Dock and was nobody's:
/// at the very top edge nothing opened (issue 5796). In the Dock's own units, for its smallest size too; the window's region ends it.
pub fn rooms_top(glass: Box4) -> f32 {
    glass[1] - 3.0
}

/// The item whose square or room is under the pointer; used to keep a press and release on the same item.
pub fn item_at(icons: &[IconBox], point: (f32, f32), top: f32, edge: f32) -> Option<usize> {
    icons.iter().find(|b| empty_spot::contains(b.icon, point)).map(|b| b.ix).or_else(|| cell_owner(icons, point, top, edge))
}

/// The boxes of the icons of a picture of the middle island, window coordinates in dock units (the icons stand on one baseline;
/// `mark_drop` is how far the running mark's lower edge is below the icons' bottom edge). An iterator so that the view, which makes
/// them on every frame of the magnification, can reuse one list.
pub fn middle_icon_boxes<'a>(
    slots: &'a [rf_win::dock::hover::Slot],
    pic: &'a plan::DockPicture,
    margin_top: f32,
    baseline: f32,
    mark_drop: f32,
) -> impl Iterator<Item = IconBox> + 'a {
    let bottom = margin_top + rf_win::dock::layout::MIDDLE_HEIGHT - baseline;
    slots
        .iter()
        .zip(&pic.items)
        .enumerate()
        .filter(|(_, (s, _))| **s == rf_win::dock::hover::Slot::Icon)
        .map(move |(ix, (_, &(x, w)))| IconBox { ix, icon: [x, bottom - w, w, w], mark: [x, bottom, w, mark_drop] })
}

/// The boxes of the task buttons of the One bar with window titles: each `w` wide and `TASK_BTN_H` high, centred in the glass.
pub fn task_icon_boxes<'a>(slots: &'a [rf_win::dock::hover::Slot], pic: &'a plan::DockPicture) -> impl Iterator<Item = IconBox> + 'a {
    let y = pic.glass[1] + (pic.glass[3] - plan::TASK_BTN_H) / 2.0;
    slots
        .iter()
        .zip(&pic.items)
        .enumerate()
        .filter(|(_, (s, _))| **s == rf_win::dock::hover::Slot::Icon)
        .map(move |(ix, (_, &(x, w)))| IconBox { ix, icon: [x, y, w, plan::TASK_BTN_H], mark: [x, y + plan::TASK_BTN_H, w, 0.0] })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rf_win::dock::clock::ClockLines;

    #[test]
    fn a_secondary_islands_controls_end_where_their_widths_do() {
        use rf_win::dock::monitors::Search;
        let lines = ClockLines { time: "14:05".into(), date: "12.11.2026".into() };
        let cw = plan::clock_width(&lines);
        for search in [Search::Field, Search::Button] {
            let c = left_controls_secondary(search);
            let last = c.last().unwrap();
            assert_eq!(last[0] + last[2] + plan::SIDE_PAD, plan::left_width_secondary(search), "{search:?}");
        }
        for bell in [true, false] {
            let c = right_controls_secondary(cw, bell);
            let last = c.last().unwrap();
            assert_eq!(last[0] + last[2] + if bell { plan::SIDE_PAD } else { plan::SIDE_PAD }, plan::right_width_secondary(cw, bell), "bell {bell}");
        }
        // the field's own box is the primary's, so a right click on it is the field's on every monitor
        assert_eq!(left_controls_secondary(Search::Field), left_controls());
        // the clock and the bell are controls; between them is empty glass
        let w = plan::right_width_secondary(cw, true);
        let c = right_controls_secondary(cw, true);
        assert!(!side_is_empty(w, SIDE_HEIGHT, &c, (plan::SIDE_PAD + 10.0, 24.0)));
        assert!(side_is_empty(w, SIDE_HEIGHT, &c, (plan::SIDE_PAD + cw + 1.0, 24.0)), "the gap between the clock and the bell");
        assert!(!side_is_empty(w, SIDE_HEIGHT, &c, (plan::SIDE_PAD + cw + plan::RIGHT_GAP + 10.0, 24.0)), "the bell");
    }

    #[test]
    fn the_left_island_has_two_controls_and_the_rest_is_empty_glass() {
        let w = plan::left_width(Some("12°"));
        let c = left_controls();
        assert_eq!(c.len(), 2);
        // on the logo, on the field's two ends
        for p in [(24.0, 24.0), (50.0, 24.0), (265.0, 24.0)] {
            assert!(!side_is_empty(w, SIDE_HEIGHT, &c, p), "{p:?}");
        }
        // between them, above the field, and the weather (shown, not a control)
        for p in [(44.0, 24.0), (150.0, 4.0), (150.0, 44.0), (w - 30.0, 24.0), (w - 5.0, 24.0)] {
            assert!(side_is_empty(w, SIDE_HEIGHT, &c, p), "{p:?}");
        }
    }

    #[test]
    fn the_controls_are_where_the_view_puts_them() {
        // the view: padding, the logo, the gap, the field (flex row, items centred in the 48 px island)
        let c = left_controls();
        assert_eq!(c[0], [8.0, 8.0, 32.0, 32.0]);
        assert_eq!(c[1], [48.0, 8.0, 220.0, 32.0]);
        // the field ends where the island's content does, without the weather
        assert_eq!(c[1][0] + c[1][2] + plan::SIDE_PAD, plan::left_width(None));
    }

    #[test]
    fn the_right_island_without_a_strip() {
        let lines = ClockLines { time: "14:05".into(), date: "12.11.2026".into() };
        let cw = plan::clock_width(&lines);
        let c = right_controls(cw, None, 0.0, 2);
        assert_eq!(c.len(), 4);
        let w = plan::right_width(&lines);
        // the bell ends where the content does
        let bell = c[3];
        assert_eq!(bell[0] + bell[2] + plan::SIDE_PAD, w);
        // a symbol, the clock, the bell are theirs; the separator between the volume symbol and the clock, and the padding, are glass
        assert!(!side_is_empty(w, SIDE_HEIGHT, &c, (8.0 + 16.0, 24.0)));
        assert!(!side_is_empty(w, SIDE_HEIGHT, &c, (c[2][0] + 3.0, 24.0)));
        assert!(!side_is_empty(w, SIDE_HEIGHT, &c, (bell[0] + 16.0, 24.0)));
        let sep = c[1][0] + c[1][2] + plan::RIGHT_SEP_GAP;
        assert!(side_is_empty(w, SIDE_HEIGHT, &c, (sep + 0.5, 24.0)), "the separator is not a control");
        assert!(side_is_empty(w, SIDE_HEIGHT, &c, (c[0][0] + c[0][2] + 1.0, 24.0)), "the gap between the two symbols");
        assert!(side_is_empty(w, SIDE_HEIGHT, &c, (c[2][0] + 3.0, 2.0)), "above the clock's block");
    }

    #[test]
    fn the_tray_strip_cells_and_the_chevron_are_controls_and_push_the_symbols_right() {
        let lines = ClockLines { time: "14:05".into(), date: "12.11.2026".into() };
        let cw = plan::clock_width(&lines);
        let shape = TrayShape { visible: 3, chevron: true };
        let extra = ts::Layout { visible: vec![0, 1, 2], overflow: vec![], chevron: true }.extra_width();
        let c = right_controls(cw, Some(shape), extra, 2);
        assert_eq!(c.len(), 3 + 1 + 4);
        let w = plan::right_width(&lines) + extra;
        for j in 0..3 {
            assert!(!side_is_empty(w, SIDE_HEIGHT, &c, (8.0 + j as f32 * ts::CELL + 12.0, 24.0)), "cell {j}");
        }
        assert!(!side_is_empty(w, SIDE_HEIGHT, &c, (8.0 + 3.0 * ts::CELL + 12.0, 24.0)), "the chevron");
        // the thin separator after the strip and its gaps are glass
        assert!(side_is_empty(w, SIDE_HEIGHT, &c, (8.0 + 3.0 * ts::CELL + ts::CHEVRON_W + 2.0, 24.0)));
        // the first symbol starts after the strip, its separator and gaps; the bell still ends where the content does
        assert_eq!(c[4][0], 8.0 + extra);
        let bell = c.last().unwrap();
        assert_eq!(bell[0] + bell[2] + plan::SIDE_PAD, w);
        // a strip with nothing in it but the chevron
        let only = right_controls(cw, Some(TrayShape { visible: 0, chevron: true }), ts::Layout { visible: vec![], overflow: vec![0], chevron: true }.extra_width(), 2);
        assert_eq!(only.len(), 1 + 4);
    }

    #[test]
    fn the_middle_island_is_empty_between_the_icons_and_not_on_them() {
        use rf_win::dock::hover::Slot;
        let slots = [Slot::Icon, Slot::Icon, Slot::Separator, Slot::Icon];
        let width = plan::middle_width_at_rest(3, 1);
        let rest = plan::rest_layout(&slots, width);
        let margins = [44.0, 12.0, 44.0, 4.0];
        let frame = rf_win::dock::magnify::Frame::at_rest(&rest, width);
        let pic = plan::picture(&frame, &slots, margins, 12.0);
        let boxes: Vec<IconBox> = middle_icon_boxes(&slots, &pic, margins[1], 12.0, 7.0).collect();
        assert_eq!(boxes.len(), 3);
        assert_eq!(boxes.iter().map(|b| b.ix).collect::<Vec<_>>(), vec![0, 1, 3], "the separator's slot is not an icon, the item indices run on");
        // the first icon: 44 px wide, standing 12 px above the island's bottom (the glass is 72 high, from y 12)
        assert_eq!(boxes[0].icon, [44.0 + 12.0, 12.0 + 72.0 - 12.0 - 44.0, 44.0, 44.0]);
        let glass = pic.glass;
        let centre_of = |b: Box4| (b[0] + b[2] / 2.0, b[1] + b[3] / 2.0);
        for b in &boxes {
            assert!(!middle_is_empty(glass, &boxes, centre_of(b.icon)));
        }
        // the 10 px gap between the first two icons, the padding at the left, the separator
        let first = boxes[0].icon;
        let gap_x = first[0] + first[2] + 5.0;
        assert!(middle_is_empty(glass, &boxes, (gap_x, first[1] + 20.0)));
        assert!(middle_is_empty(glass, &boxes, (glass[0] + 8.0, glass[1] + 36.0)));
        // the running mark: 7 px under the icons' bottom edge (the glass ends 12 px under it). The strip down to the mark's lower edge is
        // the icon's: not empty glass, and a right click there is that icon's; under it, down to the glass's edge, is empty again
        let bottom = first[1] + first[3];
        for dy in [0.5, 3.0, 6.9] {
            let p = (first[0] + 20.0, bottom + dy);
            assert!(!middle_is_empty(glass, &boxes, p), "the mark under the icon is the icon's, +{dy}");
            assert_eq!(cell_owner(&boxes, p, glass[1], 200.0), Some(0));
        }
        assert!(middle_is_empty(glass, &boxes, (first[0] + 20.0, bottom + 7.5)), "under the mark");
        let owner = |p| cell_owner(&boxes, p, glass[1], 200.0);
        assert_eq!(owner((first[0] + 20.0, bottom + 7.5)), Some(0), "under the mark is the icon's room too");
        assert_eq!(owner(centre_of(first)), None, "the icon's own square has its own click");
        assert_eq!(owner((boxes[2].icon[0] + 1.0, bottom + 1.0)), Some(3), "the third icon is item 3");
        let sep = pic.items[2];
        assert!(middle_is_empty(glass, &boxes, (sep.0 + 0.5, glass[1] + 36.0)), "the separator");
        // the margin of the window above the glass is nobody's
        assert!(!middle_is_empty(glass, &boxes, (gap_x, 2.0)));
    }

    #[test]
    fn an_icon_takes_clicks_in_the_whole_room_round_it() {
        // two icons a gap apart, a separator's room, a third; the glass from 20 to 60, the window edge at 100
        let icon = |ix, x| IconBox { ix, icon: [x, 30.0, 44.0, 20.0], mark: [x, 50.0, 44.0, 4.0] };
        let icons = [icon(0, 10.0), icon(1, 64.0), icon(3, 129.0)];
        let owner = |x, y| cell_owner(&icons, (x, y), 20.0, 100.0);
        assert_eq!(owner(20.0, 21.0), Some(0), "above the icon");
        assert_eq!(owner(20.0, 99.0), Some(0), "below it, to the window edge");
        assert_eq!((owner(58.9, 40.0), owner(59.0, 40.0)), (Some(0), Some(1)), "the gap is shared, with nothing left between");
        assert_eq!(owner(20.0, 40.0), None, "the icon's own square has its own click");
        assert_eq!((owner(4.9, 40.0), owner(118.0, 40.0)), (None, None), "the row's end and the separator are the glass's");
        assert_eq!((owner(20.0, 19.9), owner(20.0, 100.0)), (None, None), "off the glass and past the edge");
        // between two icons the double click and the dock's menu stay the glass's; above, on and below an icon they are not
        let gap = |x, y| in_gap([0.0, 20.0, 190.0, 40.0], &icons, (x, y));
        assert!(gap(56.0, 40.0) && gap(62.0, 40.0) && gap(118.0, 40.0), "between the icons and round the separator");
        assert!(!gap(20.0, 22.0) && !gap(20.0, 40.0) && !gap(20.0, 58.0), "above, on and below an icon");
        assert!(!gap(59.0, 70.0), "under the glass");
        // a press on the icon that is let go beside it stays on the same item
        assert_eq!(item_at(&icons, (20.0, 40.0), 20.0, 100.0), Some(0));
        assert_eq!(item_at(&icons, (56.0, 40.0), 20.0, 100.0), Some(0));
    }

    /// Issue 5796: the thin Dock draws its icons smaller round the same centres. Each keeps the room it has at rest.
    #[test]
    fn a_small_icon_of_the_thin_dock_keeps_its_whole_room() {
        // the icons of the test above at half their size
        let icon = |ix, x: f32| IconBox { ix, icon: [x + 11.0, 30.0, 22.0, 20.0], mark: [x + 11.0, 50.0, 22.0, 4.0] };
        let icons = [icon(0, 10.0), icon(1, 64.0), icon(3, 129.0)];
        let owner = |x| cell_owner(&icons, (x, 40.0), 20.0, 100.0);
        assert_eq!((owner(5.0), owner(44.0), owner(58.9), owner(59.0), owner(74.0)), (Some(0), Some(0), Some(0), Some(1), Some(1)));
        assert_eq!((owner(4.9), owner(118.0)), (None, None), "the row's end and the separator are still the glass's");
        assert_eq!(edge_boxes(&icons, 100.0)[0], [5.0, 50.0, 54.0, 50.0], "and so down to the edge of the screen");
        let gap = |x| in_gap([0.0, 20.0, 190.0, 40.0], &icons, (x, 40.0));
        assert!(!gap(44.0) && gap(56.0) && gap(118.0), "a click beside a small icon does not wait for a second one");
        // closer together, the rooms meet in the middle and do not lie over each other
        let close = [icon(0, 10.0), icon(1, 40.0)];
        let owner = |x| cell_owner(&close, (x, 40.0), 20.0, 100.0);
        assert_eq!((owner(46.9), owner(47.0)), (Some(0), Some(1)));
    }

    /// Issue 5796: the line of pixels the Dock's window takes above its glass opens the icon under it.
    #[test]
    fn a_click_on_the_docks_top_edge_is_the_icons_below_it() {
        let glass = [44.0, 12.4, 600.0, 48.0];
        let icons = [IconBox { ix: 4, icon: [100.0, 20.0, 32.0, 32.0], mark: [100.0, 52.0, 32.0, 4.0] }];
        let region = rf_win::dock::hit::parts(glass, 20.0, &[], 700, 100);
        let top = (0..100).find(|&y| rf_win::dock::hit::takes_pointer(&region, 116, y)).unwrap();
        assert!((top as f32) < glass[1], "the window takes the pointer above the glass");
        let point = (116.0, top as f32);
        assert_eq!(cell_owner(&icons, point, rooms_top(glass), 100.0), Some(4));
        assert_eq!(item_at(&icons, point, rooms_top(glass), 100.0), Some(4));
    }

    #[test]
    fn the_screen_edge_strip_belongs_only_to_the_item_above_it() {
        let icons = [
            IconBox { ix: 2, icon: [10.0, 30.0, 44.0, 20.0], mark: [10.0, 50.0, 44.0, 4.0] },
            IconBox { ix: 5, icon: [104.0, 30.0, 44.0, 20.0], mark: [104.0, 50.0, 44.0, 4.0] },
        ];
        assert_eq!(cell_owner(&icons, (15.0, 52.0), 20.0, 100.0), Some(2), "the running-mark strip belongs to its item");
        let side = rf_win::dock::layout::icon_gap() / 2.0;
        let edge = edge_boxes(&icons, 100.0);
        assert_eq!(edge, [[10.0 - side, 50.0, 44.0 + 2.0 * side, 50.0], [104.0 - side, 50.0, 44.0 + 2.0 * side, 50.0]]);
        let region = rf_win::dock::hit::parts([0.0; 4], 0.0, &edge, 160, 100);
        assert!(rf_win::dock::hit::takes_pointer(&region, 15, 80));
        assert!(rf_win::dock::hit::takes_pointer(&region, 55, 80), "half the gap beside an icon is its room down to the edge");
        assert!(!rf_win::dock::hit::takes_pointer(&region, 79, 80), "farther from any icon it stays click-through");
    }

    #[test]
    fn an_icon_grown_out_of_the_glass_keeps_its_box_while_the_pointer_is_on_it() {
        use rf_win::dock::hover::Slot;
        let slots = vec![Slot::Icon; 5];
        let width = plan::middle_width_at_rest(5, 0);
        let rest = plan::rest_layout(&slots, width);
        let centre = rest[2].0 + rest[2].1 / 2.0;
        let margins = [44.0, 12.0, 44.0, 4.0];
        let frame = rf_win::dock::magnify::frame(&slots, &rest, width, centre, 1.0, rf_win::dock::magnify::Strength::Full, width + 80.0);
        let pic = plan::picture(&frame, &slots, margins, 12.0);
        let boxes: Vec<IconBox> = middle_icon_boxes(&slots, &pic, margins[1], 12.0, 7.0).collect();
        // the biggest icon reaches over the glass's top edge, and its top is a control, not empty glass
        let big = boxes.iter().map(|b| b.icon).fold([0.0, 0.0, 0.0, 0.0], |a, b| if b[3] > a[3] { b } else { a });
        assert!(big[1] < pic.glass[1], "it stands out of the glass: {big:?}");
        assert!(!middle_is_empty(pic.glass, &boxes, (big[0] + big[2] / 2.0, big[1] + 1.0)));
    }

    /// The island's own buttons: each a button wide with a gap between two, then the separator between its gaps, then the clock; one
    /// more button pushes the clock and the bell a button and a gap further. With none the clock starts at the padding.
    #[test]
    fn the_islands_own_buttons_stand_before_the_clock_however_many_there_are() {
        let lines = ClockLines { time: "14:05".into(), date: "12.11.2026".into() };
        let cw = plan::clock_width(&lines);
        let step = plan::BUTTON + plan::RIGHT_GAP;
        for n in 0..=4usize {
            let c = right_controls(cw, None, 0.0, n);
            assert_eq!(c.len(), n + 2, "{n} buttons, the clock, the bell");
            for (i, b) in c[..n].iter().enumerate() {
                assert_eq!(*b, [plan::SIDE_PAD + i as f32 * step, (SIDE_HEIGHT - plan::BUTTON) / 2.0, plan::BUTTON, plan::BUTTON]);
            }
            let (clock, bell) = (c[n], c[n + 1]);
            assert_eq!(clock[0], plan::SIDE_PAD + plan::status_block(n));
            assert_eq!(bell[0], clock[0] + cw + plan::RIGHT_GAP);
            // the bell ends where the island's width says the content ends
            assert_eq!(bell[0] + bell[2] + plan::SIDE_PAD, plan::right_width_for(&lines, n));
        }
        assert_eq!(plan::status_block(0), 0.0, "no button: no separator either");
        assert_eq!(plan::status_block(3) - plan::status_block(2), step);
        assert_eq!(plan::right_width(&lines), plan::right_width_for(&lines, 2), "the usual two");
    }

    /// The battery block's wider button: the buttons after it, the clock and the bell move by what it adds, and the island is that
    /// much wider.
    #[test]
    fn a_wider_battery_button_moves_what_comes_after_it() {
        let lines = ClockLines { time: "14:05".into(), date: "12.11.2026".into() };
        let cw = plan::clock_width(&lines);
        let extra = plan::BATTERY_BLOCK_BUTTON - plan::BUTTON;
        let plain = right_controls(cw, None, 0.0, 3);
        let wide = right_controls_with(cw, None, 0.0, &[plan::BUTTON, plan::BATTERY_BLOCK_BUTTON, plan::BUTTON]);
        let without_bell = right_controls_with_bell(cw, None, 0.0, &[plan::BUTTON, plan::BATTERY_BLOCK_BUTTON, plan::BUTTON], false);
        assert_eq!(without_bell.len() + 1, wide.len());
        assert_eq!(without_bell.last(), wide.get(wide.len() - 2));
        assert_eq!(wide[0], plain[0]);
        assert_eq!((wide[1][0], wide[1][2]), (plain[1][0], plan::BATTERY_BLOCK_BUTTON));
        for i in 2..5 {
            assert_eq!(wide[i][0], plain[i][0] + extra, "box {i}");
        }
        assert_eq!(plan::right_width_with(&lines, &[plan::BUTTON, plan::BATTERY_BLOCK_BUTTON, plan::BUTTON]), plan::right_width_for(&lines, 3) + extra);
    }

    /// In a glass taller than the usual one the controls are centred all the same: a point that was on a control is on it half the
    /// difference lower, and the glass above and below it is empty glass.
    #[test]
    fn in_a_taller_glass_the_controls_stand_lower_by_half_the_difference() {
        let lines = ClockLines { time: "14:05".into(), date: "12.11.2026".into() };
        let c = right_controls(plan::clock_width(&lines), None, 0.0, 2);
        let w = plan::right_width(&lines);
        let tall = rf_win::dock::layout::MIDDLE_HEIGHT;
        let x = plan::SIDE_PAD + 16.0;
        assert!(!side_is_empty(w, SIDE_HEIGHT, &c, (x, 24.0)));
        assert!(!side_is_empty(w, tall, &c, (x, 36.0)), "the middle of the tall glass");
        assert!(side_is_empty(w, tall, &c, (x, 12.0)), "above the button in the tall glass");
        assert!(side_is_empty(w, tall, &c, (x, 62.0)), "below it");
        assert!(!side_is_empty(w, tall, &c, (x, 80.0)), "outside the glass is not its empty glass");
    }
}
