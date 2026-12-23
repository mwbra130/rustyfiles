//! Selecting and copying text in the text viewer: a drag, a double click (a word), a triple click (a line), Shift+click (to
//! here), Ctrl+A and Ctrl+C. The viewer draws only the lines on screen, so the selection is kept as line numbers and offsets, not
//! as anything drawn, and a copy reads its lines from the file: what is copied is the file's text, tabs included, even where most
//! of it was never on screen.

use std::ops::Range;

use gpui::{HighlightStyle, Hsla};

/// A place in the text: a line, and a byte offset in that line as it is drawn (tabs opened to four spaces). [`END`] is the end of
/// the line, however long the line is in the file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
    pub line: usize,
    pub off: usize,
}

/// The end of a line (a line longer than the viewer draws is cut, and its end is not a drawn offset).
pub const END: usize = usize::MAX;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    /// Where the selection was started; it stays when Shift+click or the drag moves the other end.
    pub anchor: Pos,
    pub cursor: Pos,
}

impl Selection {
    pub fn at(p: Pos) -> Selection {
        Selection { anchor: p, cursor: p }
    }

    /// The whole file. The last line is [`END`] too: lines the background indexing has not found yet are in it.
    pub fn all() -> Selection {
        Selection { anchor: Pos::default(), cursor: Pos { line: END, off: END } }
    }

    /// The two ends in reading order.
    pub fn ordered(&self) -> (Pos, Pos) {
        if self.anchor <= self.cursor { (self.anchor, self.cursor) } else { (self.cursor, self.anchor) }
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.cursor
    }

    /// What of line `line` is selected, as a byte range of its drawn text (`len` bytes long).
    pub fn on_line(&self, line: usize, len: usize) -> Option<Range<usize>> {
        let (start, end) = self.ordered();
        if line < start.line || line > end.line {
            return None;
        }
        let s = if line == start.line { start.off.min(len) } else { 0 };
        let e = if line == end.line { end.off.min(len) } else { len };
        (s < e).then_some(s..e)
    }
}

/// The byte offset in the file's line `raw` of the drawn offset `off` (a tab is drawn as four spaces). An offset inside a tab's
/// spaces goes to the nearer side of the tab; one past the end, [`END`] among them, is the end of the line.
pub fn drawn_to_raw(raw: &str, off: usize) -> usize {
    let mut drawn = 0;
    for (i, c) in raw.char_indices() {
        if off <= drawn {
            return i;
        }
        let w = if c == '\t' { 4 } else { c.len_utf8() };
        if off < drawn + w {
            return if off - drawn < w.div_ceil(2) { i } else { i + c.len_utf8() };
        }
        drawn += w;
    }
    raw.len()
}

/// The word around the drawn offset `off` of `line` (letters, digits and `_`); on anything else, that one character.
pub fn word_at(line: &str, off: usize) -> Range<usize> {
    let mut off = off.min(line.len());
    while !line.is_char_boundary(off) {
        off -= 1;
    }
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let Some(here) = line[off..].chars().next() else {
        // (past the end: the last word of the line, if the line ends in one)
        return match line.chars().next_back() {
            Some(c) if is_word(c) => word_at(line, line.len() - c.len_utf8()),
            _ => off..off,
        };
    };
    if !is_word(here) {
        return off..off + here.len_utf8();
    }
    let start = line[..off].char_indices().rev().take_while(|(_, c)| is_word(*c)).last().map_or(off, |(i, _)| i);
    let end = line[off..].char_indices().find(|(_, c)| !is_word(*c)).map_or(line.len(), |(i, _)| off + i);
    start..end
}

/// `highlights` (sorted, not overlapping) with the selected bytes `sel` on the background `bg`: a highlight that the selection
/// cuts is split, so that the colours of the code stay under the selection and no two ranges overlap.
pub fn with_selection(highlights: Vec<(Range<usize>, HighlightStyle)>, sel: Range<usize>, bg: Hsla) -> Vec<(Range<usize>, HighlightStyle)> {
    if sel.is_empty() {
        return highlights;
    }
    let mut cuts: Vec<usize> = highlights.iter().flat_map(|(r, _)| [r.start, r.end]).chain([sel.start, sel.end]).collect();
    cuts.sort_unstable();
    cuts.dedup();
    let mut out = Vec::new();
    for w in cuts.windows(2) {
        let piece = w[0]..w[1];
        let style = highlights.iter().find(|(r, _)| r.start <= piece.start && piece.end <= r.end).map(|(_, s)| *s);
        let selected = sel.start <= piece.start && piece.end <= sel.end;
        match (style, selected) {
            (Some(s), false) => out.push((piece, s)),
            (s, true) => out.push((piece, HighlightStyle { background_color: Some(bg), ..s.unwrap_or_default() })),
            (None, false) => {}
        }
    }
    out
}

/// The selected text, read from the file a line at a time (`line` gives a line without its line break, `None` past the last).
/// Lines are joined with CRLF. `None` when it would be longer than `limit` bytes.
pub fn copy_text(line: impl Fn(usize) -> Option<String>, sel: &Selection, limit: usize) -> Option<String> {
    let (start, end) = sel.ordered();
    let mut out = String::new();
    let mut i = start.line;
    while i <= end.line {
        let Some(raw) = line(i) else { break };
        if i > start.line {
            out.push_str("\r\n");
        }
        let a = if i == start.line { drawn_to_raw(&raw, start.off) } else { 0 };
        let b = if i == end.line { drawn_to_raw(&raw, end.off) } else { raw.len() };
        out.push_str(&raw[a..b.max(a)]);
        if out.len() > limit {
            return None;
        }
        if i == usize::MAX {
            break;
        }
        i += 1;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pos(line: usize, off: usize) -> Pos {
        Pos { line, off }
    }

    #[test]
    fn a_selection_covers_its_lines_in_reading_order() {
        // dragged upwards: from line 3 back to line 1
        let s = Selection { anchor: pos(3, 2), cursor: pos(1, 4) };
        assert_eq!(s.on_line(0, 10), None);
        assert_eq!(s.on_line(1, 10), Some(4..10));
        assert_eq!(s.on_line(2, 7), Some(0..7));
        assert_eq!(s.on_line(3, 10), Some(0..2));
        assert_eq!(s.on_line(4, 10), None);
        // one line, and a click that selected nothing
        assert_eq!(Selection { anchor: pos(5, 6), cursor: pos(5, 1) }.on_line(5, 9), Some(1..6));
        assert_eq!(Selection::at(pos(5, 3)).on_line(5, 9), None);
        // the end of a line is past its drawn length
        assert_eq!(Selection { anchor: pos(0, 2), cursor: pos(0, END) }.on_line(0, 5), Some(2..5));
        assert_eq!(Selection::all().on_line(123_456, 3), Some(0..3));
    }

    #[test]
    fn drawn_offsets_go_back_to_the_files_tabs() {
        // "\tx" is drawn "    x"
        assert_eq!(drawn_to_raw("\tx", 0), 0);
        assert_eq!(drawn_to_raw("\tx", 1), 0, "in the first half of the tab: before it");
        assert_eq!(drawn_to_raw("\tx", 3), 1, "in the second half: after it");
        assert_eq!(drawn_to_raw("\tx", 4), 1);
        assert_eq!(drawn_to_raw("\tx", 5), 2);
        assert_eq!(drawn_to_raw("\tx", END), 2);
        assert_eq!(drawn_to_raw("ağ\tb", 3), 3, "after the two bytes of ğ");
        assert_eq!(drawn_to_raw("ağ\tb", 7), 4);
        assert_eq!(drawn_to_raw("", 7), 0);
    }

    #[test]
    fn a_double_click_takes_the_word() {
        let l = "let ağaç_2 = foo(x);";
        assert_eq!(&l[word_at(l, 5)], "ağaç_2");
        assert_eq!(&l[word_at(l, 4)], "ağaç_2");
        assert_eq!(&l[word_at(l, 3)], " ");
        assert_eq!(&l[word_at(l, 16)], "foo");
        assert_eq!(&l[word_at(l, 18)], "(");
        assert_eq!(&l[word_at(l, END)], "", "past the end after ';': nothing");
        assert_eq!(&"abc def"[word_at("abc def", END)], "def");
        assert_eq!(word_at("", 0), 0..0);
        // (an offset inside a character goes back to its start)
        assert_eq!(&l[word_at(l, 6)], "ağaç_2");
    }

    #[test]
    fn the_selection_splits_the_colours_under_it() {
        let red = HighlightStyle { color: Some(gpui::rgb(0xff0000).into()), ..Default::default() };
        let blue = HighlightStyle { color: Some(gpui::rgb(0x0000ff).into()), ..Default::default() };
        let bg: Hsla = gpui::rgb(0x00ff00).into();
        let sel = |s: HighlightStyle| HighlightStyle { background_color: Some(bg), ..s };
        let out = with_selection(vec![(0..4, red), (6..10, blue)], 2..8, bg);
        assert_eq!(out, vec![(0..2, red), (2..4, sel(red)), (4..6, sel(HighlightStyle::default())), (6..8, sel(blue)), (8..10, blue)]);
        // nothing selected: unchanged
        assert_eq!(with_selection(vec![(0..4, red)], 3..3, bg), vec![(0..4, red)]);
        // no colours at all
        assert_eq!(with_selection(vec![], 1..3, bg), vec![(1..3, sel(HighlightStyle::default()))]);
    }

    #[test]
    fn a_copy_reads_the_files_lines() {
        let lines = ["first\tline", "second", "", "fourth"];
        let line = |i: usize| lines.get(i).map(|s| s.to_string());
        // from inside the tab ("first" + 4 spaces: drawn offset 8 is after the tab) to the middle of the last line
        let s = Selection { anchor: pos(3, 3), cursor: pos(0, 8) };
        assert_eq!(copy_text(line, &s, 1000).as_deref(), Some("line\r\nsecond\r\n\r\nfou"));
        assert_eq!(copy_text(line, &Selection::all(), 1000).as_deref(), Some("first\tline\r\nsecond\r\n\r\nfourth"));
        assert_eq!(copy_text(line, &Selection { anchor: pos(1, 1), cursor: pos(1, 4) }, 1000).as_deref(), Some("eco"));
        assert_eq!(copy_text(line, &Selection::all(), 10), None, "over the limit: nothing");
    }
}
