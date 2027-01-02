//! Extra carets belong to a multiline edit. A plain field only ever visits
//! its active selection and has no list to allocate or maintain.

use super::{InputState, Rows, Value, keys::step, state::plain};
use gpui::{Context, Window};
use std::ops::Range;

impl Value {
    pub(super) fn carets(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        std::iter::once((self.anchor, self.head)).chain(self.extra.as_deref().unwrap_or_default().iter().copied())
    }

    fn ranges(&self, delete: Option<(bool, bool)>) -> Vec<(Range<usize>, bool)> {
        let mut spans: Vec<_> = self.carets().enumerate().map(|(i, (mut a, b))| {
            if a == b && let Some((back, word)) = delete {
                a = step(&self.text, b, back, word);
            }
            (a.min(b)..a.max(b), i == 0)
        }).collect();
        spans.sort_unstable_by_key(|(r, _)| (r.start, r.end));
        // Two carets can reach the same word. Delete or replace it once.
        spans.dedup_by(|(next, active), (prev, primary)| {
            if next.start < prev.end || next.start == prev.start {
                prev.end = prev.end.max(next.end);
                *primary |= *active;
                true
            } else { false }
        });
        spans
    }

    pub(super) fn copied(&self) -> String {
        self.ranges(None).into_iter().filter(|(r, _)| !r.is_empty())
            .map(|(r, _)| &self.text[r]).collect::<Vec<_>>().join("\n")
    }

    fn replace_many(&mut self, text: &str, paste: bool, rows: Option<Rows>, delete: Option<(bool, bool)>) {
        let ranges = self.ranges(delete);
        let distribute = paste && text.split_terminator('\n').count() == ranges.len();
        let insertion = if distribute { std::borrow::Cow::Borrowed(text) } else { plain(text, rows, false) };
        let mut lines = text.split_terminator('\n');
        let mut result = String::with_capacity(self.text.len());
        let mut extra = Vec::with_capacity(ranges.len() - 1);
        let mut from = 0;
        let mut head = 0;
        for (r, active) in ranges {
            result.push_str(&self.text[from..r.start]);
            result.push_str(if distribute { lines.next().unwrap_or_default() } else { &insertion });
            if active {
                head = result.len();
            } else {
                extra.push((result.len(), result.len()));
            }
            from = r.end;
        }
        result.push_str(&self.text[from..]);
        self.set_text(result.into());
        self.head = head;
        self.anchor = head;
        self.set_extra(extra);
    }

    pub(super) fn set_extra(&mut self, mut carets: Vec<(usize, usize)>) {
        carets.sort_unstable();
        carets.dedup();
        carets.retain(|&pair| pair != (self.anchor, self.head));
        self.extra = (!carets.is_empty()).then(|| carets.into_boxed_slice());
    }
}

impl InputState {
    pub(super) fn add_carets(&mut self, at: Option<usize>, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.rows.is_none() || self.composition.is_some() { return; }
        let Some(l) = &self.layout else { return };
        let mut all: Vec<_> = self.value.carets().collect();
        let (visible, upstream) = if let Some(at) = at {
            (at, false)
        } else {
            let key = if up { "up" } else { "down" };
            let mut newest = None;
            // A set of heads once there are enough carets for the scan to matter:
            // checking each new caret against every old one is quadratic.
            let mut seen: Option<std::collections::HashSet<usize>> =
                (all.len() > 32).then(|| all.iter().map(|&(_, b)| b).collect());
            for (_, head) in self.value.carets() {
                let (to, _, upstream) = l.vertical(head, None, key);
                let known = match &mut seen {
                    Some(seen) => !seen.insert(to),
                    None => all.iter().any(|&(_, b)| b == to),
                };
                if head != to && !known {
                    all.push((to, to));
                    newest.get_or_insert((to, upstream));
                }
            }
            let Some(head) = newest else { return };
            head
        };
        self.set_selected_range(visible..visible, cx);
        if upstream && let Some(l) = &mut self.layout { l.set_upstream(Some(visible)); }
        self.value.set_extra(all);
        window.notify_text_selection_changed(&self.focus);
    }

    pub(super) fn batch(&mut self, text: &str, paste: bool, delete: Option<(bool, bool)>, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.value.clone();
        self.value.replace_many(text, paste, self.rows, delete);
        self.replaced = None;
        self.commit(before, false, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_distributes_lines_in_document_order_and_remembers_the_active_row() {
        let mut v = Value { text: "a\nb".into(), head: 3, anchor: 3, ..Default::default() };
        v.set_extra(vec![(1, 1), (1, 1)]);
        v.replace_many("猫\n😀\n", true, Some(Rows::List { min: 2, max: 8 }), None);
        assert_eq!(v.text.as_str(), "a猫\nb😀");
        assert_eq!(v.head, v.text.len());
        v.replace_many("", false, None, Some((true, false)));
        assert_eq!(v.text.as_str(), "a\nb");
        assert_eq!(v.carets().collect::<Vec<_>>(), [(3, 3), (1, 1)]);
    }

    #[test]
    fn wrapped_name_distributes_matching_lines_and_strips_breaks_otherwise() {
        let rows = Some(Rows::Name { max: 3 });
        let mut v = Value { text: "-".into(), ..Default::default() };
        v.set_extra(vec![(1, 1)]);
        v.replace_many("a\nb\n", true, rows, None);
        assert_eq!(v.text.as_str(), "a-b");
        v.replace_many("1\n2\n3", true, rows, None);
        assert_eq!(v.text.as_str(), "a123-b123");
        assert_eq!(v.carets().collect::<Vec<_>>(), [(4, 4), (9, 9)]);
    }

    #[test]
    fn overlapping_ranges_replace_the_same_bytes_once() {
        let mut v = Value { text: "abcde".into(), head: 1, anchor: 4, ..Default::default() };
        v.set_extra(vec![(0, 3)]);
        assert_eq!(v.copied(), "abcd");
        v.replace_many("x", false, None, None);
        assert_eq!(v.text.as_str(), "xe");
        assert!(v.extra.is_none());
    }
}
