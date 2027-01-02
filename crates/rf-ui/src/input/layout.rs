use super::{ImeTarget, InputState, Rows, visual};
use crate::{Theme, scrollbar::Thumb, tokens::{BORDER, input, scroll}};
use gpui::{App, AvailableSpace, Bounds, ContentMask, DecorationRun, Element, ElementId, ElementInputHandler, Entity, Font, LineLayout,
    GlobalElementId, Hsla, InspectorElementId, LayoutId, MouseButton, MouseMoveEvent, MouseUpEvent, Pixels, Point, SharedString, Style, TextAlign,
    TextRun, Window, WrapAffinity, WrappedLine, fill, point, relative, size};
use std::cell::OnceCell;
use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;
use unicode_segmentation::UnicodeSegmentation;

pub(super) struct Text(pub Entity<InputState>);

#[derive(Clone, PartialEq)]
struct Metrics {
    font: Font,
    em: Pixels,
    line: Pixels,
    color: Hsla,
    align: TextAlign,
    scale: f32,
}

/// The height of a line. In a one-line field it is rounded to a device pixel, as GPUI rounds a label's: `Window::line_height` rounds
/// to a whole logical pixel, and a name's field stood a pixel lower than its label at 125% and 200% (issue 1146).
fn line_height(window: &Window, wraps: bool) -> Pixels {
    if wraps { return window.line_height(); }
    let (style, rem) = (window.text_style(), window.rem_size());
    window.pixel_snap(style.line_height.to_pixels(style.font_size.to_pixels(rem).into(), rem))
}

impl Metrics {
    fn read(window: &Window, cx: &App, state: &InputState) -> Self {
        let style = window.text_style();
        Self {
            font: style.font(), em: style.font_size.to_pixels(window.rem_size()), line: line_height(window, state.rows.is_some()),
            color: if state.value.text.is_empty() { cx.global::<Theme>().text_secondary } else { style.color },
            align: if window.is_layout_rtl() { gpui::mirrored_text_align(style.text_align) } else { style.text_align },
            scale: window.scale_factor(),
        }
    }

    fn same_glyphs(&self, other: &Self) -> bool {
        self.scale == other.scale && self.em == other.em && self.font == other.font
    }
}

struct Paragraph {
    line: WrappedLine,
    start: usize,
    y: Pixels,
    rtl: OnceCell<Option<Box<[visual::Edges]>>>,
}

/// A drawn row of a text with right-to-left letters.
struct CaretRow {
    y: Pixels,
    width: Pixels,
    /// (byte, x) in reading order, see [`visual::caret_stops`].
    stops: Vec<(usize, Pixels)>,
    /// First and last stop byte. A row with no stops borrows its neighbours'
    /// bounds, so both stay in order down the rows for binary search. The
    /// search skips such a row.
    lo: usize,
    hi: usize,
}

struct Carets {
    rows: Vec<CaretRow>,
    /// The bytes the arrow keys stop at, from left to right in each row.
    path: Vec<usize>,
}

impl Carets {
    /// The row and x for byte `i`: the first row holding it upstream, the last
    /// downstream (a wrap byte is the last stop of one row and the first of
    /// the next). Rows and stops are in document order, so both are binary
    /// searches instead of a scan of every stop. A row with no stops never
    /// ends the search. The search walks past it to a row that can hold the
    /// byte.
    fn find(&self, i: usize, upstream: bool) -> Option<(&CaretRow, Pixels)> {
        fn stop<'a>(row: &'a CaretRow, i: usize) -> Option<(&'a CaretRow, Pixels)> {
            let at = row.stops.partition_point(|s| s.0 < i);
            row.stops.get(at).filter(|s| s.0 == i).map(|s| (row, s.1))
        }
        if upstream {
            let mut r = self.rows.partition_point(|row| row.hi < i);
            while let Some(row) = self.rows.get(r) {
                if row.stops.is_empty() { r += 1; continue; }
                if row.lo > i { return None; }
                if let Some(found) = stop(row, i) { return Some(found); }
                r += 1;
            }
            None
        } else {
            let mut r = self.rows.partition_point(|row| row.lo <= i);
            while r > 0 {
                r -= 1;
                let row = &self.rows[r];
                if row.stops.is_empty() { continue; }
                if row.hi < i { return None; }
                if let Some(found) = stop(row, i) { return Some(found); }
            }
            None
        }
    }
}

// A field has one ink colour. Keep GPUI's cached glyphs directly, without
// allocating paragraph, wrap and decoration lists for every keystroke.
enum Lines {
    Single {
        line: Arc<LineLayout>,
        text: SharedString,
        rtl: OnceCell<Option<Box<visual::Edges>>>,
    },
    Wrapped {
        lines: Vec<Paragraph>,
        // The last stop on a wrapped row shares a byte with the next row's first stop.
        upstream: Option<usize>,
    },
}

pub(super) struct Layout {
    metrics: Metrics,
    wrap: Option<Pixels>,
    lines: Lines,
    carets: OnceCell<Option<Box<Carets>>>,
    mask: Vec<usize>,
    empty: bool,
    rows: usize,
    width: Pixels,
    view: Bounds<Pixels>,
    origin: Point<Pixels>,
}

// A bullet occupies three UTF-8 bytes. Its source may be a multi-scalar emoji.
const BULLET: &str = "•";

fn mask(text: &str) -> (SharedString, Vec<usize>) {
    let offsets: Vec<_> = text.grapheme_indices(true).map(|(i, _)| i).chain([text.len()]).collect();
    (BULLET.repeat(offsets.len() - 1).into(), offsets)
}

pub fn reveal(offset: Pixels, at: Pixels, extent: Pixels, viewport: Pixels, room: Pixels) -> Pixels {
    let end = (viewport - room).max(Pixels::ZERO);
    offset.min(at).max(at - end).min((extent - end).max(Pixels::ZERO)).max(Pixels::ZERO)
}

pub fn inset(align: TextAlign, available: Pixels, width: Pixels) -> Pixels {
    let spare = (available - width).max(Pixels::ZERO);
    match align {
        TextAlign::Left => Pixels::ZERO,
        TextAlign::Center => spare / 2.,
        TextAlign::Right => spare,
    }
}

pub fn grapheme_stop(text: &str, byte: usize) -> usize {
    if byte >= text.len() { return text.len(); }
    if byte == 0 || text.is_ascii() { return byte; }
    text.grapheme_indices(true).map(|(i, _)| i).find(|&i| i >= byte).unwrap_or(text.len())
}

impl InputState {
    fn shape(&mut self, metrics: &Metrics, width: Pixels, window: &Window) -> &mut Layout {
        let wrap = self.rows.map(|_| width.max(BORDER));
        // The single-line painter supplies colour and alignment at paint time.
        if let Some(l) = &mut self.layout
            && wrap.is_none() && l.wrap.is_none() && l.metrics.same_glyphs(metrics) {
            l.metrics.color = metrics.color;
            l.metrics.align = metrics.align;
            l.metrics.line = metrics.line;
        } else if !self.layout.as_ref().is_some_and(|l| &l.metrics == metrics && l.wrap == wrap) {
            let empty = self.value.text.is_empty();
            let (text, mask) = if empty { (self.placeholder.clone(), Vec::new()) }
                else if self.masked { mask(&self.value.text) } else { (self.value(), Vec::new()) };
            let run = TextRun { len: text.len(), font: metrics.font.clone(), color: metrics.color,
                background_color: None, underline: None, strikethrough: None };
            let (lines, rows, widest) = if wrap.is_none() {
                let line = window.text_system().layout_line(&text, metrics.em, &[run], None);
                let width = line.width;
                (Lines::Single { line, text, rtl: OnceCell::new() }, 1, width)
            } else {
                let shaped = window.text_system().shape_text(text, metrics.em, &[run], wrap, None).unwrap_or_default();
                let mut lines = Vec::with_capacity(shaped.len());
                let mut start = 0;
                let mut rows = 0usize;
                let mut widest = Pixels::ZERO;
                for line in shaped {
                    let y = metrics.line * rows;
                    rows += line.row_count();
                    widest = widest.max(line.content_width());
                    let len = line.len();
                    lines.push(Paragraph { line, start, y, rtl: OnceCell::new() });
                    start += len + 1;
                }
                (Lines::Wrapped { lines, upstream: None }, rows, widest)
            };
            // Auto-grow may measure at the new width before prepaint. Keep the
            // previous viewport until placement can reveal a rewrapped caret.
            let view = self.layout.as_ref().map_or_else(Bounds::default, |l| l.view);
            self.layout = Some(Layout {
                metrics: metrics.clone(), wrap, lines, carets: OnceCell::new(), mask, empty, rows, width: widest,
                view, origin: Point::default(),
            });
        }
        self.layout.as_mut().unwrap()
    }

    fn place(&mut self, bounds: Bounds<Pixels>, metrics: &Metrics, window: &Window) {
        self.shape(metrics, bounds.size.width, window);
        let l = self.layout.as_mut().unwrap();
        // The first paint after set_value deliberately shows the start of a path.
        let resized = l.view.size.width > Pixels::ZERO && l.view.size != bounds.size;
        l.view = bounds;
        l.origin = Point::default();
        let h = metrics.line;
        let height = h * l.rows;
        // Resizing a pane or showing the clear button can move the caret
        // outside the clip even though the text and selection haven't changed.
        if self.reveal || (resized && self.focus.is_focused(window)) {
            let p = l.position(self.value.head);
            self.scroll.x = reveal(self.scroll.x, p.x, l.width, bounds.size.width, input::CARET_ROOM);
            self.scroll.y = reveal(self.scroll.y, p.y, height - h, bounds.size.height, h);
            self.reveal = false;
        }
        self.scroll.y = self.scroll.y.min((height - bounds.size.height).max(Pixels::ZERO));
        if l.empty || (self.rows.is_some() && l.width <= bounds.size.width) || l.width + input::CARET_ROOM <= bounds.size.width {
            self.scroll.x = Pixels::ZERO;
        } else if resized {
            self.scroll.x = self.scroll.x.min(l.width + input::CARET_ROOM - bounds.size.width);
        }
        // (a one-line field is one line tall, so its line starts at the top, as a label's does: centred again, it took up half a pixel
        // that the bounds had lost to rounding)
        l.origin = bounds.origin - self.scroll;
    }
}

impl Layout {
    fn display(&self, byte: usize) -> usize {
        if self.empty { return 0; }
        if self.mask.is_empty() { byte } else { self.mask.partition_point(|&i| i < byte) * BULLET.len() }
    }

    fn source(&self, byte: usize) -> usize {
        if self.empty { return 0; }
        if self.mask.is_empty() { byte } else { self.mask[byte / BULLET.len()] }
    }

    fn align(&self) -> TextAlign {
        if self.width > self.view.size.width { TextAlign::Left } else { self.metrics.align }
    }

    fn line_origin(&self) -> Point<Pixels> {
        self.origin + point(inset(self.align(), self.view.size.width, self.width), Pixels::ZERO)
    }

    /// Where the caret stands in a text with right-to-left letters. `None` for any other: its glyphs give the place themselves.
    fn carets(&self) -> Option<&Carets> {
        self.carets.get_or_init(|| {
            let rtl = |text: &str| !text.is_ascii() && visual::has_rtl(text);
            let mut out = Carets { rows: Vec::new(), path: Vec::new() };
            let mut seen = HashSet::new();
            let mut add = |text: &str, start: usize, y: Pixels, rows: Vec<(Vec<(usize, Pixels)>, Pixels)>| {
                for (n, (mut stops, (_, width))) in visual::caret_stops(text, &rows).into_iter().zip(&rows).enumerate() {
                    if text.is_empty() { stops.push((0, Pixels::ZERO)); }
                    let mut places: Vec<_> = stops.iter().copied().filter(|s| visual::is_place(text, s.0)).collect();
                    places.sort_by_key(|s| s.1);
                    out.path.extend(places.iter().map(|s| start + s.0).filter(|&at| seen.insert(at)));
                    for s in &mut stops { s.0 += start; }
                    let lo = stops.first().map_or(usize::MAX, |s| s.0);
                    let hi = stops.last().map_or(0, |s| s.0);
                    out.rows.push(CaretRow { y: y + self.metrics.line * n, width: *width, stops, lo, hi });
                }
            };
            match &self.lines {
                _ if self.empty => return None,
                Lines::Single { line, text, .. } => {
                    if !rtl(text) { return None; }
                    let glyphs = line.runs.iter().flat_map(|r| r.glyphs.iter()).map(|g| (g.index, g.position.x)).collect();
                    add(text, 0, Pixels::ZERO, vec![(glyphs, self.width)]);
                }
                Lines::Wrapped { lines, .. } => {
                    if !lines.iter().any(|p| rtl(&p.line.text)) { return None; }
                    for p in lines {
                        add(&p.line.text, p.start, p.y, p.line.rows().map(|row| {
                            let glyphs = row.runs().flat_map(|(_, glyphs)| glyphs.iter());
                            (glyphs.map(|g| (g.index, g.position.x - row.start_x())).collect(), row.width())
                        }).collect());
                    }
                }
            }
            let mut hi = 0;
            for row in &mut out.rows {
                if row.stops.is_empty() { row.hi = hi; } else { hi = row.hi; }
            }
            let mut lo = usize::MAX;
            for row in out.rows.iter_mut().rev() {
                if row.stops.is_empty() { row.lo = lo; } else { lo = row.lo; }
            }
            Some(Box::new(out))
        }).as_deref()
    }

    /// The arrow keys' places from left to right, as drawn; `None` for a text without right-to-left letters.
    pub(super) fn path(&self) -> Option<&[usize]> {
        self.carets().map(|c| c.path.as_slice())
    }

    fn row_x(&self, row: &CaretRow) -> Pixels {
        inset(self.align(), self.view.size.width, row.width)
    }

    fn is_place(&self, at: usize) -> bool {
        match &self.lines {
            Lines::Single { text, .. } => visual::is_place(text, at),
            Lines::Wrapped { lines, .. } => lines.get(lines.partition_point(|l| l.start <= at).saturating_sub(1))
                .is_none_or(|p| visual::is_place(&p.line.text, at - p.start)),
        }
    }

    pub(super) fn set_upstream(&mut self, byte: Option<usize>) {
        if let Lines::Wrapped { upstream, .. } = &mut self.lines { *upstream = byte; }
    }

    fn position(&self, byte: usize) -> Point<Pixels> {
        let at_end = matches!(&self.lines, Lines::Wrapped { upstream: Some(i), .. } if *i == byte);
        self.position_on_row(byte, if at_end { WrapAffinity::Upstream } else { WrapAffinity::Downstream })
    }

    fn position_on_row(&self, byte: usize, affinity: WrapAffinity) -> Point<Pixels> {
        let i = self.display(byte);
        if let Some(carets) = self.carets() {
            if let Some((row, x)) = carets.find(i, affinity == WrapAffinity::Upstream) {
                return self.origin + point(self.row_x(row) + x, row.y);
            }
        }
        let lines = match &self.lines {
            Lines::Single { line, .. } => {
                if self.empty && self.metrics.align == TextAlign::Right {
                    return self.origin + point(self.view.size.width, Pixels::ZERO);
                }
                return self.line_origin() + point(line.x_for_index(i), Pixels::ZERO);
            }
            Lines::Wrapped { lines, .. } => lines,
        };
        let ix = lines.partition_point(|l| l.start <= i).saturating_sub(1);
        let Some(p) = lines.get(ix) else { return self.origin };
        let placed = p.line.placed(self.metrics.line, self.align(), self.view.size.width);
        let mut pos = placed.position_for_index(i - p.start, affinity).unwrap_or_default();
        if self.empty && self.metrics.align == TextAlign::Right { pos.x = self.view.size.width; }
        pos.y += p.y;
        self.origin + pos
    }

    pub(super) fn bounds(&self, r: Range<usize>) -> Bounds<Pixels> {
        let (a, b) = if r.is_empty() {
            let caret = self.position(r.start);
            (caret, caret)
        } else {
            (self.position_on_row(r.start, WrapAffinity::Downstream), self.position_on_row(r.end, WrapAffinity::Upstream))
        };
        Bounds::new(point(a.x.min(b.x), a.y), size((a.x - b.x).abs().max(BORDER), self.metrics.line))
    }

    pub(super) fn hit(&self, at: Point<Pixels>) -> usize {
        if self.empty { return 0; }
        if let Some(carets) = self.carets() {
            let local = at - self.origin;
            let Some(row) = carets.rows.get(carets.rows.partition_point(|r| r.y <= local.y).saturating_sub(1)) else { return 0 };
            let x = local.x - self.row_x(row);
            return row.stops.iter().filter(|s| self.is_place(s.0)).min_by_key(|s| (s.1 - x).abs()).map_or(0, |s| s.0);
        }
        let lines = match &self.lines {
            Lines::Single { line, text, .. } => {
                let x = at.x - self.line_origin().x;
                let i = if x < Pixels::ZERO {
                    line.runs.iter().find_map(|r| r.glyphs.first()).map_or(0, |g| g.index)
                } else if x >= self.width { text.len() } else { line.closest_index_for_x(x) };
                return self.source(grapheme_stop(text, i));
            }
            Lines::Wrapped { lines, .. } => lines,
        };
        let mut local = at - self.origin;
        let ix = lines.partition_point(|l| l.y <= local.y).saturating_sub(1);
        let Some(p) = lines.get(ix) else { return 0 };
        local.y = (local.y - p.y).clamp(Pixels::ZERO, (self.metrics.line * p.line.row_count() - BORDER).max(Pixels::ZERO));
        let placed = p.line.placed(self.metrics.line, self.align(), self.view.size.width);
        let i = placed.closest_index_for_position(local).unwrap_or_else(|i| i).min(p.line.len());
        self.source(p.start + grapheme_stop(&p.line.text, i))
    }

    pub(super) fn at_row_end(&self, byte: usize, y: Pixels) -> bool {
        self.wrap.is_some() && self.position_on_row(byte, WrapAffinity::Downstream).y > y
            && self.position_on_row(byte, WrapAffinity::Upstream).y <= y
    }

    pub(super) fn edge(&self, head: usize, start: bool) -> usize {
        let mut p = self.position(head);
        // Home and End are where the row begins and ends for the reader, whatever side that is
        if let Some(row) = self.carets().and_then(|c| c.rows.iter().rev().find(|r| self.origin.y + r.y <= p.y)) {
            let places = row.stops.iter().map(|s| s.0).filter(|&at| self.is_place(at));
            return if start { places.min() } else { places.max() }.unwrap_or(head);
        }
        p.x = self.origin.x + if start { Pixels::ZERO } else { self.width.max(self.view.size.width) };
        self.hit(p)
    }

    pub(super) fn vertical(&self, head: usize, goal: Option<Pixels>, key: &str) -> (usize, Pixels, bool) {
        let mut at = self.position(head);
        let x = goal.unwrap_or(at.x - self.origin.x);
        at.x = self.origin.x + x;
        let step = if key.starts_with("page") { self.view.size.height } else { self.metrics.line };
        at.y += if key.ends_with("up") { -step } else { step };
        let next = self.hit(at);
        (next, x, self.at_row_end(next, at.y))
    }

    // The frame already reserves a trailing inset. A thumb there leaves every
    // letter clickable and never changes the wrap width as the list grows.
    pub(super) fn thumb(&self, y: Pixels, rows: Option<Rows>) -> Option<(Bounds<Pixels>, Thumb)> {
        let gutter = match rows? {
            Rows::Name { .. } => input::NAME_PAD_X,
            Rows::List { .. } => input::PAD_X,
        };
        let track = Bounds::new(point(self.view.right(), self.view.top()), size(gutter, self.view.size.height));
        // The file list's minimum thumb can fill a three-row rename box (issue 1700).
        let min = scroll::MIN_LENGTH.min(track.size.height / 2.);
        let thumb = Thumb::with_minimum(track, gpui::Axis::Vertical, self.view.size.height, self.scroll_limit(), -y, BORDER, min)?;
        Some((track, thumb))
    }

    pub(super) fn line_height(&self) -> Pixels { self.metrics.line }

    pub(super) fn scroll_limit(&self) -> Pixels {
        (self.metrics.line * self.rows - self.view.size.height).max(Pixels::ZERO)
    }

    // Platform queries may request off-screen bounds. Only painting is limited
    // to visible paragraphs, even when the user selects the entire list.
    fn visible(&self, lines: &[Paragraph]) -> Range<usize> {
        let top = self.view.top() - self.origin.y;
        let start = lines.partition_point(|p| p.y <= top).saturating_sub(1);
        let end = lines.partition_point(|p| p.y < top + self.view.size.height);
        start.min(end)..end
    }

    pub(super) fn bands(&self, range: Range<usize>, draw: impl FnMut(Bounds<Pixels>)) {
        self.selection(range, false, draw);
    }

    fn selection(&self, range: Range<usize>, visible_only: bool, mut draw: impl FnMut(Bounds<Pixels>)) {
        if range.is_empty() || self.empty { return; }
        let range = self.display(range.start)..self.display(range.end);
        let h = self.metrics.line;
        let lines = match &self.lines {
            Lines::Single { line, text, rtl } => {
                let base = self.line_origin();
                // Typing alone needs neither a direction scan nor a glyph sort (issue 2015).
                let edges = rtl.get_or_init(|| {
                    if text.is_ascii() || !visual::has_rtl(text) { return None; }
                    let glyphs = line.runs.iter().flat_map(|run| run.glyphs.iter()).map(|g| (g.index, g.position.x));
                    Some(Box::new(visual::Edges::new(glyphs, self.width)))
                });
                if let Some(edges) = edges {
                    edges.spans(range, |span| {
                        draw(Bounds::new(base + point(span.start, Pixels::ZERO), size(span.end - span.start, h)));
                    });
                } else {
                    let left = line.x_for_index(range.start);
                    let right = line.x_for_index(range.end);
                    draw(Bounds::new(base + point(left, Pixels::ZERO), size((right - left).max(BORDER), h)));
                }
                return;
            }
            Lines::Wrapped { lines, .. } => lines,
        };
        let lines = if visible_only { &lines[self.visible(lines)] } else { lines };
        let first = lines.partition_point(|p| p.start <= range.start).saturating_sub(1);
        for p in &lines[first..] {
            if p.start >= range.end { break; }
            if p.start + p.line.len() < range.start { continue; }
            let a = range.start.saturating_sub(p.start);
            let b = (range.end - p.start).min(p.line.len());
            let placed = p.line.placed(h, self.align(), self.view.size.width);
            let base = self.origin + point(Pixels::ZERO, p.y);
            let edges = p.rtl.get_or_init(|| {
                if p.line.text.is_ascii() || !visual::has_rtl(&p.line.text) { return None; }
                Some(p.line.rows().map(|row| {
                    let glyphs = row.runs().flat_map(|(_, glyphs)| glyphs.iter())
                        .map(|g| (g.index, g.position.x - row.start_x()));
                    visual::Edges::new(glyphs, row.width())
                }).collect())
            });
            if let Some(edges) = edges {
                for (row, (line, edges)) in p.line.rows().zip(edges.iter()).enumerate() {
                    let x = inset(self.align(), self.view.size.width, line.width());
                    edges.spans(a..b, |span| {
                        draw(Bounds::new(base + point(x + span.start, h * row), size(span.end - span.start, h)));
                    });
                }
            } else {
                let mut from = a;
                for to in p.line.wrap_boundaries().iter().map(|w| p.line.runs()[w.run_ix].glyphs[w.glyph_ix].index)
                    .filter(|&i| i > a && i < b).chain([b]) {
                    let left = placed.position_for_index(from, WrapAffinity::Downstream).unwrap_or_default();
                    let right = placed.position_for_index(to, WrapAffinity::Upstream).unwrap_or_default();
                    draw(Bounds::new(base + left, size((right.x - left.x).max(BORDER), h)));
                    from = to;
                }
            }
        }
    }
}

/// Records the latest IME target and reports whether the platform needs fresh
/// candidate coordinates. Returns false when the target is unchanged so caret
/// blinks and idle repaints never schedule extra frames.
fn should_sync_ime(last: &mut Option<ImeTarget>, next: Option<ImeTarget>) -> bool {
    match next {
        Some(target) if *last != Some(target) => {
            *last = Some(target);
            true
        }
        Some(_) => false,
        None => {
            *last = None;
            false
        }
    }
}

impl Element for Text {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> { None }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> { None }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        let state = self.0.read(cx);
        let (min, max) = state.rows.map_or((1, 1), Rows::limits);
        if min == max {
            style.size.height = (line_height(window, state.rows.is_some()) * min).into();
            return (window.request_layout(style, None, cx), ());
        }
        let metrics = Metrics::read(window, cx, state);
        let entity = self.0.clone();
        let id = window.request_measured_layout(style, move |known, available, window, cx| {
            let width = known.width.unwrap_or_else(|| match available.width {
                AvailableSpace::Definite(w) => w,
                _ => Pixels::ZERO,
            });
            let count = if width <= Pixels::ZERO { min } else {
                entity.update(cx, |s, _| s.shape(&metrics, width, window).rows.clamp(min, max))
            };
            size(width, metrics.line * count)
        });
        (id, ())
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) {
        let metrics = Metrics::read(window, cx, self.0.read(cx));
        self.0.update(cx, |s, _| s.place(bounds, &metrics, window));
    }

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), _: &mut (), window: &mut Window, cx: &mut App) {
        let s = self.0.read(cx);
        window.handle_input(&s.focus, ElementInputHandler::new(bounds, self.0.clone()), cx);
        let active = s.focus.is_focused(window) && window.is_window_active();
        if let Some((track, thumb)) = s.layout.as_ref().and_then(|l| l.thumb(s.scroll.y, s.rows)) {
            let held = s.thumb_grab.is_some();
            let width = (if held { scroll::ACTIVE } else { scroll::THUMB }).min(track.size.width);
            let ink = cx.global::<Theme>().text_secondary.opacity(if held { 1. } else { scroll::REST_OPACITY });
            window.paint_quad(fill(thumb.bounds(track, width, true), ink).corner_radii(width / 2.));
        }
        if s.dragging {
            // Track outside the hit box too, so a drag can reveal the end of a long path.
            let drag = self.0.clone();
            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                if phase.capture() && ev.dragging() {
                    drag.update(cx, |s, cx| {
                        if let Some(layout) = &s.layout {
                            if let Some(grab) = s.thumb_grab {
                                if let Some((_, thumb)) = layout.thumb(s.scroll.y, s.rows)
                                    && let Some(y) = thumb.offset(ev.position, grab) {
                                    s.scroll.y = -y;
                                    s.reveal = false;
                                    cx.notify();
                                }
                            } else {
                                s.move_head(layout.hit(ev.position), ev.position.y, true, window, cx);
                            }
                        }
                    });
                }
            });
            let drag = self.0.clone();
            window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                if phase.capture() && ev.button == MouseButton::Left {
                    drag.update(cx, |s, cx| {
                        s.dragging = false;
                        s.thumb_grab = None;
                        cx.notify();
                    });
                }
            });
        }
        let selection = cx.global::<Theme>().selection();
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            self.0.update(cx, |s, cx| {
                let Some(l) = &s.layout else { return };
                let next_ime = (active && bounds.size.width > Pixels::ZERO && bounds.size.height > Pixels::ZERO).then(|| {
                    let head = s.value.head;
                    let anchor = s.composition.as_ref().map_or(head, |c| c.marked.start);
                    ImeTarget {
                        anchor: l.bounds(anchor..anchor),
                        caret: l.bounds(head..head),
                        scale: window.scale_factor().to_bits(),
                    }
                });
                if should_sync_ime(&mut s.ime_target, next_ime) {
                    // Push the caret's coordinates after paint installs the input handler,
                    // so the first IME composition does not open at (0, 0) or a previous field.
                    window.invalidate_character_coordinates();
                }
                if active {
                    for (a, b) in s.value.carets() {
                        if a == b {
                            if s.caret_visible {
                                let mut caret = l.bounds(b..b);
                                if caret.origin.x > bounds.right() { continue; }
                                caret.origin.x = caret.origin.x.min(bounds.right() - BORDER);
                                window.paint_quad(fill(caret, window.text_style().color));
                            }
                        } else {
                            l.selection(a.min(b)..a.max(b), true, |band| window.paint_quad(fill(band, selection)));
                        }
                    }
                    if let Some(c) = &s.composition {
                        // (a name's box in a row can be lower than its line: the bar stays in what is seen of it)
                        let seen = s.rows.is_none().then(|| window.content_mask().bounds.bottom());
                        l.selection(c.marked.clone(), true, |b| {
                            let bottom = seen.map_or(b.bottom(), |seen| seen.min(b.bottom()));
                            let bar = Bounds::new(point(b.left(), bottom - BORDER), size(b.size.width, BORDER));
                            window.paint_quad(fill(bar, l.metrics.color));
                        });
                    }
                }
                let lines = match &l.lines {
                    Lines::Single { line, .. } => {
                        let ink = DecorationRun { len: line.len as u32, color: l.metrics.color,
                            background_color: None, underline: None, strikethrough: None };
                        let _ = line.paint(l.line_origin(), l.metrics.line, TextAlign::Left, None, &[ink], window, cx);
                        return;
                    }
                    Lines::Wrapped { lines, .. } => lines,
                };
                for p in &lines[l.visible(lines)] {
                    let origin = l.origin + point(Pixels::ZERO, p.y);
                    let _ = p.line.paint(origin, l.metrics.line, l.align(), Some(bounds), window, cx);
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{FontId, GlyphId, ShapedGlyph, ShapedRun, px};

    // One ten-pixel glyph per stop, in the order the platform painted them.
    fn single(text: &'static str, stops: &[usize], align: TextAlign) -> Layout {
        let width = px(10. * stops.len() as f32);
        let glyphs = stops.iter().enumerate().map(|(i, &index)| ShapedGlyph {
            id: GlyphId(0), index, position: point(px(i as f32 * 10.), px(0.)), is_emoji: false,
        }).collect();
        let line = Arc::new(LineLayout {
            width, len: text.len(), runs: vec![ShapedRun { font_id: FontId(0), glyphs }], ..Default::default()
        });
        let origin = point(px(5.), px(7.));
        Layout {
            metrics: Metrics { font: Font::default(), em: px(14.), line: px(20.), color: gpui::black(), align, scale: 1. },
            lines: Lines::Single { line, text: text.into(), rtl: OnceCell::new() },
            carets: OnceCell::new(), width, rows: 1, wrap: None, mask: Vec::new(), empty: false, origin,
            view: Bounds::new(origin, size(px(80.), px(20.))),
        }
    }

    fn paragraph(text: &'static str, stops: &[usize], wrap: Option<usize>, start: usize, y: f32) -> Paragraph {
        let Lines::Single { line: unwrapped_layout, text, .. } = single(text, stops, TextAlign::Left).lines else { panic!() };
        let mut layout = gpui::WrappedLineLayout { unwrapped_layout, ..Default::default() };
        if let Some(glyph_ix) = wrap {
            layout.wrap_boundaries.push(gpui::WrapBoundary { run_ix: 0, glyph_ix });
        }
        let mut line = WrappedLine::default();
        *line = Arc::new(layout);
        line.text = text;
        Paragraph { line, start, y: px(y), rtl: OnceCell::new() }
    }

    // "abcdef\nxy\n" wraps after c. The last empty row still accepts a caret.
    fn wrapped() -> Layout {
        let mut l = single("", &[], TextAlign::Left);
        let lines = vec![
            paragraph("abcdef", &[0, 1, 2, 3, 4, 5], Some(3), 0, 0.),
            paragraph("xy", &[0, 1], None, 7, 40.),
            paragraph("", &[], None, 10, 60.),
        ];
        l.lines = Lines::Wrapped { lines, upstream: None };
        l.rows = 4;
        l.width = px(30.);
        l.wrap = Some(l.width);
        l.view.size = size(l.width, px(40.));
        l
    }

    #[test]
    fn end_and_clicks_can_land_on_either_side_of_a_wrap() {
        let mut l = wrapped();
        let end = l.edge(1, false);
        assert_eq!(end, 3);
        assert_eq!(l.hit(point(px(36.), px(12.))), end);
        assert!(l.at_row_end(end, px(12.)));
        assert!(!l.at_row_end(end, px(27.)));
        l.set_upstream(Some(end));
        assert_eq!(l.bounds(end..end).origin, point(px(35.), px(7.)));
        assert_eq!(l.edge(end, true), 0);
        assert_eq!(l.vertical(end, None, "down"), (6, px(30.), false));
        l.set_upstream(None);
        assert_eq!(l.position(end), point(px(5.), px(27.)));
        assert_eq!(l.edge(end, true), end);
        assert_eq!(l.vertical(6, None, "up"), (3, px(30.), true));
        assert_eq!(l.vertical(4, None, "pagedown"), (10, px(10.), false));
        assert_eq!(l.hit(point(px(20.), px(76.))), 10);
    }

    #[test]
    fn paint_skips_hidden_entries_but_ime_can_query_all_rows() {
        let mut l = wrapped();
        assert_eq!(l.scroll_limit(), px(40.));
        l.origin.y -= l.scroll_limit();
        assert_eq!(l.hit(point(px(15.), px(10.))), 8);
        let mut drawn = Vec::new();
        l.selection(1..10, true, |b| drawn.push(b));
        assert_eq!(drawn, [Bounds::new(l.view.origin, size(px(20.), px(20.)))]);
        let Lines::Wrapped { lines, .. } = &l.lines else { panic!() };
        assert!(lines[0].rtl.get().is_none());
        assert!(lines[1].rtl.get().is_some());
        let mut all = Vec::new();
        l.bands(1..10, |b| all.push(b));
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].size.width, px(20.));
        assert_eq!(all[1].size.width, px(30.));
        assert_eq!(all[2], drawn[0]);
        l.view.size.height = px(80.);
        assert_eq!(l.scroll_limit(), px(0.));
    }

    #[test]
    fn short_rename_tracks_leave_room_to_drag_without_covering_the_name() {
        let l = wrapped();
        let (track, thumb) = l.thumb(px(0.), Some(Rows::Name { max: 2 })).unwrap();
        assert_eq!(track.left(), l.view.right());
        assert_eq!(track.size.width, input::NAME_PAD_X);
        assert_eq!(thumb.offset(point(track.left(), track.bottom()), px(1.)), Some(-l.scroll_limit()));
    }

    #[test]
    fn rtl_selection_uses_the_scrolled_row_and_its_alignment() {
        let mut l = wrapped();
        l.metrics.align = TextAlign::Right;
        l.origin.y -= px(40.);
        let Lines::Wrapped { lines, .. } = &mut l.lines else { panic!() };
        lines[1] = paragraph("אב", &[2, 0], None, 7, 40.);
        lines[2].start = 12;
        assert!(lines[1].rtl.get().is_none());
        let mut spans = Vec::new();
        l.bands(7..9, |b| spans.push(b));
        assert_eq!(spans, [Bounds::new(point(px(25.), px(7.)), size(px(10.), px(20.)))]);
    }

    #[test]
    fn clicks_caret_and_highlight_share_the_aligned_origin() {
        for (align, left) in [(TextAlign::Left, 5.), (TextAlign::Center, 30.), (TextAlign::Right, 55.)] {
            let l = single("abc", &[0, 1, 2], align);
            assert_eq!(l.position(1), point(px(left + 10.), px(7.)));
            assert_eq!(l.hit(point(px(left + 16.), px(9.))), 2);
            assert_eq!(l.hit(point(px(left - 2.), px(9.))), 0);
            assert_eq!(l.hit(point(px(left + 32.), px(9.))), 3);
            let mut bands = Vec::new();
            l.bands(1..3, |b| bands.push(b));
            assert_eq!(bands, [Bounds::new(point(px(left + 10.), px(7.)), size(px(20.), px(20.)))]);
            assert_eq!(l.bounds(1..3), bands[0]);
        }
    }

    // "\u{2067}אבג.png\u{2069}" as DirectWrite draws it: the isolate marks have no glyph and the extension is on the right (issue 153).
    #[test]
    fn a_right_to_left_name_has_its_caret_where_the_next_letter_goes() {
        let l = single("\u{2067}אבג.png\u{2069}", &[7, 5, 3, 9, 10, 11, 12], TextAlign::Left);
        let x = |i| f32::from((l.position(i) - l.origin).x);
        assert_eq!([3, 5, 7, 9].map(x), [30., 20., 10., 0.], "each letter is left of the caret before it");
        assert_eq!([10, 13].map(x), [40., 70.]);
        assert_eq!([0, 16].map(x), [30., 70.], "the marks take no room");
        assert_eq!(l.path().unwrap(), [9, 7, 5, 3, 10, 11, 12, 13]);
        assert_eq!((l.edge(7, true), l.edge(7, false)), (3, 13));
        for at in [9, 7, 5, 3, 10, 13] { assert_eq!(l.hit(l.position(at)), at); }
    }

    #[test]
    fn a_wrapped_right_to_left_name_has_a_caret_on_both_rows() {
        let mut l = wrapped();
        let Lines::Wrapped { lines, .. } = &mut l.lines else { panic!() };
        *lines = vec![paragraph("אב גד", &[2, 0, 7, 5, 4], Some(2), 0, 0.)];
        l.rows = 2;
        assert_eq!(l.position(0), l.origin + point(px(20.), px(0.)));
        assert_eq!(l.position(2), l.origin + point(px(10.), px(0.)));
        assert_eq!(l.position_on_row(4, WrapAffinity::Upstream), l.origin);
        assert_eq!(l.position_on_row(4, WrapAffinity::Downstream), l.origin + point(px(30.), px(20.)));
        assert_eq!(l.position(9), l.origin + point(px(0.), px(20.)));
        assert_eq!((l.edge(7, true), l.edge(7, false)), (4, 9));
    }

    // The toolkit can wrap a right-to-left name in screen order: its end is then on the first row, before the extension on the second.
    #[test]
    fn a_name_wrapped_in_screen_order_keeps_the_caret_at_its_last_letter() {
        let mut l = wrapped();
        let Lines::Wrapped { lines, .. } = &mut l.lines else { panic!() };
        *lines = vec![paragraph("אב גד.t", &[7, 5, 2, 0, 9, 10], Some(2), 0, 0.)];
        l.rows = 2;
        assert_eq!(l.position(9), l.origin);
        assert_eq!(l.position(10), l.origin + point(px(30.), px(20.)));
    }

    // Grid Tiles center a wrapped name row by row, each by its own width (issue 4741).
    #[test]
    fn clicks_caret_and_highlight_follow_each_centered_row() {
        let mut l = single("", &[], TextAlign::Center);
        l.lines = Lines::Wrapped { lines: vec![paragraph("abcde", &[0, 1, 2, 3, 4], Some(3), 0, 0.)], upstream: None };
        l.rows = 2;
        l.width = px(30.);
        l.wrap = Some(px(50.));
        l.view.size = size(px(50.), px(40.));
        assert_eq!(l.position(1), point(px(25.), px(7.)));
        assert_eq!(l.position(4), point(px(30.), px(27.)));
        assert_eq!(l.hit(l.position(1) + point(px(1.), px(5.))), 1);
        assert_eq!(l.hit(l.position(4) + point(px(1.), px(5.))), 4);
        let mut bands = Vec::new();
        l.bands(1..5, |b| bands.push(b));
        assert_eq!(bands, [
            Bounds::new(point(px(25.), px(7.)), size(px(20.), px(20.))),
            Bounds::new(point(px(20.), px(27.)), size(px(20.), px(20.))),
        ]);
    }

    #[test]
    fn a_scrolled_line_does_not_apply_alignment_twice() {
        let mut l = single("abcd", &[0, 1, 2, 3], TextAlign::Right);
        l.view.size.width = px(22.);
        l.origin.x -= px(20.);
        assert_eq!(l.hit(l.view.origin), 2);
        assert_eq!(l.position(4).x, px(25.));
        assert_eq!(l.edge(2, true), 0);
        assert_eq!(l.edge(2, false), 4);
    }

    #[test]
    fn selection_uses_physical_glyphs_only_when_needed() {
        let l = single("aאב", &[0, 3, 1], TextAlign::Right);
        let Lines::Single { rtl: cache, .. } = &l.lines else { panic!() };
        l.bands(0..0, |_| panic!());
        assert!(cache.get().is_none());
        let mut spans = Vec::new();
        l.bands(0..3, |b| spans.push(b.left()..b.right()));
        assert_eq!(spans, [px(55.)..px(65.), px(75.)..px(85.)]);
        assert!(matches!(cache.get(), Some(Some(_))));
    }

    #[test]
    fn password_hits_and_ime_bounds_refer_to_the_original_graphemes() {
        let mut l = single("•••", &[0, 3, 6], TextAlign::Left);
        l.mask = mask("a👩‍💻b").1;
        assert_eq!(l.hit(point(px(24.), px(10.))), 12);
        assert_eq!(l.bounds(1..12).size.width, px(10.));
        assert_eq!(grapheme_stop("e\u{301}b", 1), 3);
        assert_eq!(grapheme_stop("👩‍💻b", 4), 11);
    }

    #[test]
    fn colour_and_alignment_do_not_change_the_glyph_cache_key() {
        let l = single("a", &[0], TextAlign::Left);
        let mut m = l.metrics.clone();
        m.color = gpui::white();
        m.align = TextAlign::Right;
        assert!(l.metrics.same_glyphs(&m));
        m.em = px(16.);
        assert!(!l.metrics.same_glyphs(&m));
        m.em = l.metrics.em;
        m.scale = 1.5;
        assert!(!l.metrics.same_glyphs(&m));
    }

    #[test]
    fn mask_offsets_follow_graphemes() {
        let (text, indices) = mask("a👩‍💻e\u{301}");
        assert_eq!(text.as_str(), "•••");
        assert_eq!(indices, [0, 1, 12, 15]);
    }

    #[test]
    fn caret_lookup_keeps_wrap_affinity_and_skips_empty_rows() {
        let row = |y: f32, stops: &[(usize, f32)], lo: usize, hi: usize| CaretRow {
            y: px(y), width: px(80.), stops: stops.iter().map(|&(b, x)| (b, px(x))).collect(), lo, hi,
        };
        // Byte 4 ends the first row and starts the second; the third row is empty.
        let carets = Carets { path: Vec::new(), rows: vec![
            row(0., &[(0, 80.), (2, 40.), (4, 0.)], 0, 4),
            row(20., &[(4, 80.), (6, 40.), (8, 0.)], 4, 8),
            row(40., &[], 10, 8),
            row(60., &[(10, 80.), (12, 40.)], 10, 12),
        ] };
        let at = |i, upstream| carets.find(i, upstream).map(|(r, x)| (r.y, x));
        assert_eq!(at(4, true), Some((px(0.), px(0.))), "upstream stays on the row above");
        assert_eq!(at(4, false), Some((px(20.), px(80.))), "downstream takes the row below");
        assert_eq!(at(0, true), Some((px(0.), px(80.))));
        assert_eq!(at(8, false), Some((px(20.), px(0.))));
        assert_eq!(at(10, true), Some((px(60.), px(80.))));
        assert_eq!(at(12, false), Some((px(60.), px(40.))));
        assert_eq!(at(3, true), None);
        assert_eq!(at(3, false), None);
        assert_eq!(at(9, true), None);
        assert_eq!(at(9, false), None);
        for i in 0..=13 {
            for upstream in [true, false] {
                let mut found = carets.rows.iter()
                    .filter_map(|row| row.stops.iter().find(|s| s.0 == i).map(|s| (row.y, s.1)));
                let want = if upstream { found.next() } else { found.last() };
                assert_eq!(at(i, upstream), want, "byte {i} upstream {upstream}");
            }
        }
    }

    #[test]
    fn caret_lookup_walks_past_an_empty_row_to_the_row_before_it() {
        let row = |y: f32, stops: &[(usize, f32)], lo: usize, hi: usize| CaretRow {
            y: px(y), width: px(80.), stops: stops.iter().map(|&(b, x)| (b, px(x))).collect(), lo, hi,
        };
        // The empty row carries the bound of the row before it. Byte 4 is
        // only in that row, so the search must not stop at the empty row.
        let carets = Carets { path: Vec::new(), rows: vec![
            row(0., &[(0, 80.), (2, 40.), (4, 0.)], 0, 4),
            row(20., &[], 4, 4),
            row(40., &[(6, 80.), (8, 40.)], 6, 8),
        ] };
        let at = |i, upstream| carets.find(i, upstream).map(|(r, x)| (r.y, x));
        assert_eq!(at(4, false), Some((px(0.), px(0.))), "downstream finds the row before the empty row");
        assert_eq!(at(4, true), Some((px(0.), px(0.))));
        assert_eq!(at(6, false), Some((px(40.), px(80.))));
        assert_eq!(at(6, true), Some((px(40.), px(80.))));
        assert_eq!(at(5, false), None);
        assert_eq!(at(5, true), None);
        for i in 0..=9 {
            for upstream in [true, false] {
                let mut found = carets.rows.iter()
                    .filter_map(|row| row.stops.iter().find(|s| s.0 == i).map(|s| (row.y, s.1)));
                let want = if upstream { found.next() } else { found.last() };
                assert_eq!(at(i, upstream), want, "byte {i} upstream {upstream}");
            }
        }
    }

    #[test]
    fn reveal_moves_only_far_enough_to_fit_the_caret() {
        assert_eq!(reveal(px(5.), px(12.), px(50.), px(20.), px(2.)), px(5.));
        assert_eq!(reveal(px(5.), px(50.), px(50.), px(20.), px(2.)), px(32.));
        assert_eq!(reveal(px(32.), px(2.), px(50.), px(20.), px(2.)), px(2.));
    }

    #[test]
    fn ime_coordinates_sync_on_focus_and_changes_without_repeating_while_idle() {
        let b1 = Bounds::new(point(px(100.), px(40.)), size(BORDER, px(20.)));
        let b2 = Bounds::new(point(px(110.), px(40.)), size(BORDER, px(20.)));
        let t1 = ImeTarget { anchor: b1, caret: b1, scale: 1.0f32.to_bits() };
        let t2 = ImeTarget { anchor: b1, caret: b2, scale: 1.0f32.to_bits() };
        let t3 = ImeTarget { anchor: b1, caret: b2, scale: 1.5f32.to_bits() };
        let mut last = None;

        assert!(should_sync_ime(&mut last, Some(t1)), "First active paint pushes the field's caret position");
        assert!(!should_sync_ime(&mut last, Some(t1)), "Idle repaints and caret blinks do not reschedule IME sync");
        assert!(should_sync_ime(&mut last, Some(t2)), "Caret movement updates IME coordinates");
        assert!(should_sync_ime(&mut last, Some(t3)), "DPI scale changes update physical IME coordinates");
        assert!(!should_sync_ime(&mut last, None), "Blur clears cached coordinates without pushing");
        assert!(should_sync_ime(&mut last, Some(t3)), "Returning focus pushes coordinates again even at the same spot");
    }
}
