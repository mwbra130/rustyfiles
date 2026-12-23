//! A result and the keystrokes waiting for it belong to one edit in one opening.

use rf_win::winkey::ClipKey;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Default)]
pub(super) struct Query {
    pub text: String,
    pub accent: Option<char>,
    pub revision: u64,
    pub running: bool,
    pub waiting: Vec<ClipKey>,
}

impl Query {
    pub fn append(&mut self, text: &str) {
        if let Some(accent) = self.accent.take() {
            self.text.push_str(&rf_core::emoji::compose(accent, text));
        } else {
            self.text.push_str(text);
        }
    }

    pub fn backspace(&mut self) -> bool {
        if self.accent.take().is_some() {
            return false;
        }
        let Some((at, _)) = self.text.grapheme_indices(true).next_back() else { return false };
        self.text.truncate(at);
        true
    }

    pub fn edited(&mut self) {
        self.revision += 1;
        self.waiting.clear();
    }

    pub fn accepts(&self, revision: u64) -> bool {
        self.revision == revision && !self.text.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_enter_and_an_old_scan_cannot_choose_after_an_edit() {
        let mut q = Query::default();
        q.append("he");
        q.edited();
        let first = q.revision;
        q.waiting.push(ClipKey::Enter);
        q.append("a");
        q.edited();
        assert!(!q.accepts(first));
        assert!(q.waiting.is_empty());
        assert!(q.accepts(q.revision));
    }

    #[test]
    fn backspace_cancels_a_dead_key_then_removes_a_whole_grapheme() {
        let mut q = Query::default();
        q.append("ae\u{301}");
        q.accent = Some('^');
        assert!(!q.backspace());
        assert!(q.backspace());
        assert_eq!(q.text, "a");
        q.accent = Some('´');
        q.append("e");
        assert_eq!(q.text, "aé");
    }
}
