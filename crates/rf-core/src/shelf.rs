//! The shelf: a staging list of items collected from different folders, to copy/move/delete
//! them together later (Files' "Shelf pane"). Ordered, unique (case-insensitive on Windows).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone)]
pub struct Shelf {
    items: Vec<PathBuf>,
    /// Each item's [`key`], in the same order, made once when the item is added: comparing
    /// against the shelf never remakes the key of everything already on it.
    keys: Vec<String>,
    /// The same keys as a set, so asking whether a path is on the shelf is a lookup, not a scan.
    key_set: HashSet<String>,
    /// The marked rows (as [`key`]s), and the one a Shift+click counts from.
    selected: HashSet<String>,
    anchor: Option<String>,
}

/// What a click on a row marks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    Only,
    /// Ctrl: this row changes, the others stay as they are.
    Toggle,
    /// Shift: every row from the last one clicked to this one.
    Range,
}

/// The key the rest of the app compares paths by. On a Linux disk "README" and "readme" are two files (#8588).
fn key(p: &Path) -> String {
    crate::navtree::norm(p)
}

impl Shelf {
    pub fn items(&self) -> &[PathBuf] {
        &self.items
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    pub fn len(&self) -> usize {
        self.items.len()
    }
    pub fn contains(&self, p: &Path) -> bool {
        self.key_set.contains(&key(p))
    }
    /// Adds paths not already on the shelf; returns how many were added.
    pub fn add(&mut self, paths: impl IntoIterator<Item = PathBuf>) -> usize {
        let paths: Vec<PathBuf> = paths.into_iter().collect();
        // (a few paths: comparing their keys with the stored ones is cheaper than hashing the shelf)
        if paths.len() <= 16 {
            let before = self.items.len();
            for p in paths {
                let k = key(&p);
                if self.key_set.insert(k.clone()) {
                    self.items.push(p);
                    self.keys.push(k);
                }
            }
            return self.items.len() - before;
        }
        let mut fresh: Vec<(PathBuf, String)> = Vec::new();
        for p in paths {
            let k = key(&p);
            if self.key_set.insert(k.clone()) {
                fresh.push((p, k));
            }
        }
        let count = fresh.len();
        for (p, k) in fresh {
            self.items.push(p);
            self.keys.push(k);
        }
        count
    }
    pub fn remove(&mut self, p: &Path) {
        let k = key(p);
        let items = std::mem::take(&mut self.items);
        let keys = std::mem::take(&mut self.keys);
        for (i, ik) in items.into_iter().zip(keys) {
            if ik != k {
                self.items.push(i);
                self.keys.push(ik);
            }
        }
        self.key_set.remove(&k);
        self.selected.remove(&k);
    }
    pub fn clear(&mut self) {
        self.items.clear();
        self.keys.clear();
        self.key_set.clear();
        self.deselect();
    }
    pub fn is_selected(&self, p: &Path) -> bool {
        self.selected.contains(&key(p))
    }
    pub fn selected_len(&self) -> usize {
        self.selected.len()
    }
    pub fn deselect(&mut self) {
        self.selected.clear();
        self.anchor = None;
    }
    pub fn select(&mut self, p: &Path, pick: Pick) {
        let k = key(p);
        let at = |k: &str| self.keys.iter().position(|i| i == k);
        let Some(to) = at(&k) else { return };
        match pick {
            Pick::Only => self.selected = HashSet::from([k.clone()]),
            Pick::Toggle => {
                if !self.selected.remove(&k) {
                    self.selected.insert(k.clone());
                }
            }
            Pick::Range => {
                // (the anchor stays, so the next Shift+click counts from the same row)
                let from = self.anchor.as_deref().and_then(at).unwrap_or(to);
                self.selected = self.keys[from.min(to)..=from.max(to)].iter().cloned().collect();
                if self.anchor.is_some() {
                    return;
                }
            }
        }
        self.anchor = Some(k);
    }
    /// What a drag of the row `grabbed` takes along: every marked row when it is one of them, else that row alone. The grabbed one
    /// comes first and the ones above it last, as in a drag from the file list.
    pub fn dragged_with(&self, grabbed: &Path) -> Vec<PathBuf> {
        if !self.is_selected(grabbed) {
            return vec![grabbed.to_path_buf()];
        }
        let mut out: Vec<PathBuf> = self.items.iter().zip(&self.keys).filter(|(_, k)| self.selected.contains(*k)).map(|(i, _)| i.clone()).collect();
        let k = key(grabbed);
        if let Some(at) = self.keys.iter().position(|i| *i == k) {
            // (the grabbed row's place among the marked rows, not among all of them)
            let marked_before = self.keys[..at].iter().filter(|i| self.selected.contains(*i)).count();
            out.rotate_left(marked_before);
        }
        out
    }
    /// After a move: replaces moved items with their new locations.
    pub fn relocate(&mut self, from: &Path, to: &Path) {
        let k = key(from);
        let mut to_key: Option<String> = None;
        for (i, ik) in self.items.iter_mut().zip(&mut self.keys) {
            if *ik == k {
                *i = to.to_path_buf();
                *ik = to_key.get_or_insert_with(|| key(to)).clone();
            }
        }
        if let Some(tk) = to_key {
            self.key_set.remove(&k);
            self.key_set.insert(tk);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unique_ordered() {
        let mut s = Shelf::default();
        assert_eq!(s.add([PathBuf::from(r"C:\a.txt"), PathBuf::from(r"C:\B")]), 2);
        assert_eq!(s.add([PathBuf::from(r"c:\A.TXT"), PathBuf::from(r"C:\c")]), 1);
        assert_eq!(s.items(), &[PathBuf::from(r"C:\a.txt"), PathBuf::from(r"C:\B"), PathBuf::from(r"C:\c")]);
        s.remove(Path::new(r"c:\b"));
        assert_eq!(s.len(), 2);
        s.relocate(Path::new(r"C:\c"), Path::new(r"D:\c"));
        assert!(s.contains(Path::new(r"d:\C")));
    }

    #[test]
    fn keys_stay_with_their_items() {
        let mut s = Shelf::default();
        assert_eq!(s.add([PathBuf::from(r"C:\a"), PathBuf::from(r"c:\A"), PathBuf::from(r"C:\b")]), 2, "a duplicate inside one batch");
        s.relocate(Path::new(r"C:\a"), Path::new(r"D:\a"));
        assert_eq!(s.add([PathBuf::from(r"d:\A")]), 0, "the moved item is found by its new key");
        s.remove(Path::new(r"C:\B"));
        assert_eq!(s.items(), &[PathBuf::from(r"D:\a")]);
        s.clear();
        assert_eq!(s.add([PathBuf::from(r"D:\a")]), 1, "clearing forgets the keys too");
    }

    fn shelf_of(names: &[&str]) -> Shelf {
        let mut s = Shelf::default();
        s.add(names.iter().map(PathBuf::from));
        s
    }

    fn marked(s: &Shelf) -> Vec<String> {
        s.items().iter().filter(|i| s.is_selected(i)).map(|i| i.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn clicks_mark_rows_as_in_a_file_list() {
        let mut s = shelf_of(&["a", "b", "c", "d"]);
        s.select(Path::new("b"), Pick::Only);
        s.select(Path::new("D"), Pick::Toggle);
        assert_eq!(marked(&s), ["b", "d"]);
        s.select(Path::new("b"), Pick::Range);
        assert_eq!(marked(&s), ["b", "c", "d"]);
        s.select(Path::new("a"), Pick::Range);
        assert_eq!(marked(&s), ["a", "b", "c", "d"], "counted from the same row again");
        s.select(Path::new("c"), Pick::Toggle);
        assert_eq!(marked(&s), ["a", "b", "d"]);
        s.select(Path::new("not there"), Pick::Only);
        assert_eq!(marked(&s), ["a", "b", "d"]);
        s.deselect();
        s.select(Path::new("c"), Pick::Range);
        assert_eq!(marked(&s), ["c"], "nothing to count from: the row itself");
    }

    /// #8588: only the first of the two went on the shelf, so the second was missing from what was copied.
    #[cfg(target_os = "linux")]
    #[test]
    fn names_that_differ_in_letter_case_are_two_items_on_linux() {
        let (upper, lower) = (Path::new("/home/ana/README"), Path::new("/home/ana/readme"));
        let mut s = Shelf::default();
        assert_eq!(s.add([upper.to_path_buf(), lower.to_path_buf(), upper.to_path_buf()]), 2);
        s.select(lower, Pick::Only);
        assert_eq!(s.dragged_with(lower), [lower]);
        s.remove(lower);
        assert_eq!(s.items(), [upper]);
    }

    #[test]
    fn a_drag_takes_the_marked_rows_with_the_grabbed_one_first() {
        let mut s = shelf_of(&["a", "b", "c", "d"]);
        s.select(Path::new("a"), Pick::Only);
        s.select(Path::new("c"), Pick::Toggle);
        s.select(Path::new("d"), Pick::Toggle);
        assert_eq!(s.dragged_with(Path::new("c")), ["c", "d", "a"].map(PathBuf::from));
        assert_eq!(s.dragged_with(Path::new("b")), [PathBuf::from("b")], "a row that is not marked goes alone");
    }

    #[test]
    fn a_row_that_left_is_not_marked_when_it_comes_back() {
        let mut s = shelf_of(&["a", "b"]);
        s.select(Path::new("a"), Pick::Only);
        s.remove(Path::new("A"));
        s.add([PathBuf::from("a")]);
        assert_eq!(s.selected_len(), 0);
        s.select(Path::new("b"), Pick::Only);
        s.clear();
        assert_eq!(s.selected_len(), 0);
    }
}
