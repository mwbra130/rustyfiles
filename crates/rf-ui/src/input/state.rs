use super::*;
use crate::{Theme, tokens::input};
use gpui::{Bounds, ClipboardItem, Context, EntityInputHandler, Point, UTF16Selection, Window};
use std::borrow::Cow;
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

impl Value {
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
        self.text = result.into();
    }
}

impl InputState {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle().tab_stop(true);
        let enter = cx.on_focus(&focus, window, |s, _, cx| {
            s.reset_blink(cx);
            cx.emit(InputEvent::Focus);
            cx.notify();
        });
        let leave = cx.on_blur(&focus, window, |s, window, cx| {
            s.unmark_text(window, cx);
            s.dragging = false;
            s.thumb_grab = None;
            s.typing = None;
            s.blink = None;
            cx.emit(InputEvent::Blur);
            cx.notify();
        });
        let activation = cx.observe_window_activation(window, |s, window, cx| {
            if s.focus.is_focused(window) {
                if window.is_window_active() { s.reset_blink(cx); } else { s.blink = None; }
                cx.notify();
            }
        });
        Self {
            focus, _listeners: [enter, leave, activation], value: Value::default(), placeholder: SharedString::default(),
            rows: None, masked: false, menu_enabled: true, composition: None,
            undo: Vec::new(), redo: Vec::new(), typing: None, layout: None, visual_path: Default::default(), scroll: Point::default(),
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
        self.value.text = self.normalized(text.into());
        self
    }

    fn normalized(&self, text: SharedString) -> SharedString {
        match plain(&text, self.rows, false) {
            Cow::Borrowed(_) => text,
            Cow::Owned(s) => s.into(),
        }
    }

    pub fn value(&self) -> SharedString { self.value.text.clone() }
    pub fn selected_range(&self) -> Range<usize> { self.value.range() }
    pub fn cursor(&self) -> usize { self.value.head }
    pub fn is_selection_reversed(&self) -> bool { self.value.head < self.value.anchor }

    // Subscribers use this to restore search text and repair rename isolates.
    // Reporting another user edit here would feed the same change back into them.
    pub fn set_value(&mut self, text: impl Into<SharedString>, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.normalized(text.into());
        let head = if self.rows.is_some() { 0 } else { text.len() };
        self.value = Value { text, anchor: head, head, extra: None };
        self.undo.clear();
        self.redo.clear();
        self.composition = None;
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

    pub(super) fn commit(&mut self, before: Value, typing: bool, window: &mut Window, cx: &mut Context<Self>) {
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
            self.changed(window, cx);
            cx.emit(InputEvent::Change);
        }
    }

    fn target(&self, range: Option<Range<usize>>) -> Range<usize> {
        range.map(|r| bytes(&self.value.text, r))
            .or_else(|| self.composition.as_ref().map(|c| c.marked.clone()))
            .unwrap_or_else(|| self.selected_range())
    }

    fn units(&self, r: Range<usize>) -> Range<usize> {
        utf16(&self.value.text, r.start)..utf16(&self.value.text, r.end)
    }
}

impl EntityInputHandler for InputState {
    fn text_for_range(&mut self, range: Range<usize>, adjusted: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        let r = bytes(&self.value.text, range);
        *adjusted = Some(self.units(r.clone()));
        Some(self.value.text[r].to_owned())
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.value.text.encode_utf16().count())
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: self.units(self.selected_range()), reversed: self.is_selection_reversed() })
    }

    fn set_selected_text_range(&mut self, range: Range<usize>, _: &mut Window, cx: &mut Context<Self>) {
        self.set_selected_range(bytes(&self.value.text, range), cx);
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.composition.as_ref().map(|c| self.units(c.marked.clone()))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(c) = self.composition.take() { self.commit(c.before, false, window, cx); }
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
        let target = self.target(range);
        let before = self.composition.take().map_or_else(|| self.value.clone(), |c| c.before);
        let marked = self.value.preedit(target, &plain(text, self.rows, false), selection);
        self.composition = Some(Composition { before, marked });
        self.changed(window, cx);
    }

    fn bounds_for_range(&mut self, range: Range<usize>, _: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        let r = bytes(&self.value.text, range);
        Some(self.layout.as_ref()?.bounds(r))
    }

    fn selection_bounds_for_range(&mut self, range: Range<usize>, _: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Vec<Bounds<Pixels>> {
        let mut bands = Vec::new();
        if let Some(layout) = &self.layout {
            layout.bands(bytes(&self.value.text, range), |b| bands.push(b));
        }
        bands
    }

    fn character_index_for_point(&mut self, at: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(utf16(&self.value.text, self.layout.as_ref()?.hit(at)))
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
}
