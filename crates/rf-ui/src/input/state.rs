use super::*;
use crate::{Theme, tokens::{BORDER, input}};
use gpui::{Bounds, ClipboardItem, Context, EntityInputHandler, Point, UTF16Selection, Window, point, size};
use std::borrow::Cow;
use std::time::Duration;
use unicode_segmentation::UnicodeSegmentation as _;

pub(super) fn plain(text: &str, rows: Option<Rows>, paste: bool) -> Cow<'_, str> {
    if matches!(rows, Some(Rows::Name { .. })) {
        // Filter before replacing the selection so undo and the caret still refer
        // to the same edit, even when the pasted name ends in a line break.
        if text.contains(['\r', '\n']) { return text.replace(['\r', '\n'], "").into(); }
    } else if rows.is_some() {
        return list_text(text);
    } else if text.contains(['\n', '\r', '\t']) {
        // A pasted line break separates words, including a Windows CRLF (issue 4718).
        if paste {
            return text.replace("\r\n", " ").replace(['\r', '\n'], " ").replace('\t', "").into();
        }
        return text.replace(['\r', '\n', '\t'], "").into();
    }
    Cow::Borrowed(text)
}

fn list_text(text: &str) -> Cow<'_, str> {
    if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n").into()
    } else {
        Cow::Borrowed(text)
    }
}

fn clip(text: &str, r: Range<usize>) -> Range<usize> {
    let a = text.floor_char_boundary(r.start.min(text.len()));
    a..if r.end <= r.start { a } else { text.ceil_char_boundary(r.end.min(text.len())) }
}

fn utf16(text: &str, byte: usize) -> usize {
    if text.is_ascii() { byte.min(text.len()) } else { text[..text.floor_char_boundary(byte)].encode_utf16().count() }
}

fn bytes(text: &str, range: Range<usize>) -> Range<usize> {
    if text.is_ascii() { return clip(text, range); }
    let mut units = 0;
    let mut start = None;
    for (i, c) in text.char_indices() {
        if start.is_none() && units + c.len_utf16() > range.start {
            if range.is_empty() { return i..i; }
            start = Some(i);
        }
        if units >= range.end { break; }
        units += c.len_utf16();
        if units >= range.end {
            let end = i + c.len_utf8();
            return start.unwrap_or(end)..end;
        }
    }
    start.unwrap_or(text.len())..text.len()
}

/// How long composed text stands still before a search box hears of it.
const SETTLE: Duration = Duration::from_millis(250);

/// Whether a search box should hear of this composed text: it ends with a whole Korean syllable, or it changed after one was told. The
/// letters of Pinyin and kana on the way to a word are no text to search for, and neither is a single Korean letter.
fn tells(marked: &str, told: bool) -> bool {
    told || marked.chars().next_back().is_some_and(|c| ('\u{AC00}'..='\u{D7A3}').contains(&c))
}

/// `text` without the single Korean letter that `marked` ends with, if it does. Backspace leaves one of a syllable: 티 becomes ㅌ.
fn without_letter(text: &SharedString, marked: &Range<usize>) -> SharedString {
    match text[marked.clone()].char_indices().next_back() {
        Some((at, '\u{3131}'..='\u{318E}')) => format!("{}{}", &text[..marked.start + at], &text[marked.end..]).into(),
        _ => text.clone(),
    }
}

impl Value {
    /// Replaces the text; the kept UTF-16 length goes with the old text.
    pub(super) fn set_text(&mut self, text: SharedString) {
        self.text = text;
        self.units.set(None);
    }

    /// The text's length in UTF-16 units, scanned once and then kept.
    fn utf16_len(&self) -> usize {
        match self.units.get() {
            Some(units) => units,
            None => {
                let units = self.text.encode_utf16().count();
                self.units.set(Some(units));
                units
            }
        }
    }

    /// Whether the text is ASCII: its UTF-16 length is its byte length exactly then.
    fn is_ascii(&self) -> bool { self.utf16_len() == self.text.len() }

    /// The UTF-16 offset of byte `byte` in the text.
    fn utf16_at(&self, byte: usize) -> usize {
        if byte >= self.text.len() {
            self.utf16_len()
        } else if self.is_ascii() {
            byte
        } else {
            utf16(&self.text, byte)
        }
    }

    /// The UTF-16 range a byte range names, counted in one pass to its end instead of
    /// a pass to its start and then another to its end.
    fn utf16_range(&self, range: Range<usize>) -> Range<usize> {
        if self.is_ascii() { return range.start.min(self.text.len())..range.end.min(self.text.len()); }
        if range.end < range.start { return self.utf16_at(range.start)..self.utf16_at(range.end); }
        let start = self.text.floor_char_boundary(range.start.min(self.text.len()));
        let end = self.text.floor_char_boundary(range.end.min(self.text.len()));
        let first = self.text[..start].encode_utf16().count();
        first..first + self.text[start..end].encode_utf16().count()
    }

    /// The byte range a UTF-16 range names in the text.
    fn bytes_range(&self, range: Range<usize>) -> Range<usize> {
        if self.is_ascii() {
            clip(&self.text, range)
        } else if range.start >= self.utf16_len() {
            self.text.len()..self.text.len()
        } else {
            bytes(&self.text, range)
        }
    }

    pub(super) fn range(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    fn select(&mut self, range: Range<usize>, reversed: bool) {
        self.extra = None;
        let r = clip(&self.text, range);
        (self.anchor, self.head) = if reversed { (r.end, r.start) } else { (r.start, r.end) };
    }

    // IME selections are UTF-16 offsets relative to the preedit, even when
    // the marked text itself starts halfway through a UTF-8 file name.
    fn preedit(&mut self, target: Range<usize>, text: &str, selection: Option<Range<usize>>) -> Range<usize> {
        let start = target.start;
        self.replace(target, text);
        if let Some(selection) = selection {
            let r = bytes(text, selection);
            self.select(start + r.start..start + r.end, false);
        }
        start..start + text.len()
    }

    fn replace(&mut self, range: Range<usize>, input: &str) {
        self.extra = None;
        let r = clip(&self.text, range);
        let mut result = String::with_capacity(self.text.len() - r.len() + input.len());
        result.push_str(&self.text[..r.start]);
        result.push_str(input);
        self.head = result.len();
        self.anchor = self.head;
        result.push_str(&self.text[r.end..]);
        self.set_text(result.into());
    }
}

/// Where an edit without an explicit platform range lands: the active preedit, or the selection.
fn target_range(value: &Value, composition: Option<&Composition>, range: Option<Range<usize>>) -> Range<usize> {
    range.map(|r| value.bytes_range(r))
        .or_else(|| composition.map(|c| c.marked.clone()))
        .unwrap_or_else(|| value.range())
}

/// Applies an IME preedit update. Returns the pre-composition value when an empty preedit
/// ends the composition, or `None` while marked text stays active.
fn apply_preedit(
    value: &mut Value,
    composition: &mut Option<Composition>,
    range: Option<Range<usize>>,
    text: &str,
    selection: Option<Range<usize>>,
) -> Option<Value> {
    let target = target_range(value, composition.as_ref(), range);
    let before = composition.take().map_or_else(|| value.clone(), |c| c.before);
    let marked = value.preedit(target, text, selection);
    if marked.is_empty() {
        Some(before)
    } else {
        *composition = Some(Composition { before, marked });
        None
    }
}

/// Caret bounds from the element's painted rect when shaped layout has been cleared
/// and an input method asks for the caret before the next paint.
fn fallback_bounds(element_bounds: Bounds<Pixels>, line_height: Pixels, multiline: bool, rtl: bool) -> Option<Bounds<Pixels>> {
    let (w, h) = (f32::from(element_bounds.size.width), f32::from(element_bounds.size.height));
    if !(w > 0. && h > 0. && w.is_finite() && h.is_finite()) {
        return None;
    }
    let height = if multiline && line_height > Pixels::ZERO {
        element_bounds.size.height.min(line_height)
    } else {
        element_bounds.size.height
    };
    let x = if rtl {
        (element_bounds.right() - BORDER).max(element_bounds.left())
    } else {
        element_bounds.left()
    };
    Some(Bounds::new(point(x, element_bounds.top()), size(BORDER, height)))
}

impl InputState {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle().tab_stop(true);
        let enter = cx.on_focus(&focus, window, |s, _, cx| {
            s.ime_target = None;
            s.reset_blink(cx);
            cx.emit(InputEvent::Focus);
            cx.notify();
        });
        let leave = cx.on_blur(&focus, window, |s, window, cx| {
            s.unmark_text(window, cx);
            s.ime_target = None;
            s.dragging = false;
            s.thumb_grab = None;
            s.typing = None;
            s.blink = None;
            cx.emit(InputEvent::Blur);
            cx.notify();
        });
        let activation = cx.observe_window_activation(window, |s, window, cx| {
            if s.focus.is_focused(window) {
                s.ime_target = None;
                if window.is_window_active() { s.reset_blink(cx); } else { s.blink = None; }
                cx.notify();
            }
        });
        Self {
            focus, _listeners: [enter, leave, activation], value: Value::default(), placeholder: SharedString::default(),
            rows: None, masked: false, menu_enabled: true, composition: None, settling: None, told: false,
            undo: Vec::new(), redo: Vec::new(), replaced: None, typing: None, layout: None, ime_target: None, visual_path: Default::default(), scroll: Point::default(),
            reveal: false, goal_x: None, dragging: false, thumb_grab: None, blink: None, caret_visible: true,
        }
    }

    fn reset_blink(&mut self, cx: &mut Context<Self>) {
        self.caret_visible = true;
        self.blink = None;
        if cx.reduce_motion() || !(cx.global::<Theme>().animations)() { return; }
        self.blink = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(input::BLINK).await;
                let Ok(true) = this.update(cx, |s, cx| {
                    let active = !cx.reduce_motion() && (cx.global::<Theme>().animations)();
                    if !active || s.value.carets().any(|(a, b)| a == b) {
                        s.caret_visible = !active || !s.caret_visible;
                        cx.notify();
                    }
                    active
                }) else { break };
            }
        }));
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    pub fn placeholder(mut self, text: impl Into<SharedString>) -> Self {
        self.placeholder = text.into();
        self
    }

    pub fn set_placeholder(&mut self, text: impl Into<SharedString>, _: &mut Window, cx: &mut Context<Self>) {
        self.placeholder = text.into();
        if self.value.text.is_empty() { self.layout = None; }
        cx.notify();
    }

    pub fn masked(mut self, masked: bool) -> Self {
        self.masked = masked;
        self
    }

    pub fn is_masked(&self) -> bool { self.masked }

    pub fn set_context_menu_enabled(&mut self, enabled: bool) { self.menu_enabled = enabled; }

    pub fn default_value(mut self, text: impl Into<SharedString>) -> Self {
        let text = self.normalized(text.into());
        self.value.set_text(text);
        self
    }

    fn normalized(&self, text: SharedString) -> SharedString {
        match plain(&text, self.rows, false) {
            Cow::Borrowed(_) => text,
            Cow::Owned(s) => s.into(),
        }
    }

    pub fn value(&self) -> SharedString { self.value.text.clone() }
    /// The text a search box searches for after `Change` or `Composing`. It is `value`, except when Backspace took a composed syllable
    /// apart that was searched for already: 러스티 is then 러스ㅌ, which finds nothing, so the search goes back to 러스 (issue 7824).
    pub fn search_text(&self) -> SharedString {
        match &self.composition {
            Some(c) if self.told => without_letter(&self.value.text, &c.marked),
            _ => self.value(),
        }
    }
    pub fn selected_range(&self) -> Range<usize> { self.value.range() }
    pub fn cursor(&self) -> usize { self.value.head }
    /// The text the edit behind the last `Change` took out: the selection that was typed over, for one. A subscriber cannot tell it from
    /// the two texts when the new one shares letters with it. `None` after undo and with several carets.
    pub fn replaced(&self) -> Option<SharedString> { self.replaced.clone() }
    pub fn is_selection_reversed(&self) -> bool { self.value.head < self.value.anchor }

    // Subscribers use this to restore search text and repair rename isolates.
    // Reporting another user edit here would feed the same change back into them.
    pub fn set_value(&mut self, text: impl Into<SharedString>, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.normalized(text.into());
        let head = if self.rows.is_some() { 0 } else { text.len() };
        self.value = Value { text, units: std::cell::Cell::new(None), anchor: head, head, extra: None };
        self.undo.clear();
        self.redo.clear();
        self.composition = None;
        self.settling = None;
        self.told = false;
        self.typing = None;
        self.scroll = Point::default();
        self.changed(window, cx);
        self.reveal = false;
    }

    pub fn set_selected_range(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        self.set_selected_range_with_direction(range, false, cx);
    }

    pub fn set_selected_range_with_direction(&mut self, range: Range<usize>, reversed: bool, cx: &mut Context<Self>) {
        self.value.select(range, reversed);
        if let Some(l) = &mut self.layout { l.set_upstream(None); }
        self.typing = None;
        self.goal_x = None;
        self.reveal = true;
        if self.blink.is_some() { self.reset_blink(cx); }
        cx.notify();
    }

    pub fn select_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_selected_range(0..self.value.text.len(), cx);
        window.notify_text_selection_changed(&self.focus);
    }

    pub fn insert(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.edit(self.cursor()..self.cursor(), &text, false, window, cx);
    }

    pub(super) fn changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.layout = None;
        self.visual_path.take();
        self.reveal = true;
        self.goal_x = None;
        if self.focus.is_focused(window) { self.reset_blink(cx); }
        window.notify_text_input_changed(&self.focus);
        cx.notify();
    }

    /// Tells a search box about a syllable that is still being composed, once the typing rests.
    ///
    /// WHY (issue 7824): Korean ends a syllable only when the next one begins, so the last one was missing from the search until another
    /// key was pressed. The wait is there because the text on the way is no word: before 러스티 it is 러슽, which finds nothing, and the
    /// results would go and come back between two keys.
    fn tell_composing(&mut self, cx: &mut Context<Self>) {
        self.settling = None;
        if !self.composition.as_ref().is_some_and(|c| tells(&self.value.text[c.marked.clone()], self.told)) { return; }
        self.settling = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE).await;
            let _ = this.update(cx, |s, cx| {
                s.told = true;
                cx.emit(InputEvent::Composing);
            });
        }));
    }

    pub(super) fn commit(&mut self, before: Value, typing: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.settling = None;
        let told = std::mem::take(&mut self.told);
        if before.text != self.value.text {
            let join = typing && self.typing.is_some_and(|t| t.elapsed().as_millis() < 1000);
            self.typing = typing.then(Instant::now);
            if !join {
                // Snapshots share the immutable text with the last frame. Bound history
                // for pastes of long folder lists as well as for short names.
                let limit = (4 * 1024 * 1024 / before.text.len().max(1)).clamp(1, 128);
                if self.undo.len() >= limit { self.undo.drain(..=self.undo.len() - limit); }
                self.undo.push(before);
            }
            self.redo.clear();
            cx.emit(InputEvent::Change);
        } else if told {
            // (the composed syllable was given up: a search box still has it)
            cx.emit(InputEvent::Change);
        }
        self.changed(window, cx);
    }

    pub(super) fn edit(&mut self, range: Range<usize>, text: &str, typing: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = plain(text, self.rows, false);
        self.apply_edit(range, &text, typing, window, cx);
    }

    fn apply_edit(&mut self, range: Range<usize>, text: &str, typing: bool, window: &mut Window, cx: &mut Context<Self>) {
        let composition = self.composition.take();
        let join = typing && composition.is_none() && range.is_empty() && range.start == self.cursor();
        // (an input method's text stands where the selection was when it began)
        self.replaced = Some(match &composition {
            Some(c) => c.before.text[c.before.range()].to_owned().into(),
            None => self.value.text[clip(&self.value.text, range.clone())].to_owned().into(),
        });
        let before = composition.map_or_else(|| self.value.clone(), |c| c.before);
        self.value.replace(range, text);
        self.commit(before, join, window, cx);
    }

    pub(super) fn history(&mut self, redo: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.unmark_text(window, cx);
        let (from, to) = if redo { (&mut self.redo, &mut self.undo) } else { (&mut self.undo, &mut self.redo) };
        if let Some(value) = from.pop() {
            to.push(std::mem::replace(&mut self.value, value));
            self.typing = None;
            self.replaced = None;
            self.changed(window, cx);
            cx.emit(InputEvent::Change);
        }
    }

    fn target(&self, range: Option<Range<usize>>) -> Range<usize> {
        target_range(&self.value, self.composition.as_ref(), range)
    }

    fn units(&self, r: Range<usize>) -> Range<usize> {
        self.value.utf16_range(r)
    }
}

impl EntityInputHandler for InputState {
    fn text_for_range(&mut self, range: Range<usize>, adjusted: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        let r = self.value.bytes_range(range);
        *adjusted = Some(self.units(r.clone()));
        Some(self.value.text[r].to_owned())
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.value.utf16_len())
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: self.units(self.selected_range()), reversed: self.is_selection_reversed() })
    }

    fn set_selected_text_range(&mut self, range: Range<usize>, _: &mut Window, cx: &mut Context<Self>) {
        self.set_selected_range(self.value.bytes_range(range), cx);
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.composition.as_ref().map(|c| self.units(c.marked.clone()))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(c) = self.composition.take() {
            self.replaced = Some(c.before.text[c.before.range()].to_owned().into());
            self.commit(c.before, false, window, cx);
        }
    }

    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = item.text().filter(|s| !s.is_empty()) {
            if self.value.extra.is_some() {
                // Match clipboard lines to carets before removing breaks from names.
                let text = list_text(&text);
                self.batch(&text, true, None, window, cx);
            } else {
                let text = plain(&text, self.rows, true);
                self.apply_edit(self.target(None), &text, false, window, cx);
            }
        }
    }

    fn replace_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if range.is_none() && self.value.extra.is_some() {
            self.batch(text, false, None, window, cx);
        } else {
            self.edit(self.target(range), text, text.graphemes(true).take(2).count() == 1, window, cx);
        }
    }

    fn replace_and_mark_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, selection: Option<Range<usize>>, window: &mut Window, cx: &mut Context<Self>) {
        let text = plain(text, self.rows, false);
        if let Some(before) = apply_preedit(&mut self.value, &mut self.composition, range, &text, selection) {
            // An empty preedit (for example after backspacing all Pinyin letters) ends
            // the composition instead of leaving an invisible mark behind.
            if before.text != self.value.text {
                self.replaced = Some(before.text[before.range()].to_owned().into());
            }
            self.commit(before, false, window, cx);
        } else {
            self.tell_composing(cx);
            self.changed(window, cx);
        }
    }

    fn bounds_for_range(&mut self, range: Range<usize>, element_bounds: Bounds<Pixels>, window: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        if let Some(layout) = &self.layout {
            return Some(layout.bounds(self.value.bytes_range(range)));
        }
        // Clear the cached target so the next paint replaces these approximate bounds with exact layout bounds.
        self.ime_target = None;
        fallback_bounds(element_bounds, input::LINE.to_pixels(window.rem_size()), self.rows.is_some(), window.is_layout_rtl())
    }

    fn selection_bounds_for_range(&mut self, range: Range<usize>, _: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Vec<Bounds<Pixels>> {
        let mut bands = Vec::new();
        if let Some(layout) = &self.layout {
            layout.bands(self.value.bytes_range(range), |b| bands.push(b));
        }
        bands
    }

    fn character_index_for_point(&mut self, at: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.value.utf16_at(self.layout.as_ref()?.hit(at)))
    }

    fn text_input_configuration(&mut self, _: &mut Window, _: &mut Context<Self>) -> gpui::TextInputConfiguration {
        use gpui::TextInputAction::*;
        gpui::TextInputConfiguration {
            input_action: if matches!(self.rows, Some(Rows::List { .. })) { Enter } else { Done },
            autocorrect: false, suggestions: false, ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_windows_lines_remain_separate_words() {
        assert_eq!(plain("a\r\nb\tc\nd", None, true), "a bc d");
        assert_eq!(plain("a\r\nb\tc\nd", None, false), "abcd");
        assert_eq!(plain("a\r\nb\tc\nd", Some(Rows::List { min: 2, max: 8 }), true), "a\nb\tc\nd");
    }

    #[test]
    fn wrapped_names_keep_the_caret_before_the_extension_after_paste() {
        let rows = Some(Rows::Name { max: 3 });
        let mut v = Value { text: "old.txt".into(), ..Default::default() };
        v.replace(0..3, &plain("a\r\n猫\n", rows, true));
        assert_eq!(v.text.as_str(), "a猫.txt");
        assert_eq!(v.range(), 4..4);
        assert_eq!(plain("a\rb\nc", rows, false), "abc");
        assert!(matches!(plain("file.txt", rows, true), Cow::Borrowed(_)));
    }

    #[test]
    fn platform_offsets_never_cut_through_a_surrogate_or_scalar() {
        let s = "a😀ب";
        assert_eq!(bytes(s, 2..2), 1..1);
        assert_eq!(bytes(s, 2..4), 1..7);
        assert_eq!(bytes(s, 1..2), 1..5);
        assert_eq!(bytes(s, 3..99), 5..7);
        for i in [0, 1, 5, 7] { assert_eq!(bytes(s, utf16(s, i)..utf16(s, i)), i..i); }
    }

    #[test]
    fn the_kept_utf16_length_follows_every_text_change() {
        let mut v = Value { text: "a😀b".into(), ..Default::default() };
        assert_eq!((v.utf16_len(), v.is_ascii(), v.utf16_at(5), v.bytes_range(4..4)), (4, false, 3, 6..6));
        v.replace(0..6, "hello");
        assert_eq!((v.utf16_len(), v.is_ascii(), v.utf16_at(99), v.bytes_range(99..99)), (5, true, 5, 5..5));
        v.set_text("猫".into());
        assert_eq!((v.utf16_len(), v.is_ascii()), (1, false));
    }

    #[test]
    fn preedit_offsets_are_relative_to_the_mark_and_commit_replaces_only_that_mark() {
        let mut v = Value { text: "猫.txt".into(), ..Default::default() };
        let mark = v.preedit(3..3, "😀a", Some(2..3));
        assert_eq!(mark, 3..8);
        assert_eq!(v.range(), 7..8);
        let mark = v.preedit(mark, "に", None);
        assert_eq!(v.range(), 6..6);
        v.replace(mark, "日");
        assert_eq!(v.text.as_str(), "猫日.txt");
    }

    #[test]
    fn a_search_box_hears_of_whole_korean_syllables_only() {
        assert!(tells("티", false));
        assert!(tells("러스티", false), "Some input methods compose a whole word");
        assert!(!tells("ㅌ", false), "A single letter is no syllable yet");
        assert!(!tells("zhang", false), "Pinyin before the characters are chosen");
        assert!(!tells("ち", false), "Kana before the word is chosen");
        assert!(tells("", true), "The syllable a search box has was deleted");
        assert!(!tells("", false));
    }

    #[test]
    fn deleting_part_of_a_searched_korean_syllable_searches_for_the_text_before_it() {
        let mut v = Value { text: "러스.txt".into(), anchor: 6, head: 6, extra: None, ..Default::default() };
        let mut composition = None;
        assert!(apply_preedit(&mut v, &mut composition, None, "티", None).is_none());
        let marked = composition.as_ref().unwrap().marked.clone();
        assert_eq!(without_letter(&v.text, &marked).as_str(), "러스티.txt", "A whole syllable is searched for");

        assert!(apply_preedit(&mut v, &mut composition, None, "ㅌ", None).is_none());
        let marked = composition.as_ref().unwrap().marked.clone();
        assert_eq!(v.text.as_str(), "러스ㅌ.txt", "The box still shows the letter");
        assert!(tells(&v.text[marked.clone()], true), "The search box hears that the syllable is gone");
        assert_eq!(without_letter(&v.text, &marked).as_str(), "러스.txt", "The search leaves the letter out");
        assert_eq!(without_letter(&"러스ㅌ".into(), &(0..9)).as_str(), "러스", "Some input methods compose a whole word");
    }

    #[test]
    fn replacing_reversed_selection_preserves_the_original_for_undo() {
        let mut v = Value { text: "a😀b".into(), ..Value::default() };
        v.select(2..4, true);
        assert_eq!((v.anchor, v.head), (5, 1));
        let original = v.clone();
        v.replace(v.range(), "文");
        assert_eq!(v.text.as_str(), "a文b");
        assert_eq!(v.range(), 4..4);
        assert_eq!(original.range(), 1..5);
    }

    #[test]
    fn clearing_preedit_ends_composition_and_inserts_at_the_moved_caret() {
        let mut v = Value { text: "hello.txt".into(), anchor: 5, head: 5, extra: None, ..Default::default() };
        let mut composition = None;
        assert!(apply_preedit(&mut v, &mut composition, None, "a", None).is_none());
        assert_eq!(v.text.as_str(), "helloa.txt");
        assert!(composition.is_some());

        let before = apply_preedit(&mut v, &mut composition, None, "", None)
            .expect("An empty preedit ends the composition");
        assert_eq!(before.text.as_str(), "hello.txt");
        assert_eq!(v.text.as_str(), "hello.txt");
        assert!(composition.is_none());

        v.select(0..0, false);
        let target = target_range(&v, composition.as_ref(), None);
        assert_eq!(target, 0..0);
        v.replace(target, "X");
        assert_eq!(v.text.as_str(), "Xhello.txt");
    }

    #[test]
    fn clearing_preedit_over_a_selection_returns_the_original_text_for_undo() {
        let mut v = Value { text: "hello.txt".into(), anchor: 0, head: 5, extra: None, ..Default::default() };
        let mut composition = None;
        assert!(apply_preedit(&mut v, &mut composition, None, "a", None).is_none());
        assert_eq!(v.text.as_str(), "a.txt");

        let before = apply_preedit(&mut v, &mut composition, None, "", None)
            .expect("An empty preedit ends the composition");
        assert!(composition.is_none());
        assert_eq!(v.text.as_str(), ".txt");
        assert_eq!(before.text.as_str(), "hello.txt");
        assert_eq!(before.range(), 0..5);
    }

    #[test]
    fn filtered_empty_preedit_also_ends_composition() {
        let mut v = Value { text: "hello".into(), anchor: 5, head: 5, extra: None, ..Default::default() };
        let mut composition = None;
        assert!(apply_preedit(&mut v, &mut composition, None, "ni", None).is_none());
        let filtered = plain("\r\n", None, false);
        assert!(apply_preedit(&mut v, &mut composition, None, &filtered, None).is_some());
        assert!(composition.is_none());
        assert_eq!(v.text.as_str(), "hello");
    }

    #[test]
    fn ime_bounds_fall_back_to_element_bounds_before_layout_is_ready() {
        use gpui::px;
        let single = Bounds::new(point(px(120.), px(40.)), size(px(200.), px(20.)));
        assert_eq!(
            fallback_bounds(single, px(20.), false, false),
            Some(Bounds::new(point(px(120.), px(40.)), size(BORDER, px(20.)))),
            "Single-line LTR fallback starts at the element's left edge",
        );
        assert_eq!(
            fallback_bounds(single, px(20.), false, true),
            Some(Bounds::new(point(px(319.), px(40.)), size(BORDER, px(20.)))),
            "Single-line RTL fallback starts inside the element's right edge",
        );
        let multi = Bounds::new(point(px(50.), px(80.)), size(px(240.), px(160.)));
        assert_eq!(
            fallback_bounds(multi, px(20.), true, false),
            Some(Bounds::new(point(px(50.), px(80.)), size(BORDER, px(20.)))),
            "Multiline fallback stays on the first line instead of the box's middle",
        );
        assert_eq!(
            fallback_bounds(Bounds::default(), px(20.), false, false),
            None,
            "An empty element box does not report (0, 0) to the input method",
        );
        assert_eq!(
            fallback_bounds(Bounds::new(point(px(10.), px(20.)), size(px(f32::NAN), px(20.))), px(20.), false, false),
            None,
            "A non-finite element size does not report bogus coordinates",
        );
    }
}
