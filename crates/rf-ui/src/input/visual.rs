use std::ops::Range;
use gpui::Pixels;
use unicode_bidi::{BidiClass, BidiInfo, Level, bidi_class};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy)]
pub(super) enum VisualDirection {
    Left,
    Right,
}

pub fn first_strong_is_rtl(text: &str) -> bool {
    text.chars()
        .find_map(|c| match bidi_class(c) {
            BidiClass::R | BidiClass::AL => Some(true),
            BidiClass::L => Some(false),
            _ => None,
        })
        .unwrap_or(false)
}

pub fn has_rtl(text: &str) -> bool {
    // ASCII has no right-to-left letters, and the byte scan is far cheaper than
    // asking the bidi class of every character in a plain text file.
    !text.is_ascii()
        && text.chars().any(|c| matches!(bidi_class(c), BidiClass::R | BidiClass::AL))
}

fn visual_boundaries(text: &str) -> Vec<usize> {
    let base_level = if first_strong_is_rtl(text) {
        Level::rtl()
    } else {
        Level::ltr()
    };
    let bidi = BidiInfo::new(text, Some(base_level));
    if bidi.paragraphs.is_empty() {
        return vec![0];
    }
    let mut boundaries = Vec::with_capacity(text.len() + 1);
    for paragraph in &bidi.paragraphs {
        let mut line_end = paragraph.range.end;
        while line_end > paragraph.range.start {
            let Some(ch) = text[paragraph.range.start..line_end].chars().next_back() else {
                break;
            };
            if bidi_class(ch) == BidiClass::B {
                line_end -= ch.len_utf8();
            } else {
                break;
            }
        }
        let line_range = paragraph.range.start..line_end;
        if line_range.is_empty() {
            if boundaries.last() != Some(&line_range.start) {
                boundaries.push(line_range.start);
            }
            continue;
        }
        let levels = bidi.reordered_levels(paragraph, line_range.clone());
        let para_text = &text[line_range.clone()];
        let graphemes: Vec<(usize, usize, Level)> = para_text
            .grapheme_indices(true)
            .map(|(rel_start, grapheme)| {
                let start = line_range.start + rel_start;
                (start, start + grapheme.len(), levels[start])
            })
            .collect();
        let g_levels: Vec<Level> = graphemes.iter().map(|(_, _, level)| *level).collect();
        let order = BidiInfo::reorder_visual(&g_levels);

        for index in order {
            let (start, end, level) = graphemes[index];
            let pair = if level.is_rtl() {
                [end, start]
            } else {
                [start, end]
            };
            for boundary in pair {
                if boundaries.last() != Some(&boundary) {
                    boundaries.push(boundary);
                }
            }
        }
    }
    if boundaries.is_empty() {
        boundaries.push(0);
    }
    boundaries
}

#[cfg(test)]
fn move_selection(
    text: &str,
    range: Range<usize>,
    cursor: usize,
    reversed: bool,
    direction: VisualDirection,
    extend: bool,
) -> Option<(Range<usize>, bool)> {
    if !has_rtl(text) {
        return None;
    }

    Some(move_on_path(&visual_boundaries(text), range, cursor, reversed, direction, extend))
}

pub(super) fn path(text: &str) -> Vec<usize> {
    if text.is_ascii() || !has_rtl(text) { return Vec::new(); }
    visual_boundaries(text)
}

pub(super) fn move_on_path(
    boundaries: &[usize], range: Range<usize>, cursor: usize, reversed: bool, direction: VisualDirection, extend: bool,
) -> (Range<usize>, bool) {
    let step = match direction {
        VisualDirection::Left => -1isize,
        VisualDirection::Right => 1,
    };

    if !extend && !range.is_empty() {
        let edge = boundaries
            .iter()
            .enumerate()
            .filter(|(_, offset)| range.start <= **offset && **offset <= range.end)
            .map(|(position, offset)| (position, *offset));
        let edge = match step {
            -1 => edge.min_by_key(|(position, _)| *position),
            _ => edge.max_by_key(|(position, _)| *position),
        }
        .map(|(_, offset)| offset)
        .unwrap_or(cursor);
        return (edge..edge, false);
    }

    let mut positions = boundaries.iter().enumerate().filter_map(|(i, &at)| (at == cursor).then_some(i));
    let position = if step < 0 {
        positions.rev().find(|i| *i > 0)
    } else {
        positions.find(|i| *i + 1 < boundaries.len())
    };
    let next = position
        .and_then(|i| i.checked_add_signed(step))
        .map(|i| boundaries[i])
        .unwrap_or(cursor);

    let anchor = if extend {
        if range.is_empty() {
            cursor
        } else if reversed {
            range.end
        } else {
            range.start
        }
    } else {
        next
    };
    let (start, end) = if extend {
        (anchor.min(next), anchor.max(next))
    } else {
        (next, next)
    };
    (start..end, extend && next < anchor)
}

/// Bidi marks draw nothing: a caret has the same place on both sides of one.
fn is_mark(c: char) -> bool {
    matches!(c, '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

struct Cell {
    range: Range<usize>,
    left: Pixels,
    right: Pixels,
    rtl: bool,
}

/// The caret's places in the drawn rows of one paragraph, as (byte, x) in reading order. Each row is its glyphs (byte, left x) and
/// its width. The caret stands after the letter before it, so it follows the typing in either direction; only where a row starts
/// does it stand before the next letter.
///
/// WHY (issue 153): a glyph's x is its left edge, which is where a right-to-left letter ends. And the order on the screen is the
/// shaper's: DirectWrite passes over the isolate marks of a rename box, so it cannot be worked out from the text alone.
pub(super) fn caret_stops(text: &str, rows: &[(Vec<(usize, Pixels)>, Pixels)]) -> Vec<Vec<(usize, Pixels)>> {
    let mark_at = |i: usize| text.get(i..).and_then(|s| s.chars().next()).is_none_or(is_mark);
    let mut starts: Vec<usize> = rows.iter().flat_map(|(glyphs, _)| glyphs.iter().map(|g| g.0)).filter(|&i| !mark_at(i)).collect();
    starts.sort_unstable();
    starts.dedup();
    rows.iter().map(|(glyphs, width)| {
        let mut glyphs: Vec<_> = glyphs.iter().copied().filter(|g| !mark_at(g.0)).collect();
        // one place for each letter: the parts of one (an accent) share its byte
        glyphs.sort_unstable();
        glyphs.dedup_by_key(|g| g.0);
        glyphs.sort_unstable_by_key(|g| (g.1, std::cmp::Reverse(g.0)));
        let mut cells = Vec::with_capacity(glyphs.len());
        for (n, &(from, left)) in glyphs.iter().enumerate() {
            let right = glyphs.get(n + 1).map_or(*width, |g| g.1);
            let to = starts.get(starts.partition_point(|&i| i <= from)).copied().unwrap_or(text.len());
            let rtl = match text[from..].chars().next().map(bidi_class) {
                Some(BidiClass::R | BidiClass::AL) => true,
                Some(BidiClass::L | BidiClass::EN | BidiClass::AN) => false,
                // a space or a dot runs the way its neighbours lie
                _ => match (glyphs.get(n + 1), n.checked_sub(1).map(|n| glyphs[n])) {
                    (Some(next), _) => next.0 < from,
                    (None, Some(before)) => before.0 > from,
                    (None, None) => false,
                },
            };
            // a ligature (lam-alef) is several letters in one glyph
            let letters: Vec<_> = text[from..to].grapheme_indices(true).filter(|(_, g)| !g.chars().all(is_mark)).collect();
            let step = (right - left) / letters.len().max(1) as f32;
            for (k, (at, g)) in letters.iter().enumerate() {
                let k = if rtl { letters.len() - 1 - k } else { k } as f32;
                cells.push(Cell { range: from + at..from + at + g.len(), left: left + step * k, right: left + step * (k + 1.), rtl });
            }
        }
        cells.sort_unstable_by_key(|c| c.range.start);
        let mut stops: Vec<(usize, Pixels)> = Vec::with_capacity(cells.len() + 1);
        for cell in cells {
            let (before, after) = if cell.rtl { (cell.right, cell.left) } else { (cell.left, cell.right) };
            // (a letter further on that does not follow the one before it: that one is on another row, with the caret's place)
            if stops.is_empty() {
                let marks = text[..cell.range.start].chars().rev().take_while(|&c| is_mark(c)).map(char::len_utf8).sum::<usize>();
                if marks == cell.range.start {
                    stops.extend(text[..marks].char_indices().map(|(i, _)| (i, before)));
                }
                stops.push((cell.range.start, before));
            }
            stops.push((cell.range.end, after));
            let mut at = cell.range.end;
            for c in text[at..].chars().take_while(|&c| is_mark(c)) {
                at += c.len_utf8();
                stops.push((at, after));
            }
        }
        stops
    }).collect()
}

/// Whether the caret stops at `at`, rather than at the far side of an isolate mark: what is typed there goes inside the isolate.
pub(super) fn is_place(text: &str, at: usize) -> bool {
    !text[at..].starts_with(['\u{2066}', '\u{2067}', '\u{2068}']) && !text[..at].ends_with('\u{2069}')
}

// A shaper may return glyphs in reading order. Sort their physical edges
// once, only when a right-to-left paragraph has a selection (issue 3527).
pub struct Edges {
    glyphs: Vec<(usize, Pixels)>,
    width: Pixels,
}

impl Edges {
    pub fn new(glyphs: impl Iterator<Item = (usize, Pixels)>, width: Pixels) -> Self {
        let mut glyphs: Vec<_> = glyphs.collect();
        glyphs.sort_unstable_by_key(|g| g.1);
        Self { glyphs, width }
    }

    pub fn spans(&self, range: Range<usize>, mut emit: impl FnMut(Range<Pixels>)) {
        let mut rest = self.glyphs.as_slice();
        let mut start = None;
        while let Some(&(_, x)) = rest.first() {
            let mut n = 0;
            let mut selected = false;
            while n < rest.len() && rest[n].1 == x {
                selected |= range.contains(&rest[n].0);
                n += 1;
            }
            if selected {
                start.get_or_insert(x);
            } else if let Some(left) = start.take() {
                emit(left..x);
            }
            rest = &rest[n..];
        }
        if let Some(left) = start && left < self.width { emit(left..self.width); }
    }
}

#[cfg(test)]
fn selection_spans(glyphs: impl Iterator<Item = (usize, Pixels)>, width: Pixels, range: Range<usize>) -> Vec<Range<Pixels>> {
    let mut spans = Vec::new();
    Edges::new(glyphs, width).spans(range, |span| spans.push(span));
    spans
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::px;

    /// (byte index, left x) of a line drawn with every glyph 10 px wide, given in the order the shaper lists them.
    fn line(order: &[usize]) -> Vec<(usize, Pixels)> {
        order.iter().enumerate().map(|(i, ix)| (*ix, px(10. * i as f32))).collect()
    }

    #[test]
    fn a_right_to_left_name_is_lit_where_its_letters_are_drawn() {
        // "אבג.png": the shaper lists the Hebrew run in reading order with its x running right to left
        // (bytes 0, 2, 4 drawn at 20, 10, 0), then ".png" left to right
        let glyphs = vec![(0, px(20.)), (2, px(10.)), (4, px(0.)), (6, px(30.)), (7, px(40.)), (8, px(50.)), (9, px(60.))];
        // the name without its extension: all three letters, one band (the toolkit drew only the "א", 20..30)
        assert_eq!(selection_spans(glyphs.clone().into_iter(), px(70.), 0..6), vec![px(0.)..px(30.)]);
        // one letter in the middle: where it is drawn
        assert_eq!(selection_spans(glyphs.clone().into_iter(), px(70.), 2..4), vec![px(10.)..px(20.)]);
        // the last letter and the extension, side by side in reading order but apart on the screen: two bands
        assert_eq!(selection_spans(glyphs.into_iter(), px(70.), 4..10), vec![px(0.)..px(10.), px(30.)..px(70.)]);
    }

    #[test]
    fn a_left_to_right_name_keeps_one_band_from_start_to_end() {
        let glyphs = line(&[0, 1, 2, 3, 4, 5]);
        assert_eq!(selection_spans(glyphs.clone().into_iter(), px(60.), 0..3), vec![px(0.)..px(30.)]);
        // the last glyph reaches the line's end
        assert_eq!(selection_spans(glyphs.into_iter(), px(60.), 4..6), vec![px(40.)..px(60.)]);
    }

    #[test]
    fn a_selection_split_by_the_screen_order_gives_two_bands() {
        // "ab אב": bytes 3 and 5 are drawn in the reverse order, a selection of "b א" lies in two places
        let glyphs = vec![(0, px(0.)), (1, px(10.)), (2, px(20.)), (3, px(40.)), (5, px(30.))];
        assert_eq!(selection_spans(glyphs.into_iter(), px(50.), 1..5), vec![px(10.)..px(30.), px(40.)..px(50.)]);
    }

    #[test]
    fn horizontal_caret_moves_in_visual_order_for_rtl_and_mixed_text() {
        let arabic = "ابت";
        assert_eq!(visual_boundaries(arabic), vec![arabic.len(), 4, 2, 0]);
        assert_eq!(
            move_selection(
                arabic,
                arabic.len()..arabic.len(),
                arabic.len(),
                false,
                VisualDirection::Right,
                false
            ),
            Some((4..4, false))
        );

        let mixed = "a אב";
        let boundaries = visual_boundaries(mixed);
        assert_eq!(boundaries.first(), Some(&0));
        assert!(
            boundaries
                .iter()
                .all(|offset| mixed.is_char_boundary(*offset))
        );
        assert!(move_selection(mixed, 0..0, 0, false, VisualDirection::Right, false).is_some());

        let combining = "שָ";
        assert_eq!(visual_boundaries(combining), vec![combining.len(), 0]);

        // Multi-paragraph RTL text must keep each paragraph in logical top-to-bottom order
        // without duplicating newline offsets or inverting paragraph 2 ahead of paragraph 1.
        let multiline = "ابت\nجحخ";
        assert_eq!(visual_boundaries(multiline), vec![6, 4, 2, 0, 13, 11, 9, 7]);
    }

    #[test]
    fn shift_and_selection_keep_the_active_caret_endpoint() {
        let text = "אב";
        let (range, reversed) =
            move_selection(text, 0..0, 0, false, VisualDirection::Left, true).unwrap();
        assert_eq!(range, 0..2);
        assert!(!reversed);

        let (collapsed, reversed) =
            move_selection(text, 0..2, 2, false, VisualDirection::Left, false).unwrap();
        assert_eq!(collapsed, 2..2);
        assert!(!reversed);
    }
    #[test]
    fn rename_selection_collapses_to_visual_edges() {
        let (text, start) = (String::from("\u{2067}اختبار.txt\u{2069}"), 3);
        let end = start + "اختبار".len();
        let range = start..end;
        let (left, _) = move_selection(&text, range.clone(), end, false, VisualDirection::Left, false).unwrap();
        assert_eq!(left, end..end);
        let (right, _) = move_selection(&text, range, end, false, VisualDirection::Right, false).unwrap();
        assert_eq!(right, start..start);
    }
}
