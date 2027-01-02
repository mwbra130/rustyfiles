//! The history itself: a bounded list in memory, pinned entries first, newest first. Pure, so every
//! rule (limits, de-duplication, eviction) is tested without a window.

use std::collections::VecDeque;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_entries: usize,
    pub max_total_bytes: usize,
    pub max_text_bytes: usize,
    pub max_image_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        // (a picture may take half of the room at most: one screenshot must not push everything else out. Windows' own history
        // keeps no item over 4 MB either.)
        Limits { max_entries: 50, max_total_bytes: 8 << 20, max_text_bytes: 1 << 20, max_image_bytes: 4 << 20 }
    }
}

/// What one entry holds. `move_` is the "cut" drop effect of a file copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kept {
    Text(String),
    Files { paths: Vec<PathBuf>, move_: bool },
    Image { png_or_dib: Vec<u8>, is_png: bool },
}

impl Kept {
    /// Bytes this entry costs against the limits.
    pub fn size(&self) -> usize {
        match self {
            Kept::Text(s) => s.len(),
            Kept::Files { paths, .. } => paths.iter().map(|p| p.as_os_str().len()).sum(),
            Kept::Image { png_or_dib, .. } => png_or_dib.len(),
        }
    }

    fn is_empty(&self) -> bool {
        match self {
            Kept::Text(s) => s.trim().is_empty(),
            Kept::Files { paths, .. } => paths.is_empty(),
            Kept::Image { png_or_dib, .. } => png_or_dib.is_empty(),
        }
    }

    /// Same content (the `move_` flag and the image's container do not make a different entry
    /// for files; two copies of the same bytes are one picture).
    fn same_content(&self, other: &Kept) -> bool {
        match (self, other) {
            (Kept::Text(a), Kept::Text(b)) => a == b,
            (Kept::Files { paths: a, .. }, Kept::Files { paths: b, .. }) => a == b,
            (Kept::Image { png_or_dib: a, .. }, Kept::Image { png_or_dib: b, .. }) => a == b,
            _ => false,
        }
    }

    /// Overwrites the bytes with zeros (used when an entry is dropped).
    fn wipe(&mut self) {
        match self {
            Kept::Text(s) => {
                // Take the buffer out of the String and zero it before it is freed.
                let mut b = std::mem::take(s).into_bytes();
                b.fill(0);
            }
            Kept::Files { paths, .. } => paths.clear(),
            Kept::Image { png_or_dib, .. } => png_or_dib.fill(0),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub id: u64,
    pub kept: Kept,
    pub pinned: bool,
    pub at_ms: u64,
}

pub struct Store {
    /// Stored newest first (index 0 = newest). `entries()` lists pinned ones before the rest.
    list: VecDeque<Entry>,
    next_id: u64,
    limits: Limits,
    total: usize,
    pins_revision: u64,
}

impl Store {
    pub fn new(limits: Limits) -> Store {
        Store { list: VecDeque::new(), next_id: 1, limits, total: 0, pins_revision: 0 }
    }

    /// Changes whenever the pinned entries do (which they are, their order, how they paste): the file that holds them is behind then.
    pub fn pins_revision(&self) -> u64 {
        self.pins_revision
    }

    /// Puts saved pinned entries (newest first) into a new store, under the same limits as a copy.
    pub fn restore_pinned(&mut self, saved: Vec<(Kept, u64)>) {
        for (kept, at_ms) in saved {
            if self.list.len() >= self.limits.max_entries {
                break; // full: nothing later can be kept either
            }
            let size = kept.size();
            if kept.is_empty() || size > self.item_cap(&kept) || self.list.len() >= self.limits.max_entries
                || self.total + size > self.limits.max_total_bytes || self.list.iter().any(|e| e.kept.same_content(&kept)) {
                continue;
            }
            self.list.push_back(Entry { id: self.next_id, kept, pinned: true, at_ms });
            self.next_id += 1;
            self.total += size;
        }
    }

    fn item_cap(&self, kept: &Kept) -> usize {
        match kept {
            Kept::Text(_) => self.limits.max_text_bytes,
            Kept::Image { .. } => self.limits.max_image_bytes,
            Kept::Files { .. } => self.limits.max_total_bytes,
        }
    }

    /// Adds an entry. `None`: empty, or over its per-item cap, or it cannot fit because only pinned
    /// entries are left. The same content as an existing entry moves that one to the top (it keeps
    /// its pin, and takes the newest copy's paste effect) and returns its id.
    pub fn add(&mut self, kept: Kept, now_ms: u64) -> Option<u64> {
        if kept.is_empty() || kept.size() > self.item_cap(&kept) {
            return None;
        }
        if let Some(pos) = self.list.iter().position(|e| e.kept.same_content(&kept)) {
            let mut e = self.list.remove(pos).unwrap();
            e.at_ms = now_ms;
            // The newest copy decides how the entry pastes: the same files cut and then copied
            // (or the other way round) stay one entry, but pasting it must do what was last
            // asked, not what was first asked. The replaced copy is zeroed like any dropped one.
            let mut old = std::mem::replace(&mut e.kept, kept);
            old.wipe();
            let id = e.id;
            self.pins_revision += e.pinned as u64;
            self.list.push_front(e);
            return Some(id);
        }
        let size = kept.size();
        // Can it fit at all once every unpinned entry is gone? If not, nothing is evicted for it.
        let (pinned, pinned_bytes) = self.list.iter().filter(|e| e.pinned).fold((0usize, 0usize), |(n, b), e| (n + 1, b + e.kept.size()));
        if pinned + 1 > self.limits.max_entries || pinned_bytes + size > self.limits.max_total_bytes {
            let mut kept = kept;
            kept.wipe();
            return None;
        }
        // Evict oldest unpinned first until the new one fits.
        while self.list.len() + 1 > self.limits.max_entries || self.total + size > self.limits.max_total_bytes {
            match self.list.iter().rposition(|e| !e.pinned) {
                Some(i) => {
                    let mut gone = self.list.remove(i).unwrap();
                    self.total -= gone.kept.size();
                    gone.kept.wipe();
                }
                None => return None,
            }
        }
        let id = self.next_id;
        self.next_id += 1;
        self.total += size;
        self.list.push_front(Entry { id, kept, pinned: false, at_ms: now_ms });
        Some(id)
    }

    pub fn remove(&mut self, id: u64) -> bool {
        match self.list.iter().position(|e| e.id == id) {
            Some(i) => {
                let mut gone = self.list.remove(i).unwrap();
                self.total -= gone.kept.size();
                self.pins_revision += gone.pinned as u64;
                gone.kept.wipe();
                true
            }
            None => false,
        }
    }

    /// Flips the pin; returns the new state (false also when the id is unknown).
    pub fn toggle_pin(&mut self, id: u64) -> bool {
        match self.list.iter_mut().find(|e| e.id == id) {
            Some(e) => {
                e.pinned = !e.pinned;
                self.pins_revision += 1;
                e.pinned
            }
            None => false,
        }
    }

    pub fn clear(&mut self, keep_pinned: bool) {
        let mut rest = VecDeque::new();
        for mut e in self.list.drain(..) {
            if keep_pinned && e.pinned {
                rest.push_back(e);
            } else {
                self.pins_revision += e.pinned as u64;
                e.kept.wipe();
            }
        }
        self.total = rest.iter().map(|e| e.kept.size()).sum();
        self.list = rest;
    }

    /// Pinned first, then the rest; each group newest first.
    pub fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.list.iter().filter(|e| e.pinned).chain(self.list.iter().filter(|e| !e.pinned))
    }

    pub fn get(&self, id: u64) -> Option<&Entry> {
        self.list.iter().find(|e| e.id == id)
    }

    pub fn bytes(&self) -> usize {
        self.total
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Kept {
        Kept::Text(s.to_string())
    }
    fn texts(s: &Store) -> Vec<String> {
        s.entries().map(|e| match &e.kept { Kept::Text(x) => x.clone(), _ => "?".into() }).collect()
    }
    fn small(max_entries: usize, max_total: usize) -> Store {
        Store::new(Limits { max_entries, max_total_bytes: max_total, max_text_bytes: 100, max_image_bytes: 100 })
    }

    #[test]
    fn newest_first_pinned_first() {
        let mut s = Store::new(Limits::default());
        let a = s.add(t("a"), 1).unwrap();
        s.add(t("b"), 2);
        s.add(t("c"), 3);
        assert_eq!(texts(&s), ["c", "b", "a"]);
        s.toggle_pin(a);
        assert_eq!(texts(&s), ["a", "c", "b"]);
    }

    #[test]
    fn same_text_moves_to_top_not_twice() {
        let mut s = Store::new(Limits::default());
        let a = s.add(t("a"), 1).unwrap();
        s.add(t("b"), 2);
        assert_eq!(s.add(t("a"), 3), Some(a));
        assert_eq!(texts(&s), ["a", "b"]);
        assert_eq!(s.len(), 2);
        assert_eq!(s.bytes(), 2);
    }

    #[test]
    fn limit_of_entries_drops_oldest_unpinned() {
        let mut s = small(3, 1000);
        let a = s.add(t("a"), 1).unwrap();
        s.add(t("b"), 2);
        s.add(t("c"), 3);
        s.toggle_pin(a);
        s.add(t("d"), 4);
        // "b" was the oldest unpinned
        assert_eq!(texts(&s), ["a", "d", "c"]);
    }

    #[test]
    fn limit_of_bytes_drops_oldest_unpinned() {
        let mut s = small(50, 10);
        s.add(t("aaaa"), 1);
        s.add(t("bbbb"), 2);
        s.add(t("cccc"), 3);
        assert_eq!(texts(&s), ["cccc", "bbbb"]);
        assert_eq!(s.bytes(), 8);
    }

    #[test]
    fn pinned_survive_limits_and_clear_unpinned() {
        let mut s = small(2, 1000);
        let a = s.add(t("a"), 1).unwrap();
        let b = s.add(t("b"), 2).unwrap();
        s.toggle_pin(a);
        s.toggle_pin(b);
        // only pinned remain: nothing can be evicted, so the add is refused
        assert_eq!(s.add(t("c"), 3), None);
        assert_eq!(texts(&s), ["b", "a"]);
        let mut s2 = small(5, 1000);
        let x = s2.add(t("x"), 1).unwrap();
        s2.add(t("y"), 2);
        s2.toggle_pin(x);
        s2.clear(true);
        assert_eq!(texts(&s2), ["x"]);
        assert_eq!(s2.bytes(), 1);
    }

    #[test]
    fn only_a_change_of_the_pinned_entries_asks_for_a_save() {
        let mut s = small(3, 1000);
        let a = s.add(t("a"), 1).unwrap();
        let b = s.add(t("b"), 2).unwrap();
        s.remove(b);
        s.clear(true);
        assert_eq!(s.pins_revision(), 0, "nothing was pinned yet");
        let a = s.add(t("a"), 3).unwrap_or(a);
        let mut last = s.pins_revision();
        let mut changed = |s: &Store| std::mem::replace(&mut last, s.pins_revision()) != s.pins_revision();
        s.toggle_pin(a);
        assert!(changed(&s));
        for i in 0..5 { s.add(t(&format!("copy {i}")), 4); }
        s.clear(true);
        assert!(!changed(&s), "ordinary copies come and go");
        s.add(t("a"), 5);
        assert!(changed(&s), "copied again: its place and how it pastes are new");
        s.remove(a);
        assert!(changed(&s));
    }

    #[test]
    fn restored_pins_keep_to_the_limits() {
        let mut s = small(2, 10);
        s.restore_pinned(vec![(t("aaaa"), 3), (t("too long for it"), 2), (t("aaaa"), 2), (t("bb"), 1), (t("c"), 0)]);
        assert_eq!(texts(&s), ["aaaa", "bb"]);
        assert_eq!(s.bytes(), 6);
        assert!(s.entries().all(|e| e.pinned));
        assert_eq!(s.pins_revision(), 0, "what was just read needs no save");
    }

    #[test]
    fn an_item_that_cannot_fit_evicts_nothing() {
        // room for 10 bytes; 8 of them pinned: a 5-byte text cannot fit whatever is evicted, so the unpinned entry stays
        let mut s = small(10, 10);
        let p = s.add(t("12345678"), 1).unwrap();
        s.toggle_pin(p);
        s.add(t("ab"), 2);
        assert_eq!(s.add(t("vwxyz"), 3), None);
        assert_eq!(texts(&s), ["12345678", "ab"]);
        assert_eq!(s.bytes(), 10);
        // one that does fit once the unpinned entry is gone takes its place
        assert!(s.add(t("cd"), 4).is_some());
        assert_eq!(texts(&s), ["12345678", "cd"]);
        // the same with the number of entries: two places, both pinned
        let mut s = small(2, 100);
        for (i, x) in ["a", "b"].into_iter().enumerate() {
            let id = s.add(t(x), i as u64).unwrap();
            s.toggle_pin(id);
        }
        assert_eq!(s.add(t("c"), 9), None);
        assert_eq!(s.len(), 2);
    }

    #[test]
    fn a_picture_takes_half_the_room_at_most() {
        let l = Limits::default();
        assert!(l.max_image_bytes * 2 <= l.max_total_bytes, "one screenshot must not push every other entry out");
    }

    #[test]
    fn item_over_cap_is_refused() {
        let mut s = small(5, 1000);
        assert_eq!(s.add(t(&"x".repeat(101)), 1), None);
        assert_eq!(s.add(Kept::Image { png_or_dib: vec![1; 101], is_png: true }, 1), None);
        assert!(s.is_empty());
    }

    #[test]
    fn empty_text_is_refused() {
        let mut s = Store::new(Limits::default());
        assert_eq!(s.add(t(""), 1), None);
        assert_eq!(s.add(t("  \r\n\t"), 1), None);
        assert_eq!(s.add(Kept::Files { paths: vec![], move_: false }, 1), None);
    }

    #[test]
    fn remove_and_clear_zero_the_byte_count() {
        let mut s = Store::new(Limits::default());
        let a = s.add(t("hello"), 1).unwrap();
        s.add(t("world"), 2);
        assert_eq!(s.bytes(), 10);
        assert!(s.remove(a));
        assert!(!s.remove(a));
        assert_eq!(s.bytes(), 5);
        s.clear(false);
        assert_eq!(s.bytes(), 0);
        assert!(s.is_empty());
    }

    #[test]
    fn files_dedup_by_path_list() {
        let mut s = Store::new(Limits::default());
        let f = |m| Kept::Files { paths: vec![PathBuf::from("C:\\a.txt"), PathBuf::from("C:\\b.txt")], move_: m };
        let id = s.add(f(false), 1).unwrap();
        assert_eq!(s.add(f(true), 2), Some(id));
        assert_eq!(s.len(), 1);
        // one entry, but it pastes the way the files were last taken: cut last, so a move;
        // copied again after that, so a copy (keeping the first flag would move files the
        // user had just copied)
        assert!(matches!(s.get(id).map(|e| &e.kept), Some(Kept::Files { move_: true, .. })));
        assert_eq!(s.add(f(false), 3), Some(id));
        assert!(matches!(s.get(id).map(|e| &e.kept), Some(Kept::Files { move_: false, .. })));
        assert_eq!(s.len(), 1);
        let other = Kept::Files { paths: vec![PathBuf::from("C:\\a.txt")], move_: false };
        assert_ne!(s.add(other, 4), Some(id));
        assert_eq!(s.len(), 2);
    }

    #[test]
    fn bytes_counts_images_and_text() {
        let mut s = Store::new(Limits::default());
        s.add(t("abc"), 1);
        s.add(Kept::Image { png_or_dib: vec![7; 40], is_png: false }, 2);
        assert_eq!(s.bytes(), 43);
        assert_eq!(s.get(1).map(|e| e.kept.size()), Some(3));
    }
}
