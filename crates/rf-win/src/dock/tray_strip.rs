//! The tray strip in the right island and its overflow panel (shell plan increment D3): the arithmetic and the decisions that need
//! neither a window nor a tray host. Where the icons lie and how many fit, what the overflow panel looks like, where a dragged icon
//! lands, which click a pointer or a key means, and how the keyboard walks the strip and the panel. All of it pure and tested; the one
//! call into Windows at the end only asks for the foreground.
//!
//! THE STRIP is a row of cells, [`CELL`] logical px wide (the 16 px picture centred in it), at the left end of the right island's
//! content, then a chevron cell, then a thin separator, then the island's own symbols. As many cells as fit [`strip_limit`], the rest
//! (and the icons the user hid) are in the overflow panel the chevron opens. The island is anchored at the right edge of the screen,
//! so it grows to the LEFT by [`Layout::extra_width`] and everything that was there stays where it was.
//!
//! WHERE THE ORDER COMES FROM is `tray_order` (the user's list and the file); this module takes its [`Arrangement`](super::tray_order::Arrangement)
//! as plain indexes and flags.

use super::layout::{Rect, px};
use super::tray_order::Dest;

// ---------------------------------------------------------------- the strip

/// The picture, logical px (at 100 %).
pub const ICON: f32 = 16.0;
/// A cell of the strip: the picture and room around it. The cell's HEIGHT always; its width unless the tray is compact.
pub const CELL: f32 = 24.0;
/// A cell's width in the compact tray: the 16 px picture and one px on each side (issue 34, with a picture of Windows' tray under a
/// mod that sets "Tray icon width: 18": "Been using these mod and it makes tray compact").
pub const CELL_COMPACT: f32 = 18.0;
/// A cell's width with wider tray spacing (issue 7357): more breathing room between the 16 px pictures.
pub const CELL_WIDE: f32 = 30.0;

/// Whether the tray is compact (Settings > Dock). One strip in one process: the app sets it when it reads its settings
/// ([`set_compact`]) and everything that places a cell asks [`cell_w`].
static COMPACT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static WIDE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A cell's width for the setting.
pub const fn cell_width_for(compact: bool) -> f32 {
    if compact { CELL_COMPACT } else { CELL }
}

/// A cell's width for both compact and wide tray settings (issue 7357). Compact takes precedence when both are set.
pub const fn cell_width_for_spacing(compact: bool, wide: bool) -> f32 {
    if compact {
        CELL_COMPACT
    } else if wide {
        CELL_WIDE
    } else {
        CELL
    }
}

/// Sets the compact tray on or off. True when that changed something (the strip has to be laid out again).
pub fn set_compact(on: bool) -> bool {
    COMPACT.swap(on, std::sync::atomic::Ordering::Relaxed) != on
}

/// Sets wider tray icon spacing on or off (issue 7357). True when that changed something.
pub fn set_wide(on: bool) -> bool {
    WIDE.swap(on, std::sync::atomic::Ordering::Relaxed) != on
}

/// A cell's width now, logical px.
pub fn cell_w() -> f32 {
    cell_width_for_spacing(
        COMPACT.load(std::sync::atomic::Ordering::Relaxed),
        WIDE.load(std::sync::atomic::Ordering::Relaxed),
    )
}

// Two rows (issue 34: "compact is too small on a wide screen", two rows at the normal size, as Windows 7's taller taskbar had): the
// cells are filled column by column, the upper one first, and the strip is as wide as half its icons.

/// A cell's height with two rows: the 16 px picture and 2 px above and below; two of them fit the island's 48 px with room.
pub const CELL_H2: f32 = 20.0;
static TWO_ROWS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Sets two rows on or off. True when that changed something.
pub fn set_two_rows(on: bool) -> bool {
    TWO_ROWS.swap(on, std::sync::atomic::Ordering::Relaxed) != on
}

/// Whether the overflow chevron (`^`) stands to the left of the pinned tray icons instead of to the right (issue 6354). Off by default.
static CHEVRON_LEFT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Sets the overflow chevron position (left of icons vs right of icons). True when that changed something.
pub fn set_chevron_left(on: bool) -> bool {
    CHEVRON_LEFT.swap(on, std::sync::atomic::Ordering::Relaxed) != on
}

/// Whether the overflow chevron currently stands to the left of the pinned tray icons.
pub fn chevron_left() -> bool {
    CHEVRON_LEFT.load(std::sync::atomic::Ordering::Relaxed)
}

/// Where the icon cells start in the strip block (logical px from its left) when `chevron` is shown and `left` is set.
pub const fn cells_x_for(chevron: bool, left: bool) -> f32 {
    if chevron && left { CHEVRON_W } else { 0.0 }
}

/// How many rows the strip has now (1 or 2).
pub fn rows() -> usize {
    if TWO_ROWS.load(std::sync::atomic::Ordering::Relaxed) { 2 } else { 1 }
}

/// A cell's height for `rows`, logical px.
pub const fn cell_height_for(rows: usize) -> f32 {
    if rows >= 2 { CELL_H2 } else { CELL }
}

/// The strip block's height for `rows`: the rows of cells (the chevron is one ordinary cell high, centred in it).
pub const fn strip_height_for(rows: usize) -> f32 {
    if rows >= 2 { 2.0 * CELL_H2 } else { CELL }
}

/// The strip block's height now.
pub fn strip_h() -> f32 {
    strip_height_for(rows())
}

/// How many columns `n` cells take in `rows` rows.
pub const fn cols_for(n: usize, rows: usize) -> usize {
    let r = if rows == 0 { 1 } else { rows };
    n.div_ceil(r)
}

/// Cell `j`'s box in the strip block (logical px from the block's top left corner): column by column, the upper cell first.
pub fn cell_box_for(j: usize, rows: usize, cell_w: f32) -> [f32; 4] {
    let r = rows.max(1);
    let h = cell_height_for(r);
    [(j / r) as f32 * cell_w, (j % r) as f32 * h, cell_w, h]
}

/// Cell `j`'s box now.
pub fn cell_box(j: usize) -> [f32; 4] {
    cell_box_for(j, rows(), cell_w())
}

/// Cell `j`'s box in the strip block when `chevron` may stand to the left of the icons (issue 6354).
pub fn cell_box_with_chevron(j: usize, chevron: bool) -> [f32; 4] {
    let mut b = cell_box(j);
    b[0] += cells_x_for(chevron, chevron_left());
    b
}
/// The cell's click target spans the island's cross-axis padding. Adjacent
/// rows divide that space at their midpoint.
pub fn hit_cell_box_for(j: usize, rows: usize, cell_w: f32) -> [f32; 4] {
    let r = rows.max(1);
    let h = super::layout::SIDE_HEIGHT / r as f32;
    [(j / r) as f32 * cell_w, (j % r) as f32 * h, cell_w, h]
}

/// Cell `j`'s click target now.
pub fn hit_cell_box(j: usize) -> [f32; 4] {
    hit_cell_box_for(j, rows(), cell_w())
}

/// Cell `j`'s click target when `chevron` may stand to the left of the icons (issue 6354).
pub fn hit_cell_box_with_chevron(j: usize, chevron: bool) -> [f32; 4] {
    let mut b = hit_cell_box(j);
    b[0] += cells_x_for(chevron, chevron_left());
    b
}

/// Where the chevron stands in the block (logical px from its left) for `visible` cells and `left` position.
pub fn chevron_x_for(visible: usize, left: bool) -> f32 {
    if left { 0.0 } else { cols_for(visible, rows()) as f32 * cell_w() }
}

/// Where the chevron stands in the block (logical px from its left) after `visible` cells.
pub fn chevron_x(visible: usize) -> f32 {
    chevron_x_for(visible, chevron_left())
}
/// The chevron's cell.
pub const CHEVRON_W: f32 = 24.0;

/// The chevron's click target spans the island's cross-axis padding.
pub fn hit_chevron_box(visible: usize) -> [f32; 4] {
    [chevron_x(visible), 0.0, CHEVRON_W, super::layout::SIDE_HEIGHT]
}

/// The most room the strip block (cells and chevron) may take, logical px.
pub const MAX_STRIP_W: f32 = 240.0;
/// The island's padding before its first item (the same number as `rf-app`'s `plan::SIDE_PAD`; a test there keeps them equal).
pub const SIDE_PAD: f32 = 8.0;
/// Space on each side of the thin separator after the strip.
pub const SEP_GAP: f32 = 8.0;
pub const SEP_W: f32 = 1.0;

/// How wide the strip block may be on a screen `work_width` logical px wide: a quarter of the screen, at most [`MAX_STRIP_W`], at
/// least the chevron.
pub fn strip_limit(work_width: f32) -> f32 {
    MAX_STRIP_W.min(work_width * 0.25).max(CHEVRON_W)
}

/// The limit that caps nothing: every icon of the strip stands in it (the "Show all tray icons" switch, `TrayState::all_icons`). The
/// strip then grows to the left as far as its icons need and the island's width follows. The chevron goes with it when nothing waits in
/// the overflow panel (see `layout`).
pub const UNCAPPED: f32 = f32::INFINITY;

/// How many cells fit a block at most `limit` logical px wide (the chevron takes its cell first). An [`UNCAPPED`] limit holds every
/// cell there is.
pub fn capacity(limit: f32) -> usize {
    if limit.is_infinite() {
        return usize::MAX;
    }
    ((limit - CHEVRON_W) / cell_w()).floor().max(0.0) as usize * rows()
}

/// What the strip shows: which icons are in the strip, which are in the overflow panel, whether there is a chevron.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    /// Present icons shown as cells, left to right.
    pub visible: Vec<usize>,
    /// Present icons in the overflow panel: the ones the user hid and the ones that did not fit, in the user's order.
    pub overflow: Vec<usize>,
    /// There is a chevron while the overflow panel holds something: an icon that did not fit the strip's room, or one the user hid. With
    /// every icon on the strip there is no chevron: nothing waits behind it. (An icon on the strip is hidden by dropping
    /// it on the chevron, so the panel always has a place to open when it holds anything.)
    pub chevron: bool,
}

impl Layout {
    /// The strip block's width, logical px: the cells and the chevron.
    pub fn block_width(&self) -> f32 {
        cols_for(self.visible.len(), rows()) as f32 * cell_w() + if self.chevron { CHEVRON_W } else { 0.0 }
    }

    /// What the strip adds to the right island's width: the block and the separator after it. Nothing without a strip (no icons and no
    /// chevron).
    pub fn extra_width(&self) -> f32 {
        if self.chevron || !self.visible.is_empty() { self.block_width() + 2.0 * SEP_GAP + SEP_W } else { 0.0 }
    }
}

/// The strip for the present icons `all` (indexes, in the user's order), of which `hidden[i]` were hidden by the user, in a block at most
/// `limit` logical px wide. The icons that do not fit are the LAST of the strip. The chevron stands when the overflow panel holds
/// something: an icon that did not fit, or one the user hid. An [`UNCAPPED`] limit is the all icons switch: every present icon stands
/// in the strip even one that was never placed there and nothing waits in the panel so there is no chevron.
pub fn layout(all: &[usize], hidden: &[bool], limit: f32) -> Layout {
    if all.is_empty() {
        return Layout::default();
    }
    let is_hidden = |i: usize| hidden.get(i).copied().unwrap_or(false);
    let cap = capacity(limit);
    let show_all = limit.is_infinite();
    let visible: Vec<usize> = all.iter().copied().filter(|&i| show_all || !is_hidden(i)).take(cap).collect();
    let overflow: Vec<usize> = if show_all {
        Vec::new()
    } else {
        all.iter().copied().filter(|&i| is_hidden(i) || !visible.contains(&i)).collect()
    };
    let chevron = !overflow.is_empty();
    Layout { visible, overflow, chevron }
}

// ---------------------------------------------------------------- where things are on the screen

/// Cell `j` of the strip, device px, screen coordinates, in an island whose visible glass is `glass`: centred in the glass's height.
pub fn cell_rect_for(glass: Rect, scale: f32, j: usize, chevron: bool, left: bool) -> Rect {
    // (each cell rounded on its own and added up, as the strip always was)
    let r = rows();
    let (w, h) = (px(cell_w(), scale), px(cell_height_for(r), scale));
    let block_top = glass.top + (glass.height() - r as i32 * h) / 2;
    let lead = if chevron && left { px(CHEVRON_W, scale) } else { 0 };
    Rect::from_xywh(glass.left + px(SIDE_PAD, scale) + lead + (j / r) as i32 * w, block_top + (j % r) as i32 * h, w, h)
}

/// Cell `j` of the strip, device px, screen coordinates (assuming chevron on the right).
pub fn cell_rect(glass: Rect, scale: f32, j: usize) -> Rect {
    cell_rect_for(glass, scale, j, false, false)
}

/// Cell `j`'s click target in device pixels.
pub fn hit_cell_rect_for(glass: Rect, scale: f32, j: usize, chevron: bool, left: bool) -> Rect {
    let [mut x, y, w, h] = hit_cell_box(j);
    x += cells_x_for(chevron, left);
    let top = glass.top + (glass.height() - px(super::layout::SIDE_HEIGHT, scale)) / 2;
    Rect::from_xywh(glass.left + px(SIDE_PAD, scale) + px(x, scale), top + px(y, scale), px(x + w, scale) - px(x, scale), px(y + h, scale) - px(y, scale))
}

/// Cell `j`'s click target in device pixels (assuming chevron on the right).
pub fn hit_cell_rect(glass: Rect, scale: f32, j: usize) -> Rect {
    hit_cell_rect_for(glass, scale, j, false, false)
}

/// The chevron's cell for `visible` cells and `left` position: one ordinary cell high, centred in the island.
pub fn chevron_rect_for(glass: Rect, scale: f32, visible: usize, left: bool) -> Rect {
    let h = px(CELL, scale);
    let offset = if left { 0 } else { cols_for(visible, rows()) as i32 * px(cell_w(), scale) };
    let x = glass.left + px(SIDE_PAD, scale) + offset;
    Rect::from_xywh(x, glass.top + (glass.height() - h) / 2, px(CHEVRON_W, scale), h)
}

/// The chevron's cell when `visible` cells stand before it: one ordinary cell high, centred in the island.
pub fn chevron_rect(glass: Rect, scale: f32, visible: usize) -> Rect {
    chevron_rect_for(glass, scale, visible, chevron_left())
}

/// The chevron's click target in device pixels.
pub fn hit_chevron_rect_for(glass: Rect, scale: f32, visible: usize, left: bool) -> Rect {
    let [x, y, w, h] = [chevron_x_for(visible, left), 0.0, CHEVRON_W, super::layout::SIDE_HEIGHT];
    let top = glass.top + (glass.height() - px(super::layout::SIDE_HEIGHT, scale)) / 2;
    Rect::from_xywh(glass.left + px(SIDE_PAD, scale) + px(x, scale), top + px(y, scale), px(x + w, scale) - px(x, scale), px(y + h, scale) - px(y, scale))
}

/// The chevron's click target in device pixels.
pub fn hit_chevron_rect(glass: Rect, scale: f32, visible: usize) -> Rect {
    hit_chevron_rect_for(glass, scale, visible, chevron_left())
}

/// Where a dragged icon would land.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropTarget {
    /// In the strip, before cell `n` (`n` equal to the number of cells: at the end).
    Strip(usize),
    /// On the chevron: into the overflow.
    Chevron,
    /// Elsewhere on the right island's glass (the separator, the status symbols, the clock). Windows 11 takes an icon from its overflow
    /// anywhere on the tray area, and the strip is often only a cell or two wide: an icon from the panel let go here goes to the strip's
    /// end. An icon of the strip let go here stays where it was.
    Island,
    /// On the open overflow panel: into the overflow.
    Overflow,
    /// In the open overflow panel, before cell `n` (`n` equal to the shown count: at the end, issue 2483).
    OverflowAt(usize),
    /// Nowhere: the icon stays where it was.
    Nowhere,
}

/// What the drop test needs to know about the screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    /// The right island's visible glass, device px.
    pub glass: Rect,
    pub scale: f32,
    /// How many cells the strip shows.
    pub visible: usize,
    pub chevron: bool,
    /// The open overflow panel's rectangle, device px.
    pub overflow: Option<Rect>,
}

/// The target under `cursor` (device px, screen coordinates). In the strip the nearer gap between two cells decides.
pub fn drop_target(g: &Geometry, cursor: (i32, i32)) -> DropTarget {
    let (x, y) = cursor;
    if g.overflow.is_some_and(|r| r.contains(x, y)) {
        return DropTarget::Overflow;
    }
    if y < g.glass.top || y >= g.glass.bottom {
        return DropTarget::Nowhere;
    }
    let cell = px(cell_w(), g.scale).max(1);
    let chev_w = px(CHEVRON_W, g.scale);
    let pad = g.glass.left + px(SIDE_PAD, g.scale);
    let left = g.chevron && chevron_left();
    if left && x >= pad && x < pad + chev_w {
        return DropTarget::Chevron;
    }
    let origin = if left { pad + chev_w } else { pad };
    let rows = rows();
    let end = origin + cols_for(g.visible, rows) as i32 * cell;
    let strip_start = if left { origin } else { g.glass.left };
    if x >= strip_start && x < end {
        let raw = if rows == 1 {
            ((x - origin) as f32 / cell as f32 + 0.5).floor().max(0.0) as usize
        } else {
            // two rows: the cell under the pointer (its column, and the upper or lower half of the block), before it or after it by
            // the nearer side
            let block_top = g.glass.top + (g.glass.height() - px(strip_h(), g.scale)) / 2;
            let col = ((x - origin).max(0) / cell) as usize;
            let row = usize::from(y >= block_top + px(CELL_H2, g.scale));
            let after = (x - origin).max(0) % cell > cell / 2;
            col * rows + row + usize::from(after)
        };
        return DropTarget::Strip(raw.min(g.visible));
    }
    if g.chevron && !left && x >= end && x < end + chev_w {
        return DropTarget::Chevron;
    }
    if x >= g.glass.left && x < g.glass.right {
        return DropTarget::Island;
    }
    DropTarget::Nowhere
}

/// The place in the strip's list a dragged icon is inserted at, from the gap the pointer is at (`raw`, counted in the cells as they are
/// now) and the icon's own cell (`src`, `None` for an icon that comes from the overflow): the icon is taken out first, so the gaps after
/// it are one less.
pub fn reorder_index(src: Option<usize>, raw: usize) -> usize {
    match src {
        Some(s) if s < raw => raw - 1,
        _ => raw,
    }
}

/// What dropping present icon `icon` on `target` asks of the order: where to move it (the list and the place in it), or `None` for a drop
/// that moves nothing. `visible` are the strip's present icons, left to right, as they are on the screen now; `in_overflow` says the icon
/// is one of the overflow panel's (a drag that began there and ends over the panel again is a click that wandered, not a move). `cap` is
/// how many cells the strip has room for ([`capacity`]).
///
/// The order's strip list also holds the icons that did not fit (they follow the shown ones), so a place at or past `cap` is a place in the
/// overflow panel. An icon let go on the end gap of a FULL strip is meant to be the strip's last cell: it takes the place of the last
/// shown one, which is pushed out.
pub fn drop_move(visible: &[usize], icon: usize, in_overflow: bool, target: DropTarget, cap: usize) -> Option<(Dest, usize)> {
    match target {
        DropTarget::Strip(raw) => {
            let src = visible.iter().position(|&v| v == icon);
            let at = reorder_index(src, raw);
            let at = if src.is_none() && cap > 0 { at.min(cap - 1) } else { at };
            Some((Dest::Strip, at))
        }
        DropTarget::Overflow if in_overflow => None,
        // An icon dragged OUT of the panel and let go on the chevron is meant for the strip: it becomes the strip's last cell. Since
        // new icons start in the panel the strip is often empty, and an empty strip is only its padding wide: without this there was
        // no place to drop the first icon (icons could not be brought from the panel to the bar).
        // (the rest of the island likewise: see `DropTarget::Island`)
        DropTarget::Chevron | DropTarget::Island if in_overflow => {
            let at = visible.len();
            Some((Dest::Strip, if cap > 0 { at.min(cap - 1) } else { at }))
        }
        DropTarget::Chevron | DropTarget::Overflow => Some((Dest::Hidden, usize::MAX)),
        DropTarget::OverflowAt(_) | DropTarget::Island | DropTarget::Nowhere => None,
    }
}

/// Like [`drop_move`], but also knows the icons currently in the overflow panel so [`DropTarget::OverflowAt`] can reorder icons inside
/// the panel or insert an icon from the strip at the chosen slot (issue 2483).
pub fn drop_move_in(visible: &[usize], overflow: &[usize], icon: usize, target: DropTarget, cap: usize) -> Option<(Dest, usize)> {
    if let DropTarget::OverflowAt(raw) = target {
        return match overflow.iter().position(|&o| o == icon) {
            Some(src) => {
                let at = reorder_index(Some(src), raw);
                (at != src).then_some((Dest::Hidden, at))
            }
            None => Some((Dest::Hidden, raw)),
        };
    }
    drop_move(visible, icon, overflow.contains(&icon), target, cap)
}

// ---------------------------------------------------------------- the overflow panel

/// A cell of the panel and the picture in it, logical px. (The cell was 40: 20 px of nothing between two pictures. Too much room
/// between the icons. At 32 the gap is 12.)
pub const OVF_CELL: f32 = 32.0;
pub const OVF_ICON: f32 = 20.0;
/// Space between the panel's edge and its cells.
pub const OVF_PAD: f32 = 8.0;
/// Most cells in a row.
pub const OVF_COLS: usize = 6;
/// The panel's width when nothing is in it (the text inside is wrapped to fit, see [`ovf_empty`]).
pub const OVF_EMPTY_W: f32 = 232.0;
/// The height of the empty panel for the old one-line text; the real height now comes from [`ovf_empty`].
pub const OVF_EMPTY_H: f32 = 48.0;

/// The size a program's tray picture is drawn at, logical px: its own pixels when they are close to the size wanted, else the size
/// wanted. Programs give 16 px pictures (at 100 %), and the dock's size makes the place 12 to 24 px: scaled to 13.6 px such a
/// picture is a blur, drawn at its own 16 px it is as sharp
/// as the program made it. A picture far from the size wanted (a 32 px one in a 14 px place) is still scaled.
/// Only a picture of the usual size ([`ICON`]) may be clearly larger than its place; another may by a tenth (32 px in the 30 px
/// place of a 150 % screen). A larger one is scaled down to the place, like the 32 px ones: a program that gave a 24 px picture stood
/// at 24 px in the hidden-icons panel, where every other icon has 16 to 20 px, and it jumped to that size while running when the
/// program changed its picture for a larger one.
pub fn picture_size(wanted: f32, own_px: u32, scale: f32) -> f32 {
    let own = own_px as f32 / if scale > 0.0 { scale } else { 1.0 };
    if own_px > 0 && own >= wanted * 0.8 && own <= (wanted * 1.25).min(ICON.max(wanted * 1.1)) { own } else { wanted }
}

#[cfg(test)]
mod picture_size_tests {
    use super::{ClickKind, PointerButton, asks_for_menu, keeps_panel_open, picture_size, pointer_click};

    /// The compact tray: 18 px a cell instead of 24, the picture (16) still inside it. (The switch itself is one value for the whole
    /// process and is not flipped here: other tests of this file lay strips out at the same time.)
    #[test]
    fn a_compact_cell_is_narrower_and_still_holds_the_picture() {
        assert_eq!((super::cell_width_for(false), super::cell_width_for(true)), (super::CELL, super::CELL_COMPACT));
        assert!(super::CELL_COMPACT >= super::ICON + 2.0 && super::CELL_COMPACT < super::CELL);
        // (what the same room holds: a third more icons)
        let room = 240.0 - super::CHEVRON_W;
        assert_eq!(((room / super::CELL) as usize, (room / super::CELL_COMPACT) as usize), (9, 12));
        assert_eq!(super::cell_width_for_spacing(false, false), super::CELL);
        assert_eq!(super::cell_width_for_spacing(false, true), super::CELL_WIDE);
        assert_eq!(super::cell_width_for_spacing(true, true), super::CELL_COMPACT);
        assert!(super::CELL_WIDE > super::CELL);
    }

    #[test]
    fn only_the_right_button_asks_for_the_programs_menu() {
        assert!(asks_for_menu(ClickKind::Right));
        for kind in [ClickKind::Left, ClickKind::LeftDouble, ClickKind::Middle, ClickKind::KeySelect, ClickKind::KeyContext] {
            assert!(!asks_for_menu(kind), "{kind:?} puts the panel away");
        }
        assert!(asks_for_menu(pointer_click(PointerButton::Right, 1)) && asks_for_menu(pointer_click(PointerButton::Right, 2)));
    }

    /// Issue 1964: a single left click leaves the panel up for the second half of a double click; the double click and every other
    /// choice put it away.
    #[test]
    fn only_a_single_left_click_keeps_the_panel_up() {
        assert!(keeps_panel_open(pointer_click(PointerButton::Left, 1)));
        assert!(!keeps_panel_open(pointer_click(PointerButton::Left, 2)), "the double click is the choice");
        for kind in [ClickKind::LeftDouble, ClickKind::Middle, ClickKind::KeySelect, ClickKind::KeyContext, ClickKind::Right] {
            assert!(!keeps_panel_open(kind), "{kind:?}");
        }
    }

    #[test]
    fn a_picture_close_to_its_place_is_drawn_at_its_own_pixels() {
        // the dock at 85 %: a 16 px picture in a 13.6 px place stays 16 px
        assert_eq!(picture_size(13.6, 16, 1.0), 16.0);
        // at the default size nothing changes
        assert_eq!(picture_size(16.0, 16, 1.0), 16.0);
        // 150 % scale: a 24 px picture is 16 logical px
        assert_eq!(picture_size(16.0, 24, 1.5), 16.0);
        // far from the place: scaled as before (a 32 px picture, a large dock, an unknown size)
        assert_eq!(picture_size(13.6, 32, 1.0), 13.6);
        assert_eq!(picture_size(24.0, 16, 1.0), 24.0);
        assert_eq!(picture_size(16.0, 0, 1.0), 16.0);
        assert_eq!(picture_size(16.0, 16, 0.0), 16.0);
    }

    /// Whatever size a program hands over, its picture stays in the place every icon has.
    #[test]
    fn no_picture_is_drawn_clearly_larger_than_its_place() {
        use super::{ICON, OVF_ICON};
        // the 24 px picture in the panel of hidden icons, and one in the strip
        assert_eq!(picture_size(OVF_ICON, 24, 1.0), OVF_ICON);
        assert_eq!(picture_size(ICON, 20, 1.0), ICON);
        // the usual one keeps its own pixels there
        assert_eq!(picture_size(OVF_ICON, 16, 1.0), 16.0);
        // and so does a 32 px one on a 150 % screen, where the place has 30 px
        assert_eq!((picture_size(OVF_ICON, 32, 1.5) * 1.5).round(), 32.0);
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 3.0] {
            for wanted in [12.0, 13.6, ICON, OVF_ICON, 24.0] {
                for own in 1..=256 {
                    let side = picture_size(wanted, own, scale);
                    assert!(side <= f32::max(wanted * 1.1, ICON) && side >= wanted * 0.8, "{own} px at {scale} in {wanted}: {side}");
                }
            }
        }
    }
}

/// The most room the panel may take on a screen, logical px (the panel's own scale: the monitor's, not the dock's size). It grows
/// upwards from above the island, so what it may take of the height is limited by the island under it and a margin above.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OvfLimits {
    pub max_w: f32,
    pub max_h: f32,
    /// The panel is at least this wide (0: as wide as its cells). It grows out of the right island's glass, which is as wide as
    /// the island: a panel narrower than that left the grown glass empty at one side (a user's picture: two rows of four icons at
    /// the right, nothing at the left). With this the panel has as many columns as that width holds, whatever the number of icons:
    /// the cells keep their size and their places, and more icons make the panel HIGHER (the icons' size is fixed,
    /// the height grows with their number).
    pub min_w: f32,
}

impl OvfLimits {
    /// No limit: the panel is as large as its icons want (what the plain functions below use).
    pub const UNBOUNDED: OvfLimits = OvfLimits { max_w: f32::MAX, max_h: f32::MAX, min_w: 0.0 };

    /// The same limits for a panel that is at least `w` wide (never more than the most it may be).
    pub fn at_least(self, w: f32) -> OvfLimits {
        OvfLimits { min_w: if w.is_finite() { w.clamp(0.0, self.max_w) } else { 0.0 }, ..self }
    }

    /// The width of one column: a cell, or more when the panel's least width leaves room (the cell stands in its middle).
    fn slot(self, cols: usize) -> f32 {
        OVF_CELL.max((self.min_w - 2.0 * OVF_PAD) / cols.max(1) as f32)
    }

    /// For a monitor whose work area is `work_w` x `work_h` logical px: nine tenths of the width and three quarters of the height, so
    /// that the island, the gap above it and a margin at the top of the screen are never covered.
    pub fn for_work(work_w: f32, work_h: f32) -> OvfLimits {
        OvfLimits { max_w: (work_w * 0.9).max(OVF_CELL + 2.0 * OVF_PAD), max_h: (work_h * 0.75).max(OVF_CELL + 2.0 * OVF_PAD), min_w: 0.0 }
    }

    fn max_cols(self) -> usize {
        (((self.max_w - 2.0 * OVF_PAD) / OVF_CELL).floor().max(1.0)) as usize
    }

    /// The columns a panel of the least width holds (0: no least width, the count decides).
    fn fixed_cols(self) -> usize {
        if self.min_w <= 0.0 { 0 } else { ((((self.min_w - 2.0 * OVF_PAD) / OVF_CELL).floor().max(1.0)) as usize).min(self.max_cols()) }
    }

    fn max_rows(self) -> usize {
        (((self.max_h - 2.0 * OVF_PAD) / OVF_CELL).floor().max(1.0)) as usize
    }
}

/// The grid of the panel: its columns and rows, and how many icons it can show (all of them, unless the screen is so small that even
/// the widest grid the limits allow cannot hold them; for the host's most, 256 icons, that is a screen below about 1100 x 660
/// logical px).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OvfGrid {
    pub cols: usize,
    pub rows: usize,
    pub shown: usize,
}

/// The grid for `count` icons within `limits`: a row of up to [`OVF_COLS`], then more rows, evened out (7 icons are 4 and 3, not 6 and
/// 1); when the rows would not fit the height the grid gets wider instead (as wide as the width allows), so the panel grows
/// sideways rather than off the screen.
pub fn ovf_grid(count: usize, limits: OvfLimits) -> OvfGrid {
    if count == 0 {
        return OvfGrid { cols: 0, rows: 0, shown: 0 };
    }
    let (max_cols, max_rows) = (limits.max_cols(), limits.max_rows());
    // a panel with a least width: its columns are the width's, the rows are the count's (it widens only when the rows do not fit)
    let fixed = limits.fixed_cols();
    let (base_rows, base_cols) = if fixed > 0 {
        (count.div_ceil(fixed), fixed)
    } else {
        let rows = count.div_ceil(OVF_COLS);
        (rows, count.div_ceil(rows))
    };
    if base_rows <= max_rows && base_cols <= max_cols {
        return OvfGrid { cols: base_cols, rows: base_rows, shown: count };
    }
    let mut cols = base_cols.min(max_cols);
    while count.div_ceil(cols) > max_rows && cols < max_cols {
        cols += 1;
    }
    let rows = count.div_ceil(cols).min(max_rows);
    OvfGrid { cols, rows, shown: (cols * rows).min(count) }
}

/// Columns and rows for `count` icons with no limit (see [`ovf_grid`]).
pub fn ovf_dims(count: usize) -> (usize, usize) {
    let g = ovf_grid(count, OvfLimits::UNBOUNDED);
    (g.cols, g.rows)
}

/// The panel's size for icons, logical px. For no icons the size depends on the text, see [`ovf_empty`]; this gives the old default.
pub fn ovf_size(count: usize) -> (f32, f32) {
    ovf_size_in(count, OvfLimits::UNBOUNDED)
}

/// [`ovf_size`] within `limits`.
pub fn ovf_size_in(count: usize, limits: OvfLimits) -> (f32, f32) {
    if count == 0 {
        return (OVF_EMPTY_W.max(limits.min_w), OVF_EMPTY_H + 2.0 * OVF_PAD);
    }
    let g = ovf_grid(count, limits);
    (2.0 * OVF_PAD + g.cols as f32 * limits.slot(g.cols), 2.0 * OVF_PAD + g.rows as f32 * OVF_CELL)
}

/// Cell `i` (x, y, w, h), logical px in the panel.
pub fn ovf_cell(count: usize, i: usize) -> [f32; 4] {
    ovf_cell_in(count, i, OvfLimits::UNBOUNDED)
}

/// [`ovf_cell`] within `limits`.
pub fn ovf_cell_in(count: usize, i: usize, limits: OvfLimits) -> [f32; 4] {
    let cols = ovf_grid(count, limits).cols.max(1);
    // (a cell stays a square; in a panel made wider than its cells each stands in the middle of its column's share)
    let slot = limits.slot(cols);
    [OVF_PAD + (i % cols) as f32 * slot + (slot - OVF_CELL) / 2.0, OVF_PAD + (i / cols) as f32 * OVF_CELL, OVF_CELL, OVF_CELL]
}

/// The gap in the overflow panel's grid under `cursor` (device px, screen coordinates): `0..=shown`, before cell `n` (or after the last
/// cell when equal to `shown`, issue 2483). Uses the same column width (`limits.slot`) and row height (`OVF_CELL`) as [`ovf_cell_in`].
pub fn ovf_drop_slot(rect: Rect, scale: f32, total: usize, limits: OvfLimits, cursor: (i32, i32)) -> usize {
    let g = ovf_grid(total, limits);
    if g.shown == 0 || g.cols == 0 || g.rows == 0 {
        return 0;
    }
    let s = scale.max(0.5);
    let lx = (cursor.0 - rect.left) as f32 / s;
    let ly = (cursor.1 - rect.top) as f32 / s;
    let slot = limits.slot(g.cols).max(1.0);
    let col = ((lx - OVF_PAD) / slot).floor().clamp(0.0, (g.cols - 1) as f32) as usize;
    let row = ((ly - OVF_PAD) / OVF_CELL).floor().clamp(0.0, (g.rows - 1) as f32) as usize;
    let in_col = (lx - OVF_PAD) - col as f32 * slot;
    let after = usize::from(in_col > slot * 0.5);
    (row * g.cols + col + after).min(g.shown)
}

#[cfg(test)]
mod ovf_width_tests {
    use super::*;

    /// A panel that must be as wide as the island it grows out of has the columns that width holds, spread over it, whatever the
    /// number of icons: the cells keep their size and places and more icons make it higher.
    #[test]
    fn a_panel_as_wide_as_its_island_has_fixed_columns_and_grows_in_height() {
        let limits = OvfLimits::for_work(2560.0, 1392.0).at_least(226.0);
        // 226 px less the padding holds six 32 px cells (210 / 32)
        let cols = 6;
        let mut last_h = 0.0;
        for count in [1usize, 2, 3, 5, 6, 8, 11, 30] {
            let (w, h) = ovf_size_in(count, limits);
            let g = ovf_grid(count, limits);
            assert_eq!((g.cols, g.rows, g.shown), (cols, count.div_ceil(cols), count), "{count}");
            assert!((w - 226.0).abs() < 0.01, "{count}: the width is the island's, {w}");
            assert_eq!(h, 2.0 * OVF_PAD + g.rows as f32 * OVF_CELL);
            assert!(h >= last_h, "more icons never make it lower");
            last_h = h;
            for i in 0..count {
                let [x, y, cw, ch] = ovf_cell_in(count, i, limits);
                assert_eq!((cw, ch), (OVF_CELL, OVF_CELL), "a cell keeps its size");
                // a cell's place does not depend on how many icons there are
                assert_eq!([x, y, cw, ch], ovf_cell_in(30, i, limits), "{count}: cell {i}");
                assert!(x >= OVF_PAD - 0.01 && x + cw <= w - OVF_PAD + 0.01 && y >= OVF_PAD && y + ch <= h - OVF_PAD + 0.01, "{count}: cell {i}");
            }
        }
        // the columns are spread evenly: the room left of the first is the room right of the last
        let (first, last) = (ovf_cell_in(8, 0, limits), ovf_cell_in(8, cols - 1, limits));
        assert!((first[0] - (226.0 - (last[0] + last[2]))).abs() < 0.01);
        // without a least width the grid is as it was: evened out by the count
        let free = OvfLimits::for_work(2560.0, 1392.0);
        assert_eq!((ovf_grid(8, free).cols, ovf_grid(8, free).rows), (4, 2));
        assert_eq!(ovf_cell_in(8, 5, free), [OVF_PAD + OVF_CELL, OVF_PAD + OVF_CELL, OVF_CELL, OVF_CELL]);
        // a least width below one cell and its padding is one column; the empty panel is as wide as the island too
        assert_eq!(ovf_grid(3, free.at_least(30.0)).cols, 1);
        assert_eq!(ovf_size_in(0, limits).0, OVF_EMPTY_W.max(226.0));
        assert_eq!(ovf_size_in(0, OvfLimits::UNBOUNDED).0, OVF_EMPTY_W);
        assert_eq!(OvfLimits::for_work(800.0, 600.0).at_least(f32::NAN).min_w, 0.0);
    }
}

/// The cell at (`x`, `y`), logical px in the panel.
pub fn ovf_hit(count: usize, x: f32, y: f32) -> Option<usize> {
    (0..count).find(|&i| {
        let [cx, cy, w, h] = ovf_cell(count, i);
        x >= cx && x < cx + w && y >= cy && y < cy + h
    })
}

// ---------------------------------------------------------------- the empty panel's text

/// The text sizes and line heights of the empty panel, logical px.
pub const OVF_TITLE_PX: f32 = 13.0;
pub const OVF_HINT_PX: f32 = 12.0;
pub const OVF_TITLE_LINE: f32 = 18.0;
pub const OVF_HINT_LINE: f32 = 16.0;
/// Space above the first and below the last line, and between the title and the hint.
pub const OVF_EMPTY_VPAD: f32 = 12.0;
pub const OVF_EMPTY_GAP: f32 = 2.0;

/// How wide `text` is at `px` logical px, ESTIMATED and on purpose a little wide: a line that is wrapped to this estimate is never wider
/// than its room in the real font (a panel with too much room is a smaller fault than text that runs out of it). Classes of letters by
/// their usual share of the em in the system's UI font; Turkish letters count as ordinary letters.
pub fn text_width(text: &str, px: f32) -> f32 {
    text.chars()
        .map(|c| {
            let em = match c {
                ' ' => 0.30,
                'i' | 'ı' | 'l' | 'j' | 'I' | '\'' | '.' | ',' | ';' | ':' | '!' | '|' | '(' | ')' | '[' | ']' | 't' | 'f' | 'r' | '1' => 0.40,
                'm' | 'w' | 'M' | 'W' | '@' | '%' => 0.95,
                '0'..='9' => 0.58,
                c if c.is_uppercase() => 0.70,
                c if (c as u32) >= 0x2E80 => 1.05,
                _ => 0.58,
            };
            em * px
        })
        .sum()
}

/// `text` broken into lines no wider than `max_w` (by [`text_width`]) at `px`, at spaces; a word that is wider than a line by itself is
/// broken between letters. Always at least one line (an empty text is one empty line).
pub fn wrap_text(text: &str, px: f32, max_w: f32) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let candidate = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
        if text_width(&candidate, px) <= max_w {
            line = candidate;
            continue;
        }
        if !line.is_empty() {
            lines.push(std::mem::take(&mut line));
        }
        // the word on a line of its own; broken between letters when it still does not fit
        let mut piece = String::new();
        for ch in word.chars() {
            let mut next = piece.clone();
            next.push(ch);
            if !piece.is_empty() && text_width(&next, px) > max_w {
                lines.push(std::mem::take(&mut piece));
            }
            piece.push(ch);
        }
        line = piece;
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

/// What the empty panel shows: the title and the quieter hint, already broken into lines, and the size the panel needs for them.
#[derive(Clone, Debug, PartialEq)]
pub struct EmptyPanel {
    pub title: Vec<String>,
    pub hint: Vec<String>,
    pub size: (f32, f32),
}

/// The empty panel for a title and a hint (any language): the width is [`OVF_EMPTY_W`] less the padding at both sides, each text is
/// wrapped to it, and the height follows the number of lines.
pub fn ovf_empty(title: &str, hint: &str) -> EmptyPanel {
    let inner = OVF_EMPTY_W - 2.0 * OVF_PAD;
    let title = wrap_text(title, OVF_TITLE_PX, inner);
    let hint = wrap_text(hint, OVF_HINT_PX, inner);
    let h = 2.0 * OVF_EMPTY_VPAD + title.len() as f32 * OVF_TITLE_LINE + OVF_EMPTY_GAP + hint.len() as f32 * OVF_HINT_LINE;
    EmptyPanel { title, hint, size: (OVF_EMPTY_W, h) }
}

// ---------------------------------------------------------------- what a click means

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerButton {
    Left,
    Right,
    Middle,
}

/// What the program is to be told. The tray host's click engine turns it into the program's messages (the layout of those depends on the
/// version the program asked for); a click from the keyboard carries the icon's top left corner as its place, and the host makes
/// `NIN_KEYSELECT` and `WM_CONTEXTMENU` of the two key kinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClickKind {
    Left,
    LeftDouble,
    Right,
    Middle,
    /// Enter or Space on the icon.
    KeySelect,
    /// The context menu key or Shift+F10 on the icon.
    KeyContext,
    /// The pointer entered the icon.
    HoverIn,
    /// The pointer moved inside the icon.
    HoverMove,
    /// The pointer left the icon.
    HoverOut,
}

/// The click a press of `button` is, given the toolkit's `click_count` for it (1 for the first press, 2 for the second of a double click,
/// 3 for the third, which starts a new one). Only the left button has a double click that a program hears about.
pub fn pointer_click(button: PointerButton, click_count: usize) -> ClickKind {
    match button {
        PointerButton::Left if click_count >= 2 && click_count.is_multiple_of(2) => ClickKind::LeftDouble,
        PointerButton::Left => ClickKind::Left,
        PointerButton::Right => ClickKind::Right,
        PointerButton::Middle => ClickKind::Middle,
    }
}

/// Whether a click with the pointer asks the program for its own menu (the right button). The panel of hidden icons stays up for
/// such a click while the menu is up (`dock::panel::menu_hold`); every other click is a choice and puts the panel away.
pub fn asks_for_menu(kind: ClickKind) -> bool {
    kind == ClickKind::Right
}

/// Whether the panel of hidden icons stays up after this click. A single left click does: it may be the first half of a double
/// click, and a panel that put itself away at once took the second press from the icon, so a program that opens its window on a
/// double click (Steam, the user's PC, 2026-12-11; issue 1964) could not be opened from the panel. The panel still goes when the
/// program comes to the front or the user clicks elsewhere, as for any lost foreground.
pub fn keeps_panel_open(kind: ClickKind) -> bool {
    kind == ClickKind::Left
}

/// How far (logical px) the pointer must go with the button held before a press on an icon is a drag and not a click.
pub const DRAG_START: f32 = 4.0;

/// Whether the pointer has gone far enough from where it was pressed.
pub fn moved_enough(from: (i32, i32), to: (i32, i32), scale: f32) -> bool {
    let limit = px(DRAG_START, scale).max(1);
    (to.0 - from.0).abs() >= limit || (to.1 - from.1).abs() >= limit
}

/// A button held on an icon, from the press to the release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Press {
    pub button: PointerButton,
    pub count: usize,
    /// Where it went down, device px, screen coordinates.
    pub at: (i32, i32),
    pub dragging: bool,
}

/// What one look at the held button found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Held, not moved enough yet.
    Idle,
    /// Moved enough: the icon is being dragged from now on.
    DragBegan,
    /// Held and dragging.
    DragMove,
    /// The button is up. `dragged`: it was a drag (a drop), otherwise a click.
    Released { dragged: bool },
}

/// One look at the pointer (`cursor`) and the buttons (`down`: any is held). Only the left button drags.
pub fn step(p: &mut Press, cursor: (i32, i32), down: bool, scale: f32) -> Step {
    if !down {
        return Step::Released { dragged: p.dragging };
    }
    if p.dragging {
        return Step::DragMove;
    }
    if p.button == PointerButton::Left && moved_enough(p.at, cursor, scale) {
        p.dragging = true;
        return Step::DragBegan;
    }
    Step::Idle
}

// ---------------------------------------------------------------- the keyboard

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavKey {
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    Tab,
    ShiftTab,
    /// Enter or Space: a left click.
    Activate,
    /// The context-menu key, or Shift+F10: a right click.
    Menu,
    Escape,
}

/// The key the toolkit names (`"left"`, `"enter"`, `"menu"`, `"f10"` ...) with its modifiers. `None` for anything the strip does not use,
/// and for any key with Control or Alt held (those belong to the program in front or to the system).
pub fn nav_key(key: &str, shift: bool, ctrl: bool, alt: bool) -> Option<NavKey> {
    if ctrl || alt {
        return None;
    }
    Some(match key {
        "left" => NavKey::Left,
        "right" => NavKey::Right,
        "up" => NavKey::Up,
        "down" => NavKey::Down,
        "home" => NavKey::Home,
        "end" => NavKey::End,
        "tab" if shift => NavKey::ShiftTab,
        "tab" => NavKey::Tab,
        "enter" | "space" => NavKey::Activate,
        "menu" => NavKey::Menu,
        "f10" if shift => NavKey::Menu,
        "escape" => NavKey::Escape,
        _ => return None,
    })
}

/// What a key does in the strip. The cursor walks the `visible` cells and then the chevron (if there is one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StripOutcome {
    Stay,
    /// The cursor moved to this stop.
    Moved(usize),
    /// A click on the icon in this cell, from the keyboard.
    Click(ClickKind, usize),
    /// The chevron was activated: the overflow panel opens or closes.
    ToggleOverflow,
    /// The keyboard leaves the strip (Escape, Tab past either end).
    Leave,
}

/// The number of stops: the cells and the chevron.
pub fn stops(visible: usize, chevron: bool) -> usize {
    visible + usize::from(chevron)
}

pub fn strip_nav(key: NavKey, cursor: usize, visible: usize, chevron: bool) -> StripOutcome {
    let n = stops(visible, chevron);
    if n == 0 {
        return if key == NavKey::Escape || key == NavKey::Tab || key == NavKey::ShiftTab { StripOutcome::Leave } else { StripOutcome::Stay };
    }
    let cursor = cursor.min(n - 1);
    let on_icon = cursor < visible;
    match key {
        NavKey::Left if cursor > 0 => StripOutcome::Moved(cursor - 1),
        NavKey::Right if cursor + 1 < n => StripOutcome::Moved(cursor + 1),
        NavKey::Home if cursor > 0 => StripOutcome::Moved(0),
        NavKey::End if cursor + 1 < n => StripOutcome::Moved(n - 1),
        NavKey::Tab if cursor + 1 < n => StripOutcome::Moved(cursor + 1),
        NavKey::ShiftTab if cursor > 0 => StripOutcome::Moved(cursor - 1),
        NavKey::Tab | NavKey::ShiftTab | NavKey::Escape => StripOutcome::Leave,
        NavKey::Activate if on_icon => StripOutcome::Click(ClickKind::KeySelect, cursor),
        NavKey::Menu if on_icon => StripOutcome::Click(ClickKind::KeyContext, cursor),
        NavKey::Activate | NavKey::Menu => StripOutcome::ToggleOverflow,
        _ => StripOutcome::Stay,
    }
}

/// What a key does in the overflow panel (a grid of `count` cells in `cols` columns). The cursor starts on nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridOutcome {
    Stay,
    Moved(usize),
    Click(ClickKind, usize),
    Close,
}

pub fn grid_nav(key: NavKey, cursor: Option<usize>, count: usize, cols: usize) -> GridOutcome {
    if key == NavKey::Escape {
        return GridOutcome::Close;
    }
    if count == 0 {
        return GridOutcome::Stay;
    }
    let cols = cols.max(1);
    let Some(c) = cursor.map(|c| c.min(count - 1)) else {
        // nothing chosen yet: the first key that moves goes to the first cell (the last for End and Shift+Tab)
        return match key {
            NavKey::End | NavKey::ShiftTab => GridOutcome::Moved(count - 1),
            NavKey::Left | NavKey::Right | NavKey::Up | NavKey::Down | NavKey::Home | NavKey::Tab => GridOutcome::Moved(0),
            _ => GridOutcome::Stay,
        };
    };
    match key {
        NavKey::Left if c > 0 => GridOutcome::Moved(c - 1),
        NavKey::Right if c + 1 < count => GridOutcome::Moved(c + 1),
        NavKey::Up if c >= cols => GridOutcome::Moved(c - cols),
        // down into a shorter last row lands on its last cell
        NavKey::Down if c + cols < count => GridOutcome::Moved(c + cols),
        NavKey::Down if c / cols + 1 < count.div_ceil(cols) => GridOutcome::Moved(count - 1),
        NavKey::Home => GridOutcome::Moved(0),
        NavKey::End => GridOutcome::Moved(count - 1),
        NavKey::Tab => GridOutcome::Moved((c + 1) % count),
        NavKey::ShiftTab => GridOutcome::Moved((c + count - 1) % count),
        NavKey::Activate => GridOutcome::Click(ClickKind::KeySelect, c),
        NavKey::Menu => GridOutcome::Click(ClickKind::KeyContext, c),
        _ => GridOutcome::Stay,
    }
}

// ---------------------------------------------------------------- pictures

/// A program's picture as the tray host hands it over (straight alpha, red first) to the order the toolkit's image wants (blue first).
/// A length that is not a whole number of pixels is cut to one.
pub fn rgba_to_bgra(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len() - rgba.len() % 4);
    for p in rgba.as_chunks::<4>().0 {
        out.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
    }
    out
}

// ---------------------------------------------------------------- the one call into Windows

/// Asks for the foreground for the island's window so that it gets the keys (an island is never activated by a click, but Windows
/// allows a program to bring a no-activate window forward when it has just had input). Unlike the panels' `bring_to_front_quietly` it
/// does nothing else if Windows says no: that function's last resort takes the window out of the topmost layer, which an island must
/// never leave. Returns whether the window has the foreground now.
pub fn take_keyboard(hwnd: isize) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SetForegroundWindow};
    if hwnd == 0 {
        return false;
    }
    let h = HWND(hwnd as *mut _);
    unsafe {
        let _ = SetForegroundWindow(h);
        GetForegroundWindow() == h
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn tray_hit_cells_cover_cross_padding_without_overlap() {
        let height = crate::dock::layout::SIDE_HEIGHT;
        assert_eq!(super::hit_cell_box_for(1, 1, 24.0), [24.0, 0.0, 24.0, height]);
        assert_eq!(super::hit_cell_box_for(0, 2, 18.0), [0.0, 0.0, 18.0, height / 2.0]);
        assert_eq!(super::hit_cell_box_for(1, 2, 18.0), [0.0, height / 2.0, 18.0, height / 2.0]);
        assert_eq!(super::hit_cell_box_for(2, 2, 18.0), [18.0, 0.0, 18.0, height / 2.0]);
    }
    #[test]
    fn two_rows_fill_column_by_column_and_take_half_the_width() {
        assert_eq!(super::cols_for(5, 2), 3);
        assert_eq!(super::cols_for(5, 1), 5);
        assert_eq!(super::cell_box_for(0, 2, 24.0), [0.0, 0.0, 24.0, super::CELL_H2]);
        assert_eq!(super::cell_box_for(1, 2, 24.0), [0.0, super::CELL_H2, 24.0, super::CELL_H2], "the second icon under the first");
        assert_eq!(super::cell_box_for(2, 2, 24.0), [24.0, 0.0, 24.0, super::CELL_H2]);
        assert_eq!(super::cell_box_for(3, 1, 18.0), [54.0, 0.0, 18.0, super::CELL]);
        assert!(super::strip_height_for(2) <= crate::dock::layout::SIDE_HEIGHT, "two rows fit the island");
        assert!(super::CELL_H2 >= super::ICON + 2.0);
    }

    use super::*;

    fn ids(n: usize) -> Vec<usize> {
        (0..n).collect()
    }

    // ---- layout

    #[test]
    fn no_icons_no_strip() {
        let l = layout(&[], &[], 240.0);
        assert_eq!(l, Layout::default());
        assert_eq!(l.extra_width(), 0.0);
        assert_eq!(l.block_width(), 0.0);
    }

    #[test]
    fn a_few_icons_all_fit_and_nothing_waits_behind_a_chevron() {
        let l = layout(&ids(3), &[false; 3], 240.0);
        assert_eq!(l.visible, vec![0, 1, 2]);
        assert!(l.overflow.is_empty());
        assert!(!l.chevron, "the panel holds nothing: there is no chevron");
        assert_eq!(l.block_width(), 3.0 * 24.0);
        assert_eq!(l.extra_width(), 72.0 + 8.0 + 1.0 + 8.0);
    }

    #[test]
    fn what_does_not_fit_goes_to_the_overflow_from_the_end() {
        // 240 px: the chevron and nine cells
        let l = layout(&ids(12), &[false; 12], 240.0);
        assert_eq!(l.visible, (0..9).collect::<Vec<_>>());
        assert_eq!(l.overflow, vec![9, 10, 11]);
        assert!(l.block_width() <= 240.0);
        // exactly nine fit; ten is one over
        assert_eq!(layout(&ids(9), &[false; 9], 240.0).overflow, Vec::<usize>::new());
        assert_eq!(layout(&ids(10), &[false; 10], 240.0).overflow, vec![9]);
    }

    #[test]
    fn the_icons_the_user_hid_are_in_the_overflow_in_the_users_order() {
        let mut hidden = vec![false; 5];
        hidden[1] = true;
        hidden[3] = true;
        // the user's order: 4 3 2 1 0
        let all = vec![4, 3, 2, 1, 0];
        let l = layout(&all, &hidden, 240.0);
        assert_eq!(l.visible, vec![4, 2, 0]);
        assert_eq!(l.overflow, vec![3, 1]);
    }

    #[test]
    fn hidden_and_too_many_together() {
        let mut hidden = vec![false; 14];
        hidden[0] = true;
        let l = layout(&ids(14), &hidden, 240.0);
        assert_eq!(l.visible, (1..10).collect::<Vec<_>>());
        assert_eq!(l.overflow, vec![0, 10, 11, 12, 13], "in the user's order, hidden and cut alike");
    }

    #[test]
    fn a_narrow_limit_leaves_the_chevron_alone() {
        let l = layout(&ids(4), &[false; 4], 24.0);
        assert!(l.visible.is_empty());
        assert_eq!(l.overflow, vec![0, 1, 2, 3]);
        assert!(l.chevron);
        assert_eq!(l.block_width(), 24.0);
        // a limit below the chevron is not a negative number of cells
        assert!(layout(&ids(2), &[false; 2], 5.0).visible.is_empty());
    }

    #[test]
    fn the_limit_is_a_quarter_of_the_screen_but_never_more_than_the_cap() {
        assert_eq!(strip_limit(2560.0), MAX_STRIP_W);
        assert_eq!(strip_limit(1280.0), 240.0);
        assert_eq!(strip_limit(800.0), 200.0);
        assert_eq!(strip_limit(40.0), CHEVRON_W, "never below the chevron");
    }

    #[test]
    fn the_uncapped_limit_holds_every_icon_and_nothing_goes_to_the_overflow() {
        // the cap of a 2560 px screen is 240 px: nine cells, and a tenth overflows
        assert_eq!(capacity(MAX_STRIP_W), 9);
        assert_eq!(layout(&ids(12), &[false; 12], MAX_STRIP_W).overflow, vec![9, 10, 11]);
        // uncapped: all twelve stand, and with none hidden there is no chevron: nothing waits behind it
        let l = layout(&ids(12), &[false; 12], UNCAPPED);
        assert_eq!(l.visible, ids(12));
        assert!(l.overflow.is_empty());
        assert!(!l.chevron);
        assert_eq!(l.block_width(), 12.0 * CELL);
        assert_eq!(l.extra_width(), 12.0 * CELL + 2.0 * SEP_GAP + SEP_W);
        // a hidden or never placed icon also stands in the strip while the switch is on
        let mut hidden = vec![false; 12];
        hidden[3] = true;
        let l = layout(&ids(12), &hidden, UNCAPPED);
        assert_eq!(l.visible, ids(12));
        assert!(l.overflow.is_empty());
        assert!(!l.chevron);
        // an empty strip is still nothing
        assert_eq!(layout(&[], &[], UNCAPPED), Layout::default());
    }

    // ---- where things are

    fn glass() -> Rect {
        // a 400 x 48 right island on a 2560 x 1440 screen with the Windows taskbar: (2148, 1334) .. (2548, 1382)
        Rect::new(2148, 1334, 2548, 1382)
    }

    #[test]
    fn cells_stand_after_the_islands_padding_centred_in_its_height() {
        let r = cell_rect(glass(), 1.0, 0);
        assert_eq!(r, Rect::new(2156, 1346, 2180, 1370));
        let hit = hit_cell_rect(glass(), 1.0, 0);
        assert_eq!(hit, Rect::new(2156, 1334, 2180, 1382));
        assert!(hit.contains(2160, 1335));
        assert!(!r.contains(2160, 1335));
        assert_eq!(cell_rect(glass(), 1.0, 3).left, 2156 + 72);
        let c = chevron_rect(glass(), 1.0, 3);
        assert_eq!((c.left, c.width(), c.height()), (2156 + 72, 24, 24));
        let chevron_hit = hit_chevron_rect(glass(), 1.0, 3);
        assert_eq!(chevron_hit, Rect::new(2228, 1334, 2252, 1382));
        assert!(chevron_hit.contains(2230, 1335));
        assert!(chevron_hit.contains(2230, 1380));
        assert!(!c.contains(2230, 1335));
        assert!(!chevron_hit.contains(2227, 1358));
        assert!(!chevron_hit.contains(2252, 1358));
        // 150 %: 36 px cells, 12 px padding
        let g = Rect::new(3000, 2000, 3600, 2072);
        assert_eq!(hit_chevron_rect(g, 1.5, 3), Rect::new(3120, 2000, 3156, 2072));
        let r = cell_rect(g, 1.5, 2);
        assert_eq!((r.left, r.top, r.width()), (3000 + 12 + 72, 2000 + 18, 36));
    }

    fn geometry(visible: usize, overflow: Option<Rect>) -> Geometry {
        Geometry { glass: glass(), scale: 1.0, visible, chevron: true, overflow }
    }

    #[test]
    fn a_drop_in_the_strip_goes_to_the_nearer_gap() {
        let g = geometry(4, None);
        let origin = 2156;
        assert_eq!(drop_target(&g, (origin, 1350)), DropTarget::Strip(0));
        assert_eq!(drop_target(&g, (origin + 11, 1350)), DropTarget::Strip(0), "left half of the first cell");
        assert_eq!(drop_target(&g, (origin + 12, 1350)), DropTarget::Strip(1), "right half of the first cell");
        assert_eq!(drop_target(&g, (origin + 60, 1350)), DropTarget::Strip(3));
        assert_eq!(drop_target(&g, (origin + 95, 1350)), DropTarget::Strip(4), "the right half of the last cell: the end");
        // the island's own padding before the first cell is the first gap
        assert_eq!(drop_target(&g, (2150, 1350)), DropTarget::Strip(0));
    }

    #[test]
    fn the_chevron_and_the_rest_of_the_island_take_a_drop() {
        let g = geometry(4, None);
        let end = 2156 + 96;
        assert_eq!(drop_target(&g, (end, 1350)), DropTarget::Chevron);
        assert_eq!(drop_target(&g, (end + 23, 1350)), DropTarget::Chevron);
        assert_eq!(drop_target(&g, (end + 24, 1350)), DropTarget::Island, "the separator and the symbols");
        assert_eq!(drop_target(&g, (end + 200, 1350)), DropTarget::Island);
        assert_eq!(drop_target(&g, (g.glass.right - 1, 1350)), DropTarget::Island, "the clock");
        assert_eq!(drop_target(&g, (g.glass.right, 1350)), DropTarget::Nowhere, "right of the island");
        // above or below the island
        assert_eq!(drop_target(&g, (2160, 1300)), DropTarget::Nowhere);
        assert_eq!(drop_target(&g, (2160, 1382)), DropTarget::Nowhere);
        // left of the island
        assert_eq!(drop_target(&g, (2100, 1350)), DropTarget::Nowhere);
    }

    #[test]
    fn with_no_chevron_the_place_after_the_strip_is_the_island() {
        let g = Geometry { chevron: false, ..geometry(2, None) };
        assert_eq!(drop_target(&g, (2156 + 48, 1350)), DropTarget::Island);
    }

    #[test]
    fn the_open_overflow_panel_takes_a_drop_into_the_overflow() {
        let panel = Rect::new(2300, 1100, 2548, 1326);
        let g = geometry(3, Some(panel));
        assert_eq!(drop_target(&g, (2400, 1200)), DropTarget::Overflow);
        assert_eq!(drop_target(&g, (2299, 1200)), DropTarget::Nowhere);
        // the strip still works with the panel open
        assert_eq!(drop_target(&g, (2160, 1350)), DropTarget::Strip(0));
    }

    #[test]
    fn dragging_an_icon_to_another_gap_is_a_move_of_the_right_size() {
        // [A B C D]: A dropped before C (gap 2) lands at place 1 of the list without A
        assert_eq!(reorder_index(Some(0), 2), 1);
        // D dropped before B (gap 1): place 1
        assert_eq!(reorder_index(Some(3), 1), 1);
        // dropped at its own gap or the one after it: no move
        assert_eq!(reorder_index(Some(1), 1), 1);
        assert_eq!(reorder_index(Some(1), 2), 1);
        // from the overflow nothing is taken out first
        assert_eq!(reorder_index(None, 2), 2);
        // at the end
        assert_eq!(reorder_index(Some(0), 4), 3);
    }

    #[test]
    fn a_drop_says_where_the_icon_goes() {
        // cells [5 7 9]: icon 5 dropped before the third cell goes to place 1 of the list without it; icon 9 before the first to place 0
        assert_eq!(drop_move(&[5, 7, 9], 5, false, DropTarget::Strip(2), 9), Some((Dest::Strip, 1)));
        assert_eq!(drop_move(&[5, 7, 9], 9, false, DropTarget::Strip(0), 9), Some((Dest::Strip, 0)));
        // an icon from the overflow (not among the cells) is put where the pointer is
        assert_eq!(drop_move(&[5, 7, 9], 2, true, DropTarget::Strip(1), 9), Some((Dest::Strip, 1)));
        // on the chevron or the panel: to the end of the hidden ones
        assert_eq!(drop_move(&[5, 7, 9], 7, false, DropTarget::Chevron, 9), Some((Dest::Hidden, usize::MAX)));
        assert_eq!(drop_move(&[5, 7, 9], 7, false, DropTarget::Overflow, 9), Some((Dest::Hidden, usize::MAX)));
        assert_eq!(drop_move(&[5, 7, 9], 7, false, DropTarget::Nowhere, 9), None);
        // an icon of the panel let go over the panel again: nothing moves (it is a click that wandered); on the chevron it comes to
        // the strip as its last cell (an empty strip has no other place to drop on)
        assert_eq!(drop_move(&[5, 7, 9], 2, true, DropTarget::Overflow, 9), None);
        assert_eq!(drop_move(&[5, 7, 9], 2, true, DropTarget::Chevron, 9), Some((Dest::Strip, 3)));
        assert_eq!(drop_move(&[], 4, true, DropTarget::Chevron, 6), Some((Dest::Strip, 0)));
        assert_eq!(drop_move(&[1, 2, 3], 4, true, DropTarget::Chevron, 3), Some((Dest::Strip, 2)), "a full strip: the last place");
        // the rest of the island: an icon from the panel goes to the strip's end, one of the strip stays
        assert_eq!(drop_move(&[5, 7, 9], 2, true, DropTarget::Island, 9), Some((Dest::Strip, 3)));
        assert_eq!(drop_move(&[], 4, true, DropTarget::Island, 6), Some((Dest::Strip, 0)));
        assert_eq!(drop_move(&[1, 2, 3], 4, true, DropTarget::Island, 3), Some((Dest::Strip, 2)));
        assert_eq!(drop_move(&[5, 7, 9], 7, false, DropTarget::Island, 9), None);
    }

    #[test]
    fn overflow_icons_can_be_reordered_and_strip_icons_insert_at_the_chosen_gap() {
        let vis = [0, 1];
        let ovf = [2, 3, 4, 5];
        // icon 2 (slot 0) dropped before slot 3 -> lands at index 2 without itself
        assert_eq!(drop_move_in(&vis, &ovf, 2, DropTarget::OverflowAt(3), 9), Some((Dest::Hidden, 2)));
        // icon 5 (slot 3) dropped at the front -> lands at index 0
        assert_eq!(drop_move_in(&vis, &ovf, 5, DropTarget::OverflowAt(0), 9), Some((Dest::Hidden, 0)));
        // dropped at its own left or right edge -> no move
        assert_eq!(drop_move_in(&vis, &ovf, 3, DropTarget::OverflowAt(1), 9), None);
        assert_eq!(drop_move_in(&vis, &ovf, 3, DropTarget::OverflowAt(2), 9), None);
        // icon from the strip dropped before slot 1 -> hidden at index 1
        assert_eq!(drop_move_in(&vis, &ovf, 0, DropTarget::OverflowAt(1), 9), Some((Dest::Hidden, 1)));

        // gap hit-testing on a 2x4 grid (8 icons, 4 cols x 2 rows) at 1x scale
        let limits = OvfLimits::UNBOUNDED;
        let (w, h) = ovf_size_in(8, limits);
        let rect = Rect::new(100, 200, 100 + w as i32, 200 + h as i32);
        // left half of cell 0 -> gap 0; right half of cell 0 -> gap 1
        assert_eq!(ovf_drop_slot(rect, 1.0, 8, limits, (100 + 10, 200 + 16)), 0);
        assert_eq!(ovf_drop_slot(rect, 1.0, 8, limits, (100 + 30, 200 + 16)), 1);
        // second row, right half of last cell (cell 7) -> gap 8
        assert_eq!(ovf_drop_slot(rect, 1.0, 8, limits, (100 + w as i32 - 10, 200 + h as i32 - 12)), 8);
        // empty panel -> gap 0
        assert_eq!(ovf_drop_slot(rect, 1.0, 0, limits, (120, 220)), 0);
    }

    #[test]
    fn an_icon_let_go_on_the_end_gap_of_a_full_strip_becomes_its_last_cell() {
        // 9 cells fit (240 px) and 9 are shown: the end gap is gap 9
        let cap = capacity(MAX_STRIP_W);
        assert_eq!(cap, 9);
        let shown: Vec<usize> = (0..9).collect();
        // an icon from the overflow (10) let go there: place 8, the last cell, not place 9, which is past the shown ones
        assert_eq!(drop_move(&shown, 10, true, DropTarget::Strip(9), cap), Some((Dest::Strip, 8)));
        // without the capacity the place is 9, the first place of the overflow panel (what the drop did before)
        assert_eq!(drop_move(&shown, 10, true, DropTarget::Strip(9), usize::MAX), Some((Dest::Strip, 9)));
        // not full: the end gap is the end
        assert_eq!(drop_move(&shown[..4], 10, true, DropTarget::Strip(4), cap), Some((Dest::Strip, 4)));
        // an icon of the strip let go on the end gap of the full strip is already handled by taking it out first
        assert_eq!(drop_move(&shown, 2, false, DropTarget::Strip(9), cap), Some((Dest::Strip, 8)));
        // no room at all: the number is left alone
        assert_eq!(drop_move(&[], 3, true, DropTarget::Strip(0), 0), Some((Dest::Strip, 0)));
    }

    // ---- the overflow panel

    #[test]
    fn the_panel_wraps_into_even_rows() {
        assert_eq!(ovf_dims(0), (0, 0));
        assert_eq!(ovf_dims(1), (1, 1));
        assert_eq!(ovf_dims(6), (6, 1));
        assert_eq!(ovf_dims(7), (4, 2), "4 and 3, not 6 and 1");
        assert_eq!(ovf_dims(12), (6, 2));
        assert_eq!(ovf_dims(13), (5, 3));
        for n in 1..60 {
            let (c, r) = ovf_dims(n);
            assert!(c <= OVF_COLS && c * r >= n && (r - 1) * c < n, "{n}: {c} x {r}");
        }
    }

    #[test]
    fn the_panels_size_follows_its_cells() {
        assert_eq!(ovf_size(1), (2.0 * 8.0 + OVF_CELL, 2.0 * 8.0 + OVF_CELL));
        assert_eq!(ovf_size(7), (16.0 + 4.0 * OVF_CELL, 16.0 + 2.0 * OVF_CELL));
        let (w, h) = ovf_size(0);
        assert!(w > 100.0 && h > 40.0, "room for the one line that explains");
    }

    #[test]
    fn a_cell_of_the_panel_is_found_by_its_place() {
        assert_eq!(ovf_cell(7, 0), [8.0, 8.0, OVF_CELL, OVF_CELL]);
        assert_eq!(ovf_cell(7, 4), [8.0, 8.0 + OVF_CELL, OVF_CELL, OVF_CELL], "the second row starts again at the left");
        assert_eq!(ovf_hit(7, 10.0, 10.0), Some(0));
        assert_eq!(ovf_hit(7, 8.0 + 3.0 * OVF_CELL + 5.0, 10.0), Some(3));
        assert_eq!(ovf_hit(7, 10.0, 8.0 + OVF_CELL + 7.0), Some(4));
        assert_eq!(ovf_hit(7, 8.0 + 3.0 * OVF_CELL + 5.0, 8.0 + OVF_CELL + 7.0), None, "the last row has three cells; this is past the 7th");
        assert_eq!(ovf_hit(7, 2.0, 2.0), None, "the panel's padding");
        assert_eq!(ovf_hit(0, 10.0, 10.0), None);
    }

    #[test]
    fn one_nine_and_thirty_icons_in_the_panel() {
        // a 2560 x 1440 screen at 100 % (work area about 2560 x 1392): plenty of room, rows of up to six as before
        let big = OvfLimits::for_work(2560.0, 1392.0);
        let g1 = ovf_grid(1, big);
        assert_eq!((g1.cols, g1.rows, g1.shown), (1, 1, 1));
        assert_eq!(ovf_size_in(1, big), (16.0 + OVF_CELL, 16.0 + OVF_CELL));
        let g9 = ovf_grid(9, big);
        assert_eq!((g9.cols, g9.rows, g9.shown), (5, 2, 9), "5 and 4, not 6 and 3");
        assert_eq!(ovf_size_in(9, big), (16.0 + 5.0 * OVF_CELL, 16.0 + 2.0 * OVF_CELL));
        let g30 = ovf_grid(30, big);
        assert_eq!((g30.cols, g30.rows, g30.shown), (6, 5, 30));
        assert_eq!(ovf_size_in(30, big), (16.0 + 6.0 * OVF_CELL, 16.0 + 5.0 * OVF_CELL));
        // the cells of 30 icons fill a 6 x 5 grid, none outside the panel
        let (w, h) = ovf_size_in(30, big);
        for i in 0..30 {
            let [x, y, cw, ch] = ovf_cell_in(30, i, big);
            assert!(x >= OVF_PAD && y >= OVF_PAD && x + cw <= w - OVF_PAD && y + ch <= h - OVF_PAD, "cell {i}");
        }
        assert_eq!(ovf_cell_in(30, 29, big), [8.0 + 5.0 * OVF_CELL, 8.0 + 4.0 * OVF_CELL, OVF_CELL, OVF_CELL]);
    }

    #[test]
    fn a_small_screen_gets_a_wider_panel_not_a_taller_one() {
        // a 1366 x 768 laptop at 100 % (work area 1366 x 728): three quarters of the height is 546 px = 16 rows of 32 px
        let lim = OvfLimits::for_work(1366.0, 728.0);
        let g = ovf_grid(30, lim);
        assert_eq!((g.cols, g.rows, g.shown), (6, 5, 30), "30 still fit in five rows");
        // 125 % on a 1920 x 1080 screen: work area 1536 x 854 logical, 640 px high: 19 rows
        let lim125 = OvfLimits::for_work(1536.0, 854.0);
        assert_eq!(lim125.max_rows(), 19);
        // far more icons than rows: wider, never past the rows the height allows
        let tall = OvfLimits::for_work(1000.0, 400.0); // 300 px: 8 rows
        let g = ovf_grid(40, tall);
        assert_eq!(g.rows, 7);
        assert_eq!(g.cols, 6, "6 columns x 7 rows hold 40");
        assert_eq!(g.shown, 40);
        let g = ovf_grid(100, tall);
        assert_eq!((g.rows, g.cols, g.shown), (8, 13, 100));
    }

    #[test]
    fn the_panel_never_leaves_the_screen_for_any_number_of_icons() {
        // every screen from a small laptop to a big monitor, every count the host can hold (256), every scale: the panel's size is within the
        // limits, every cell inside the panel, and every icon has a cell on screens of at least 1100 x 660 logical px
        for (w, h) in [(1100.0, 660.0), (1280.0, 720.0), (1366.0, 728.0), (1536.0, 854.0), (1920.0, 1032.0), (2560.0, 1392.0), (3840.0, 2072.0)] {
            let lim = OvfLimits::for_work(w, h);
            for count in 1..=256usize {
                let g = ovf_grid(count, lim);
                let (pw, ph) = ovf_size_in(count, lim);
                assert!(pw <= lim.max_w + 0.01 && ph <= lim.max_h + 0.01, "{w}x{h}, {count}: {pw} x {ph}");
                assert!(g.cols * g.rows >= g.shown && g.shown <= count && g.shown >= 1, "{w}x{h}, {count}");
                assert_eq!(g.shown, count, "{w}x{h}: all {count} icons have a cell");
                let [x, y, cw, ch] = ovf_cell_in(count, count - 1, lim);
                assert!(x + cw <= pw && y + ch <= ph, "{w}x{h}, {count}: the last cell is inside");
            }
        }
        // a screen too small for 256 icons shows what fits and says so by `shown`
        let tiny = OvfLimits::for_work(400.0, 300.0);
        let g = ovf_grid(256, tiny);
        assert!(g.shown < 256 && g.shown == g.cols * g.rows);
        let (pw, ph) = ovf_size_in(256, tiny);
        assert!(pw <= tiny.max_w && ph <= tiny.max_h);
    }

    #[test]
    fn the_unbounded_plain_functions_are_the_old_ones() {
        for n in 0..80 {
            assert_eq!(ovf_grid(n, OvfLimits::UNBOUNDED).shown, n);
            assert_eq!(ovf_size(n), ovf_size_in(n, OvfLimits::UNBOUNDED));
        }
        assert_eq!(ovf_dims(30), (6, 5));
    }

    // ---- the empty panel's text

    #[test]
    fn the_empty_panel_says_two_lines_and_fits_them() {
        let p = ovf_empty("Gizli simge yok", "Gizlemek için simgeleri buraya sürükleyin");
        assert_eq!(p.title, vec!["Gizli simge yok".to_string()]);
        assert!(p.hint.len() >= 2, "the hint is longer than one line of the panel: {:?}", p.hint);
        // every line is within the panel's inner width, by the same estimate that broke it
        let inner = OVF_EMPTY_W - 2.0 * OVF_PAD;
        for l in &p.title {
            assert!(text_width(l, OVF_TITLE_PX) <= inner, "{l}");
        }
        for l in &p.hint {
            assert!(text_width(l, OVF_HINT_PX) <= inner, "{l}");
        }
        // the lines joined are the text (nothing lost, no word split)
        assert_eq!(p.hint.join(" "), "Gizlemek için simgeleri buraya sürükleyin");
        // the height holds exactly its lines
        let want = 2.0 * OVF_EMPTY_VPAD + p.title.len() as f32 * OVF_TITLE_LINE + OVF_EMPTY_GAP + p.hint.len() as f32 * OVF_HINT_LINE;
        assert_eq!(p.size, (OVF_EMPTY_W, want));
    }

    #[test]
    fn the_english_pair_fits_too() {
        let p = ovf_empty("No hidden icons", "Drag icons here to hide them");
        assert_eq!(p.title.len(), 1);
        assert!(!p.hint.is_empty() && p.hint.len() <= 2);
        assert_eq!(p.hint.join(" "), "Drag icons here to hide them");
        assert!(p.size.1 >= 2.0 * OVF_EMPTY_VPAD + OVF_TITLE_LINE + OVF_EMPTY_GAP + OVF_HINT_LINE);
    }

    #[test]
    fn wrapping_is_by_words_then_by_letters_and_never_loses_text() {
        assert_eq!(wrap_text("", 12.0, 100.0), vec![String::new()]);
        assert_eq!(wrap_text("abc", 12.0, 100.0), vec!["abc".to_string()]);
        // a narrow room: one word per line
        let lines = wrap_text("alpha beta gamma", 12.0, 50.0);
        assert!(lines.len() >= 3, "{lines:?}");
        assert_eq!(lines.join(" "), "alpha beta gamma");
        // a word wider than the line is broken between letters, every letter kept
        let long = "Windows-Hakkındaki-Cok-Uzun-Bir-Kelime-Ki-Satira-Sigmaz";
        let lines = wrap_text(long, 12.0, 100.0);
        assert!(lines.len() > 1);
        assert_eq!(lines.concat(), long);
        for l in &lines {
            assert!(text_width(l, 12.0) <= 100.0 + 12.0 * 1.05, "{l}: at most one letter over");
        }
        // a room narrower than one letter: still terminates, one letter per line
        let lines = wrap_text("abc", 12.0, 1.0);
        assert_eq!(lines, vec!["a".to_string(), "b".to_string(), "c".to_string()]);
    }

    #[test]
    fn at_any_width_the_text_fits_the_height_it_asks_for() {
        // (the panel does not scale with the dock's size: it is drawn at the monitor's scale; these are the inner widths it could have at
        // the smallest and the largest sensible widths, for both languages)
        for (title, hint) in [("Gizli simge yok", "Gizlemek için simgeleri buraya sürükleyin"), ("No hidden icons", "Drag icons here to hide them")] {
            for inner in (60..=400).step_by(10) {
                let inner = inner as f32;
                let (t, h) = (wrap_text(title, OVF_TITLE_PX, inner), wrap_text(hint, OVF_HINT_PX, inner));
                assert!(t.iter().all(|l| text_width(l, OVF_TITLE_PX) <= inner + OVF_TITLE_PX * 1.05), "{inner}: {t:?}");
                assert!(h.iter().all(|l| text_width(l, OVF_HINT_PX) <= inner + OVF_HINT_PX * 1.05), "{inner}: {h:?}");
                assert_eq!(h.concat().replace(' ', ""), hint.replace(' ', ""), "{inner}: no letter lost");
            }
        }
    }

    // ---- clicks

    #[test]
    fn the_pointers_buttons_are_the_programs_clicks() {
        assert_eq!(pointer_click(PointerButton::Left, 1), ClickKind::Left);
        assert_eq!(pointer_click(PointerButton::Left, 2), ClickKind::LeftDouble);
        assert_eq!(pointer_click(PointerButton::Left, 3), ClickKind::Left, "the third press starts a new click");
        assert_eq!(pointer_click(PointerButton::Left, 4), ClickKind::LeftDouble);
        assert_eq!(pointer_click(PointerButton::Left, 0), ClickKind::Left);
        assert_eq!(pointer_click(PointerButton::Right, 1), ClickKind::Right);
        assert_eq!(pointer_click(PointerButton::Right, 2), ClickKind::Right, "no double click for the other buttons");
        assert_eq!(pointer_click(PointerButton::Middle, 1), ClickKind::Middle);
    }

    #[test]
    fn a_press_becomes_a_drag_only_when_the_pointer_moves_far_enough_with_the_left_button() {
        let mut p = Press { button: PointerButton::Left, count: 1, at: (100, 100), dragging: false };
        assert_eq!(step(&mut p, (102, 101), true, 1.0), Step::Idle);
        assert_eq!(step(&mut p, (103, 100), true, 1.0), Step::Idle);
        assert_eq!(step(&mut p, (104, 100), true, 1.0), Step::DragBegan);
        assert!(p.dragging);
        // once dragging, it stays one, even back at the start
        assert_eq!(step(&mut p, (100, 100), true, 1.0), Step::DragMove);
        assert_eq!(step(&mut p, (300, 90), false, 1.0), Step::Released { dragged: true });
        // a click: down and up without moving
        let mut q = Press { button: PointerButton::Left, count: 1, at: (100, 100), dragging: false };
        assert_eq!(step(&mut q, (100, 100), true, 1.0), Step::Idle);
        assert_eq!(step(&mut q, (101, 100), false, 1.0), Step::Released { dragged: false });
        // the other buttons never drag
        let mut r = Press { button: PointerButton::Right, count: 1, at: (100, 100), dragging: false };
        assert_eq!(step(&mut r, (200, 200), true, 1.0), Step::Idle);
        assert_eq!(step(&mut r, (200, 200), false, 1.0), Step::Released { dragged: false });
        // at 200 % the distance is eight device px
        let mut s = Press { button: PointerButton::Left, count: 1, at: (0, 0), dragging: false };
        assert_eq!(step(&mut s, (7, 0), true, 2.0), Step::Idle);
        assert_eq!(step(&mut s, (8, 0), true, 2.0), Step::DragBegan);
    }

    // ---- keys

    #[test]
    fn the_keys_the_strip_uses() {
        let k = |key, shift| nav_key(key, shift, false, false);
        assert_eq!(k("left", false), Some(NavKey::Left));
        assert_eq!(k("tab", false), Some(NavKey::Tab));
        assert_eq!(k("tab", true), Some(NavKey::ShiftTab));
        assert_eq!(k("enter", false), Some(NavKey::Activate));
        assert_eq!(k("space", false), Some(NavKey::Activate));
        assert_eq!(k("menu", false), Some(NavKey::Menu));
        assert_eq!(k("f10", true), Some(NavKey::Menu), "Shift+F10");
        assert_eq!(k("f10", false), None, "F10 alone is not the menu key");
        assert_eq!(k("escape", false), Some(NavKey::Escape));
        assert_eq!(k("a", false), None);
        // Control and Alt are not ours
        assert_eq!(nav_key("left", false, true, false), None);
        assert_eq!(nav_key("enter", false, false, true), None);
    }

    #[test]
    fn the_cursor_walks_the_cells_and_the_chevron() {
        // 3 cells and a chevron: stops 0..=3
        assert_eq!(stops(3, true), 4);
        assert_eq!(strip_nav(NavKey::Right, 0, 3, true), StripOutcome::Moved(1));
        assert_eq!(strip_nav(NavKey::Right, 2, 3, true), StripOutcome::Moved(3), "onto the chevron");
        assert_eq!(strip_nav(NavKey::Right, 3, 3, true), StripOutcome::Stay, "no wrap");
        assert_eq!(strip_nav(NavKey::Left, 0, 3, true), StripOutcome::Stay);
        assert_eq!(strip_nav(NavKey::Left, 3, 3, true), StripOutcome::Moved(2));
        assert_eq!(strip_nav(NavKey::Home, 2, 3, true), StripOutcome::Moved(0));
        assert_eq!(strip_nav(NavKey::End, 0, 3, true), StripOutcome::Moved(3));
        assert_eq!(strip_nav(NavKey::Home, 0, 3, true), StripOutcome::Stay);
    }

    #[test]
    fn tab_walks_on_and_leaves_at_either_end() {
        assert_eq!(strip_nav(NavKey::Tab, 0, 3, true), StripOutcome::Moved(1));
        assert_eq!(strip_nav(NavKey::Tab, 3, 3, true), StripOutcome::Leave);
        assert_eq!(strip_nav(NavKey::ShiftTab, 2, 3, true), StripOutcome::Moved(1));
        assert_eq!(strip_nav(NavKey::ShiftTab, 0, 3, true), StripOutcome::Leave);
        assert_eq!(strip_nav(NavKey::Escape, 1, 3, true), StripOutcome::Leave);
    }

    #[test]
    fn enter_is_a_left_click_and_the_menu_key_a_right_click_on_an_icon_and_either_opens_the_panel_on_the_chevron() {
        assert_eq!(strip_nav(NavKey::Activate, 1, 3, true), StripOutcome::Click(ClickKind::KeySelect, 1));
        assert_eq!(strip_nav(NavKey::Menu, 2, 3, true), StripOutcome::Click(ClickKind::KeyContext, 2));
        assert_eq!(strip_nav(NavKey::Activate, 3, 3, true), StripOutcome::ToggleOverflow);
        assert_eq!(strip_nav(NavKey::Menu, 3, 3, true), StripOutcome::ToggleOverflow);
        // a cursor left past the end by a strip that shrank is pulled in
        assert_eq!(strip_nav(NavKey::Activate, 9, 3, true), StripOutcome::ToggleOverflow);
    }

    #[test]
    fn an_empty_strip_has_nothing_to_walk() {
        assert_eq!(strip_nav(NavKey::Right, 0, 0, false), StripOutcome::Stay);
        assert_eq!(strip_nav(NavKey::Activate, 0, 0, false), StripOutcome::Stay);
        assert_eq!(strip_nav(NavKey::Escape, 0, 0, false), StripOutcome::Leave);
        // only the chevron
        assert_eq!(strip_nav(NavKey::Activate, 0, 0, true), StripOutcome::ToggleOverflow);
    }

    #[test]
    fn the_panels_grid_is_walked_by_arrows() {
        // 7 cells in 4 columns: rows of 4 and 3
        let (n, cols) = (7, 4);
        assert_eq!(grid_nav(NavKey::Right, Some(0), n, cols), GridOutcome::Moved(1));
        assert_eq!(grid_nav(NavKey::Right, Some(6), n, cols), GridOutcome::Stay);
        assert_eq!(grid_nav(NavKey::Left, Some(0), n, cols), GridOutcome::Stay);
        assert_eq!(grid_nav(NavKey::Down, Some(1), n, cols), GridOutcome::Moved(5));
        assert_eq!(grid_nav(NavKey::Down, Some(3), n, cols), GridOutcome::Moved(6), "into a shorter row: its last cell");
        assert_eq!(grid_nav(NavKey::Down, Some(5), n, cols), GridOutcome::Stay, "already on the last row");
        assert_eq!(grid_nav(NavKey::Up, Some(5), n, cols), GridOutcome::Moved(1));
        assert_eq!(grid_nav(NavKey::Up, Some(2), n, cols), GridOutcome::Stay);
        assert_eq!(grid_nav(NavKey::Home, Some(5), n, cols), GridOutcome::Moved(0));
        assert_eq!(grid_nav(NavKey::End, Some(0), n, cols), GridOutcome::Moved(6));
    }

    #[test]
    fn tab_wraps_in_the_panel_and_the_first_key_starts_the_walk() {
        assert_eq!(grid_nav(NavKey::Tab, Some(6), 7, 4), GridOutcome::Moved(0));
        assert_eq!(grid_nav(NavKey::ShiftTab, Some(0), 7, 4), GridOutcome::Moved(6));
        assert_eq!(grid_nav(NavKey::Down, None, 7, 4), GridOutcome::Moved(0));
        assert_eq!(grid_nav(NavKey::Tab, None, 7, 4), GridOutcome::Moved(0));
        assert_eq!(grid_nav(NavKey::ShiftTab, None, 7, 4), GridOutcome::Moved(6));
        assert_eq!(grid_nav(NavKey::Activate, None, 7, 4), GridOutcome::Stay, "nothing under the cursor yet");
    }

    #[test]
    fn enter_and_the_menu_key_click_the_cell_in_the_panel_and_escape_closes_it() {
        assert_eq!(grid_nav(NavKey::Activate, Some(2), 7, 4), GridOutcome::Click(ClickKind::KeySelect, 2));
        assert_eq!(grid_nav(NavKey::Menu, Some(2), 7, 4), GridOutcome::Click(ClickKind::KeyContext, 2));
        assert_eq!(grid_nav(NavKey::Escape, Some(2), 7, 4), GridOutcome::Close);
        assert_eq!(grid_nav(NavKey::Escape, None, 0, 1), GridOutcome::Close);
        // an empty panel
        assert_eq!(grid_nav(NavKey::Down, None, 0, 1), GridOutcome::Stay);
        // a cursor past the end (the panel shrank) is pulled in
        assert_eq!(grid_nav(NavKey::Activate, Some(9), 3, 3), GridOutcome::Click(ClickKind::KeySelect, 2));
    }

    // ---- pictures

    #[test]
    fn red_and_blue_change_places_and_alpha_stays() {
        assert_eq!(rgba_to_bgra(&[1, 2, 3, 4, 10, 20, 30, 40]), vec![3, 2, 1, 4, 30, 20, 10, 40]);
        assert_eq!(rgba_to_bgra(&[1, 2, 3, 4, 9, 9]), vec![3, 2, 1, 4], "a part of a pixel is cut");
        assert!(rgba_to_bgra(&[]).is_empty());
    }

    #[test]
    fn asking_for_no_window_gives_no_keyboard() {
        assert!(!take_keyboard(0));
    }

    #[test]
    fn chevron_left_places_arrow_before_cells_when_shown() {
        assert_eq!(cells_x_for(false, true), 0.0);
        assert_eq!(cells_x_for(true, false), 0.0);
        assert_eq!(cells_x_for(true, true), CHEVRON_W);
        assert_eq!(chevron_x_for(3, true), 0.0);
        assert_eq!(chevron_x_for(3, false), 3.0 * cell_w());
        let g = glass();
        let ch = chevron_rect_for(g, 1.0, 3, true);
        let c0 = cell_rect_for(g, 1.0, 0, true, true);
        assert_eq!(ch.left, g.left + px(SIDE_PAD, 1.0));
        assert_eq!(c0.left, ch.right);
        assert_eq!(cell_rect_for(g, 1.0, 0, false, true).left, g.left + px(SIDE_PAD, 1.0));
    }
}
