//! File tags (Files' "Tags"): colored labels assigned to paths, persisted as JSON.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TagDef {
    pub id: u32,
    pub name: String,
    /// 0xRRGGBB
    pub color: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Tagged {
    /// The path as it is written (the keys are lower case, except for a Linux disk: see `navtree::norm`).
    #[serde(serialize_with = "path_as_text")]
    pub path: PathBuf,
    pub tags: Vec<u32>,
}

/// Writes a path into a JSON file, also one whose name is not text (Linux, `Entry::real_name`). serde refuses such a path, and with it
/// the whole file: one tagged item would keep every tag from being saved.
pub fn path_as_text<S: serde::Serializer>(path: &Path, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&path.to_string_lossy())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TagStore {
    pub defs: Vec<TagDef>,
    /// Key: the absolute path as `navtree::norm` writes it.
    pub items: BTreeMap<String, Tagged>,
    pub next_id: u32,
    /// Set when `load` could not read an existing file (such as a lock or permission error)
    /// so a later `save` does not overwrite the user's tags with an empty store.
    #[serde(skip)]
    unreadable: bool,
}

impl Default for TagStore {
    fn default() -> Self {
        let defaults = [
            ("Kırmızı", 0xFF453A),
            ("Turuncu", 0xFF9F0A),
            ("Sarı", 0xFFD60A),
            ("Yeşil", 0x30D158),
            ("Mavi", 0x0A84FF),
            ("Mor", 0xBF5AF2),
            ("Gri", 0x8E8E93),
        ];
        Self {
            defs: defaults
                .iter()
                .enumerate()
                .map(|(i, (n, c))| TagDef { id: i as u32 + 1, name: n.to_string(), color: *c })
                .collect(),
            items: BTreeMap::new(),
            next_id: defaults.len() as u32 + 1,
            unreadable: false,
        }
    }
}

/// The key an item is kept under: the path identity the rest of the app compares paths by
/// (lower case, backslashes, no verbatim prefix, no trailing separator), so one file reached by
/// two spellings is one item and a delete takes it off every tag it has (issue 2187).
///
/// A path of a Linux disk keeps its slashes: a backslash can be part of a name there, and `one\two` and `one/two` were one item
/// (issue 9432).
fn key(p: &Path) -> String {
    #[cfg(target_os = "linux")]
    {
        let s = p.to_string_lossy();
        if s.starts_with('/') {
            let keep = s.trim_end_matches('/').len();
            return if keep == 0 { "/".to_string() } else { s[..keep].to_string() };
        }
    }
    crate::navtree::norm(p)
}

/// What stands between the names in the key `k`.
fn separator(k: &str) -> char {
    if cfg!(target_os = "linux") && k.starts_with('/') { '/' } else { '\\' }
}

/// What the keys of everything under `k` begin with.
fn child_prefix(k: &str) -> String {
    let sep = separator(k);
    let mut under = k.to_string();
    if !under.ends_with(sep) {
        under.push(sep);
    }
    under
}

impl TagStore {
    pub fn def(&self, id: u32) -> Option<&TagDef> {
        self.defs.iter().find(|d| d.id == id)
    }

    /// Creates a tag; returns its id.
    pub fn add(&mut self, name: &str, color: u32) -> u32 {
        let mut id = self.next_id.max(self.defs.iter().map(|d| d.id.saturating_add(1)).max().unwrap_or(1));
        if self.defs.iter().any(|d| d.id == id) {
            id = (1..).find(|i| self.defs.iter().all(|d| d.id != *i)).unwrap_or(1);
        }
        self.next_id = id.saturating_add(1);
        self.defs.push(TagDef { id, name: name.trim().to_string(), color });
        id
    }

    pub fn rename(&mut self, id: u32, name: &str) {
        if let Some(d) = self.defs.iter_mut().find(|d| d.id == id) {
            d.name = name.trim().to_string();
        }
    }

    pub fn recolor(&mut self, id: u32, color: u32) {
        if let Some(d) = self.defs.iter_mut().find(|d| d.id == id) {
            d.color = color;
        }
    }

    /// The place tag `id` gets when it is moved one up (`up`) or down in the list. `None`: it stands at that end already, or is gone.
    fn place_beside(&self, id: u32, up: bool) -> Option<(usize, usize)> {
        let at = self.defs.iter().position(|d| d.id == id)?;
        let to = if up { at.checked_sub(1)? } else { at + 1 };
        (to < self.defs.len()).then_some((at, to))
    }

    pub fn can_shift(&self, id: u32, up: bool) -> bool {
        self.place_beside(id, up).is_some()
    }

    /// Moves a tag one place in the list. Its order is the one of the sidebar, of the menus and of sorting by tag.
    pub fn shift(&mut self, id: u32, up: bool) {
        if let Some((at, to)) = self.place_beside(id, up) {
            self.defs.swap(at, to);
        }
    }

    /// Deletes a tag and takes it off every item.
    pub fn remove(&mut self, id: u32) {
        self.defs.retain(|d| d.id != id);
        self.clear_tag(id);
    }

    /// Removes tag `id` from every item that carries it while keeping the tag definition itself.
    /// Returns how many items had `id` removed.
    pub fn clear_tag(&mut self, id: u32) -> usize {
        let mut removed = 0;
        for v in self.items.values_mut() {
            let before = v.tags.len();
            v.tags.retain(|t| *t != id);
            if v.tags.len() != before {
                removed += 1;
            }
        }
        self.items.retain(|_, v| !v.tags.is_empty());
        removed
    }

    pub fn tags_of(&self, p: &Path) -> &[u32] {
        self.items.get(&key(p)).map(|v| v.tags.as_slice()).unwrap_or(&[])
    }

    pub fn has(&self, p: &Path, id: u32) -> bool {
        self.tags_of(p).contains(&id)
    }

    /// Whether at least one path in `paths` carries a tag.
    pub fn any_tagged(&self, paths: &[PathBuf]) -> bool {
        !self.items.is_empty() && paths.iter().any(|p| !self.tags_of(p).is_empty())
    }

    /// Removes every tag from each path in `paths`, leaving tagged items inside a folder untouched (issue 4904).
    pub fn clear(&mut self, paths: &[PathBuf]) {
        for p in paths {
            self.items.remove(&key(p));
        }
    }

    /// Color (`0xRRGGBB`) of the first defined tag assigned to `p`, if any.
    pub fn first_color(&self, p: &Path) -> Option<u32> {
        if self.items.is_empty() {
            return None;
        }
        self.tags_of(p).iter().find_map(|id| self.def(*id)).map(|d| d.color)
    }

    /// Adds `id` to all paths, or removes it from all when every path already has it.
    pub fn toggle(&mut self, paths: &[PathBuf], id: u32) {
        // The keys are worked out while asking whether every path has the tag, and kept for the change below: asking and then
        // changing each made the key again, so a large selection paid the path normalisation twice. The asking still stops at the
        // first path without the tag, and the rest are worked out in the change pass.
        let mut keys = Vec::new();
        let mut all = !paths.is_empty();
        if all {
            for p in paths {
                let k = key(p);
                let has = self.items.get(&k).is_some_and(|v| v.tags.contains(&id));
                keys.push(k);
                if !has {
                    all = false;
                    break;
                }
            }
        }
        for (p, k) in paths.iter().zip(keys.into_iter().map(Some).chain(std::iter::repeat_with(|| None))) {
            let k = k.unwrap_or_else(|| key(p));
            let v = self.items.entry(k.clone()).or_insert_with(|| Tagged { path: p.clone(), tags: Vec::new() });
            if all {
                v.tags.retain(|t| *t != id);
            } else if !v.tags.contains(&id) {
                v.tags.push(id);
            }
            if v.tags.is_empty() {
                self.items.remove(&k);
            }
        }
    }

    /// The tagged items that lie directly in `dir` (not deeper), without looking at the others: for a list that wants to know what
    /// its tag column will show. `dir` in any letter case, with or without a trailing separator.
    pub fn tagged_in(&self, dir: &Path) -> impl Iterator<Item = &Tagged> + '_ {
        let prefix = child_prefix(&key(dir));
        let sep = separator(&prefix);
        let n = prefix.len();
        self.items.range(prefix.clone()..).take_while(move |(k, _)| k.starts_with(&prefix)).filter(move |(k, _)| !k[n..].contains(sep)).map(|(_, v)| v)
    }

    /// Every tagged path.
    pub fn all_paths(&self) -> Vec<PathBuf> {
        self.items.values().map(|v| v.path.clone()).collect()
    }

    pub fn paths_with(&self, id: u32) -> Vec<PathBuf> {
        self.items.values().filter(|v| v.tags.contains(&id)).map(|v| v.path.clone()).collect()
    }

    /// Whether `p` itself or anything under it carries a tag (any letter case).
    pub fn holds(&self, p: &Path) -> bool {
        let k = key(p);
        let under = child_prefix(&k);
        self.items.contains_key(&k) || self.items.range(under.clone()..).next().is_some_and(|(key, _)| key.starts_with(&under))
    }

    /// Forgets `paths` and everything tagged under them: items that were deleted. The caller makes sure they are gone (a folder on
    /// a drive that is only unplugged keeps its tags). Issue 1722: Home counted tagged items rustyfiles itself had deleted.
    pub fn forget(&mut self, paths: &[PathBuf]) {
        for p in paths {
            let k = key(p);
            let under = child_prefix(&k);
            self.items.remove(&k);
            let inside: Vec<String> = self.items.range(under.clone()..).take_while(|(key, _)| key.starts_with(&under)).map(|(key, _)| key.clone()).collect();
            for key in inside {
                self.items.remove(&key);
            }
        }
    }

    /// Reads the items again under today's key (issue 2187): an item saved under another spelling of
    /// its path was one no lookup reached, and one file could be in the store twice. Their tags are
    /// joined, as a tag is one per file.
    fn rekey(&mut self) {
        let old = std::mem::take(&mut self.items);
        for v in old.into_values() {
            let e = self.items.entry(key(&v.path)).or_insert_with(|| Tagged { path: v.path.clone(), tags: Vec::new() });
            for t in v.tags {
                if !e.tags.contains(&t) {
                    e.tags.push(t);
                }
            }
        }
    }

    /// The tagged paths at or under one of `roots` (what a move of `roots` would carry along).
    pub fn under(&self, roots: &[PathBuf]) -> Vec<PathBuf> {
        // One range per root instead of looking at every tagged item for every root: a move of a
        // whole selection asks this with as many roots as there are tagged items. Sorting the
        // keys puts the items back in their map order and an item under two roots in it once,
        // as the scan did; one root's range is already in that order.
        let mut found = Vec::new();
        for r in roots {
            extend_keys_at_or_under(&self.items, &key(r), &mut found);
        }
        if roots.len() > 1 {
            found.sort_unstable();
            found.dedup();
        }
        found.into_iter().map(|k| self.items[k].path.clone()).collect()
    }

    /// Keep tags when a file is renamed/moved inside the app. A folder takes what is tagged
    /// inside it along: renaming the folder alone left those items under the old path, where
    /// no lookup reached them and the gone-item prune later forgot them for good.
    pub fn moved(&mut self, from: &Path, to: &Path) {
        let from_key = key(from);
        // (the place inside the folder is read off the spelling, segment by segment, so the
        // item keeps its own letter case below the new name)
        let depth = from_key.split('\\').filter(|c| !c.is_empty()).count();
        let keys: Vec<String> = keys_at_or_under(&self.items, &from_key).into_iter().cloned().collect();
        for k in keys {
            let Some(mut v) = self.items.remove(&k) else { continue };
            let spelled = v.path.to_string_lossy();
            // (a long path's verbatim prefix is not a segment, as `key` reads it)
            let spelled = spelled.strip_prefix(r"\\?\").filter(|r| !r.starts_with("UNC\\")).unwrap_or(&spelled).to_string();
            let inside: PathBuf = if separator(&from_key) == '/' {
                v.path.components().skip(from.components().count()).collect()
            } else {
                spelled.split(['\\', '/']).filter(|c| !c.is_empty()).skip(depth).collect()
            };
            v.path = if inside.as_os_str().is_empty() { to.to_path_buf() } else { to.join(inside) };
            // a stale item already at the new place keeps its tags too, as in `rekey`
            let e = self.items.entry(key(&v.path)).or_insert_with(|| Tagged { path: v.path.clone(), tags: Vec::new() });
            e.path = v.path;
            for t in v.tags {
                if !e.tags.contains(&t) {
                    e.tags.push(t);
                }
            }
        }
    }

    /// [`TagStore::moved`] for the items of one batch, which may take each other's names (two that swap, numbers that shift by one):
    /// each goes to a name no item can have first, so that no two of them ever share a place and mix their tags.
    pub fn moved_together(&mut self, pairs: &[(PathBuf, PathBuf)]) {
        let pairs: Vec<&(PathBuf, PathBuf)> = pairs.iter().filter(|(from, _)| self.holds(from)).collect();
        let aside = |i: usize| pairs[i].0.with_file_name(format!("\0{i}"));
        for (i, (from, _)) in pairs.iter().enumerate() {
            self.moved(from, &aside(i));
        }
        for (i, (_, to)) in pairs.iter().enumerate() {
            self.moved(&aside(i), to);
        }
    }

    pub fn load(path: &Path) -> Self {
        let text = match crate::read_config(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            // Not valid text (a damaged file, not a passing lock): keep it aside like a bad JSON.
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                return Self { unreadable: !crate::backup_corrupt(path), ..Self::default() };
            }
            Err(e) => {
                log::warn!("tags load {}: {e}", path.display());
                return Self {
                    unreadable: true,
                    ..Self::default()
                };
            }
        };
        match serde_json::from_str::<TagStore>(text.trim_start_matches('\u{feff}')) {
            Ok(mut store) => {
                store.rekey();
                store
            }
            Err(_) => {
                // Unreadable: keep it aside instead of letting the next save overwrite the
                // user's tags with an empty store.
                Self { unreadable: !crate::backup_corrupt(path), ..Self::default() }
            }
        }
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        self.save_if(path, || true)
    }

    /// A background writer can get its turn after a newer edit (#1633). Check again with the
    /// save lock held, just before replacing the file.
    pub fn save_if(&self, path: &Path, current: impl FnOnce() -> bool) -> std::io::Result<()> {
        if self.unreadable {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "tags file could not be read; refusing to overwrite",
            ));
        }
        // serialising and making the folder happen before the lock: a second save waits
        // only for the write and rename, not for this store to be turned into JSON
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        // never replace the real file with an empty one if serialization fails
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        static LOCK: parking_lot::Mutex<u64> = parking_lot::Mutex::new(0);
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = path.with_extension(format!("json.{}.{}.tmp", std::process::id(), n));
        let _guard = LOCK.lock();
        crate::write_flushed(&tmp, bytes)?;
        if current() {
            std::fs::rename(tmp, path)
        } else {
            std::fs::remove_file(tmp)
        }
    }
}

/// The keys at or under `root`, in map order, without looking at the others: the item itself,
/// then the range below it, as `tagged_in` and `forget` already read a folder. The two are read
/// apart because a neighbour such as `c:\work.txt` sorts between `c:\work` and `c:\work\a.txt`
/// and is not under it. A root that keeps its separator (a drive root, `c:\`) is the start of
/// its own range, itself included.
fn keys_at_or_under<'a>(items: &'a BTreeMap<String, Tagged>, root: &str) -> Vec<&'a String> {
    let mut keys = Vec::new();
    extend_keys_at_or_under(items, root, &mut keys);
    keys
}

fn extend_keys_at_or_under<'a>(items: &'a BTreeMap<String, Tagged>, root: &str, keys: &mut Vec<&'a String>) {
    let under = child_prefix(root);
    if under != root
        && let Some((k, _)) = items.get_key_value(root)
    {
        keys.push(k);
    }
    keys.extend(items.range(under.clone()..).take_while(|(k, _)| k.starts_with(&under)).map(|(k, _)| k));
}

/// Where tagged items went in a move: for each of `tagged`, its new path as the engine's (source, result) `pairs` tell it; an item
/// no pair speaks of is left out.
///
/// WHY: a tag followed a rename but not a move (Discord, 2026-12-17: "tags go missing when you move a file to another
/// directory"). The pairs come in three shapes, depending on the engine and on whether the move stayed on one drive: one for the
/// item itself, one for a folder above it (the folder went as a whole), or, for a tagged folder moved file by file, only ones for
/// what was inside it. The first is taken as it is, the second keeps the item's place inside the folder, the third reads the
/// folder's new place off one of its files.
pub fn moved_to(tagged: &[PathBuf], pairs: &[(PathBuf, PathBuf)]) -> Vec<(PathBuf, PathBuf)> {
    if tagged.is_empty() {
        return Vec::new();
    }
    let keyed: Vec<(String, &PathBuf, &PathBuf)> = pairs.iter().map(|(src, dst)| (key(src), src, dst)).collect();
    let depth = |p: &Path| p.components().count();
    // The pairs by their key, so an item is answered by looking its own key and the folders over it up instead of comparing it with
    // every pair: a move of a large tagged selection is as many pairs as tagged items. Per key, the first pair (an exact hit is the
    // first pair for the item) and the deepest-spelled one (the nearest folder above the item wins, the first of those).
    let mut by_key: HashMap<&str, (usize, usize)> = HashMap::with_capacity(keyed.len());
    for (i, (sk, src, _)) in keyed.iter().enumerate() {
        let e = by_key.entry(sk.as_str()).or_insert((i, i));
        if depth(src) > depth(pairs[e.1].0.as_path()) {
            e.1 = i;
        }
    }
    // For a tagged folder moved file by file, the pairs under it: their keys sorted once, with a smallest-index tree over that order,
    // so the first pair under the folder in the engine's own order is found without looking at the rest. Built only if one is needed.
    let mut sorted: Option<(Vec<usize>, Vec<usize>)> = None;
    let mut out = Vec::new();
    for item in tagged {
        let k = key(item);
        let sep = separator(&k);
        let exact = by_key.get(k.as_str()).map(|e| &pairs[e.0].1);
        let mut above: Option<(&PathBuf, &PathBuf)> = None;
        let mut inside: Option<(&PathBuf, &PathBuf)> = None;
        if exact.is_none() {
            let mut best: Option<usize> = None;
            for (i, b) in k.bytes().enumerate() {
                if b != sep as u8 {
                    continue;
                }
                let over = &k[..i];
                let root;
                let mut cands: [&str; 2] = [over, over];
                if over.ends_with(':') {
                    root = format!("{over}\\");
                    cands = [&root, over];
                }
                for cand in cands {
                    if let Some(e) = by_key.get(cand) {
                        let i = e.1;
                        if best.is_none_or(|j| depth(&pairs[i].0) > depth(&pairs[j].0) || (depth(&pairs[i].0) == depth(&pairs[j].0) && i < j)) {
                            best = Some(i);
                        }
                    }
                }
            }
            above = best.map(|i| (&pairs[i].0, &pairs[i].1));
        }
        if exact.is_none() && above.is_none() {
            let (order, tree) = sorted.get_or_insert_with(|| {
                let mut order: Vec<usize> = (0..keyed.len()).collect();
                order.sort_unstable_by(|&a, &b| keyed[a].0.cmp(&keyed[b].0));
                let size = order.len().next_power_of_two().max(1);
                let mut tree = vec![usize::MAX; 2 * size];
                tree[size..size + order.len()].copy_from_slice(&order);
                for i in (1..size).rev() {
                    tree[i] = tree[2 * i].min(tree[2 * i + 1]);
                }
                (order, tree)
            });
            let below = child_prefix(&k);
            let lo = order.partition_point(|&i| keyed[i].0 < below);
            let hi = order.partition_point(|&i| keyed[i].0 < below || keyed[i].0.starts_with(&below));
            if lo < hi {
                let size = tree.len() / 2;
                let (mut l, mut r, mut first) = (lo + size, hi + size, usize::MAX);
                while l < r {
                    if l % 2 == 1 {
                        first = first.min(tree[l]);
                        l += 1;
                    }
                    if r % 2 == 1 {
                        r -= 1;
                        first = first.min(tree[r]);
                    }
                    l /= 2;
                    r /= 2;
                }
                inside = Some((&pairs[first].0, &pairs[first].1));
            }
        }
        let to = if let Some(dst) = exact {
            Some(dst.clone())
        } else if let Some((src, dst)) = above {
            Some(item.components().skip(depth(src)).fold(dst.clone(), |p, c| p.join(c)))
        } else if let Some((src, dst)) = inside {
            let down = depth(src).saturating_sub(depth(item));
            dst.ancestors().nth(down).filter(|p| depth(p) > 1).map(Path::to_path_buf)
        } else {
            None
        };
        if let Some(to) = to
            && key(&to) != k
        {
            out.push((item.clone(), to));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A broken file of which no copy could be made is the only place the user's tags are in: no save may write over it. The
    /// name is so long that the copy's longer name is not allowed.
    #[test]
    fn a_broken_file_without_a_backup_is_not_written_over() {
        let dir = std::env::temp_dir().join(format!("rf-tags-nobackup-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{}.json", "t".repeat(245)));
        std::fs::write(&path, "{ broken").unwrap();
        let store = TagStore::load(&path);
        assert!(store.save(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ broken");
        // with a backup the next save goes on as before
        let path = dir.join("tags.json");
        std::fs::write(&path, "{ broken").unwrap();
        TagStore::load(&path).save(&path).unwrap();
        let aside = std::fs::read_dir(&dir).unwrap().flatten().find(|e| e.file_name().to_string_lossy().starts_with("tags.json.bozuk-")).unwrap();
        assert_eq!(std::fs::read_to_string(aside.path()).unwrap(), "{ broken");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Tagging "Notes.txt" tagged "notes.txt" beside it too, which is another file on Linux.
    #[cfg(unix)]
    #[test]
    fn a_file_whose_name_is_not_text_does_not_keep_the_tags_from_being_saved() {
        use std::os::unix::ffi::OsStrExt as _;
        let odd = PathBuf::from(std::ffi::OsStr::from_bytes(b"/home/caf\xe9.txt"));
        let mut s = TagStore::default();
        s.toggle(&[odd.clone(), "/home/a.txt".into()], 1);
        let back: TagStore = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert!(back.has(&odd, 1) && back.has(Path::new("/home/a.txt"), 1));
    }

    #[test]
    fn toggling_a_selection_with_a_repeat_and_a_gap() {
        let p = |s: &str| PathBuf::from(s);
        let mut t = TagStore::default();
        // one path twice and one without the tag: the tag goes on all of them, once
        t.toggle(&[p(r"C:\A\one.txt"), p(r"c:\a\ONE.txt"), p(r"C:\A\two.txt")], 5);
        assert_eq!(t.tags_of(&p(r"C:\A\one.txt")), &[5]);
        assert_eq!(t.tags_of(&p(r"C:\A\two.txt")), &[5]);
        assert_eq!(t.items.len(), 2);
        // every path has it (the repeat included): the tag comes off and the empty entries go
        t.toggle(&[p(r"C:\A\one.txt"), p(r"C:\A\two.txt"), p(r"C:\A\one.txt")], 5);
        assert!(t.items.is_empty());
        t.toggle(&[], 5);
        assert!(t.items.is_empty());
    }

    #[test]
    fn a_tag_moves_one_place_and_stops_at_the_ends() {
        let mut s = TagStore::default();
        s.defs.clear();
        let ids: Vec<u32> = ["a", "b", "c"].iter().map(|n| s.add(n, 1)).collect();
        let order = |s: &TagStore| s.defs.iter().map(|d| d.name.clone()).collect::<String>();
        assert!(!s.can_shift(ids[0], true) && s.can_shift(ids[0], false) && !s.can_shift(ids[2], false));
        s.shift(ids[2], true);
        assert_eq!(order(&s), "acb");
        s.shift(ids[2], true);
        s.shift(ids[2], true);
        assert_eq!(order(&s), "cab", "at the top it stays");
        s.shift(ids[1], false);
        s.shift(99, true);
        assert_eq!(order(&s), "cab", "at the end too, and an unknown tag moves nothing");
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn files_that_differ_in_case_have_their_own_tags_on_linux() {
        let (big, small) = (PathBuf::from("/home/ali/Notes.txt"), PathBuf::from("/home/ali/notes.txt"));
        let mut t = TagStore::default();
        t.toggle(&[big.clone()], 1);
        assert_eq!((t.tags_of(&big), t.tags_of(&small)), (&[1][..], &[][..]));
        t.toggle(&[small.clone()], 2);
        assert_eq!(t.tagged_in(Path::new("/home/ali/")).count(), 2);
        t.moved(&small, Path::new("/home/ali/old/notes.txt"));
        assert_eq!((t.tags_of(&big), t.tags_of(Path::new("/home/ali/old/notes.txt"))), (&[1][..], &[2][..]));
        // a file written before, with its keys in lower case, is read the same
        let old = TagStore { items: BTreeMap::from([("\\home\\ali\\notes.txt".to_string(), Tagged { path: big.clone(), tags: vec![1] })]), ..Default::default() };
        let mut old: TagStore = serde_json::from_str(&serde_json::to_string(&old).unwrap()).unwrap();
        old.rekey();
        assert_eq!((old.tags_of(&big), old.tags_of(&small)), (&[1][..], &[][..]));
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn tags_follow_a_move_in_each_shape_the_engine_reports_it() {
        let p = |s: &str| PathBuf::from(s);
        let mut t = TagStore::default();
        t.toggle(&[p(r"C:\A\one.txt"), p(r"C:\A\Folder"), p(r"C:\A\Folder\sub\deep.txt"), p(r"C:\A\Split"), p(r"C:\AB\other.txt")], 5);
        // what a move of these three would carry (not the neighbour whose name only begins the same way)
        let tagged = t.under(&[p(r"c:\a\ONE.txt"), p(r"C:\A\Folder"), p(r"C:\A\Split")]);
        assert_eq!(tagged.len(), 4);
        let pairs = [
            // the file itself, under a new name (a "keep both")
            (p(r"C:\A\one.txt"), p(r"D:\Dest\one (2).txt")),
            // a folder moved as a whole: one pair for it, none for what it holds
            (p(r"C:\A\Folder"), p(r"D:\Dest\Folder")),
            // a folder moved file by file: pairs for its files only
            (p(r"C:\A\Split\x\y.bin"), p(r"D:\Dest\Split\x\y.bin")),
        ];
        let mut went = moved_to(&tagged, &pairs);
        went.sort();
        assert_eq!(
            went,
            vec![
                (p(r"C:\A\Folder"), p(r"D:\Dest\Folder")),
                (p(r"C:\A\Folder\sub\deep.txt"), p(r"D:\Dest\Folder\sub\deep.txt")),
                (p(r"C:\A\Split"), p(r"D:\Dest\Split")),
                (p(r"C:\A\one.txt"), p(r"D:\Dest\one (2).txt")),
            ]
        );
        for (from, to) in &went {
            t.moved(from, to);
        }
        let mut now: Vec<String> = t.paths_with(5).iter().map(|p| p.to_string_lossy().into_owned()).collect();
        now.sort();
        assert_eq!(now, [r"C:\AB\other.txt", r"D:\Dest\Folder", r"D:\Dest\Folder\sub\deep.txt", r"D:\Dest\Split", r"D:\Dest\one (2).txt"]);
        // nothing tagged, or nothing moved: nothing to do
        assert!(moved_to(&[], &pairs).is_empty());
        assert!(moved_to(&[p(r"C:\Elsewhere\z.txt")], &pairs).is_empty());
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn a_move_keeps_the_first_pair_and_the_nearest_folder() {
        let p = |s: &str| PathBuf::from(s);
        let tagged = [p(r"C:\A\Folder"), p(r"C:\A\Folder\deep.txt"), p(r"C:\Split"), p(r"C:\A\one.txt")];
        let pairs = [
            // a folder moved file by file: the first pair under it says where it went, not the first by name
            (p(r"C:\Split\z.bin"), p(r"D:\First\z.bin")),
            (p(r"C:\Split\a.bin"), p(r"D:\Second\a.bin")),
            // a folder over the item, and the nearer folder over it
            (p(r"C:\A"), p(r"D:\Outer")),
            (p(r"C:\A\Folder"), p(r"D:\Inner")),
            // the same item twice: the first pair is its new place
            (p(r"C:\A\one.txt"), p(r"D:\First\one.txt")),
            (p(r"C:\A\one.txt"), p(r"D:\Second\one.txt")),
        ];
        assert_eq!(
            moved_to(&tagged, &pairs),
            vec![
                (p(r"C:\A\Folder"), p(r"D:\Inner")),
                (p(r"C:\A\Folder\deep.txt"), p(r"D:\Inner\deep.txt")),
                (p(r"C:\Split"), p(r"D:\First")),
                (p(r"C:\A\one.txt"), p(r"D:\First\one.txt")),
            ]
        );
        // a drive's root over the item
        assert_eq!(moved_to(&[p(r"C:\root.txt")], &[(p(r"C:\"), p(r"D:\Root"))]), vec![(p(r"C:\root.txt"), p(r"D:\Root\root.txt"))]);
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn a_deleted_folder_forgets_its_own_tag_and_those_under_it_only() {
        let mut t = TagStore::default();
        let paths = [r"C:\A", r"C:\A\b.txt", r"C:\A\sub\c.txt", r"C:\AB\d.txt", r"C:\X\e.txt"].map(PathBuf::from);
        t.toggle(&paths, 5);
        assert!(t.holds(Path::new(r"c:\a\SUB")) && t.holds(Path::new(r"C:\X")) && !t.holds(Path::new(r"C:\Y")) && !t.holds(Path::new(r"C:\A\sub\c")));
        t.forget(&[PathBuf::from(r"c:\a\")]);
        let mut left: Vec<String> = t.paths_with(5).iter().map(|p| p.to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, [r"C:\AB\d.txt", r"C:\X\e.txt"]);
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn the_tagged_items_of_one_folder() {
        let mut s = TagStore::default();
        let p = |x: &str| PathBuf::from(x);
        s.toggle(&[p(r"C:\Work\a.txt"), p(r"C:\Work\Sub\deep.txt"), p(r"C:\Workshop\b.txt"), p(r"C:\work\Z.txt"), p(r"D:\Work\a.txt")], 1);
        s.toggle(&[p(r"C:\Work\a.txt")], 3);
        let names = |dir: &str| -> Vec<String> { s.tagged_in(Path::new(dir)).map(|t| t.path.file_name().unwrap().to_string_lossy().into_owned()).collect() };
        assert_eq!(names(r"C:\Work"), ["a.txt", "Z.txt"], "its own items, not a subfolder's and not a folder's whose name only begins the same");
        assert_eq!(names(r"c:\WORK\"), ["a.txt", "Z.txt"], "any letter case, a trailing separator");
        assert_eq!(s.tagged_in(Path::new(r"C:\Work")).next().unwrap().tags, [1, 3]);
        assert_eq!(names(r"C:\Work\Sub"), ["deep.txt"]);
        assert!(names(r"C:\Nothing").is_empty() && names(r"E:\").is_empty());
    }

    /// On Linux the item's new path was written with backslashes, so its tag's list opened nothing.
    #[test]
    fn an_item_in_a_renamed_folder_keeps_a_path_that_opens() {
        let top = std::env::temp_dir();
        let inside = |folder: &str| top.join(folder).join("Sub").join("deep.txt");
        let mut s = TagStore::default();
        s.toggle(&[inside("Work")], 5);
        s.moved(&top.join("Work"), &top.join("Jobs"));
        assert_eq!(s.paths_with(5)[0].as_os_str(), inside("Jobs").as_os_str());
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows paths")]
    fn renaming_a_folder_keeps_the_tags_of_what_is_inside_it() {
        let p = |x: &str| PathBuf::from(x);
        let mut s = TagStore::default();
        s.toggle(&[p(r"C:\Work"), p(r"C:\Work\a.txt"), p(r"C:\Work\Sub\deep.txt"), p(r"\\?\C:\Work\long.txt"), p(r"C:\Workshop\b.txt")], 5);
        s.moved(Path::new(r"c:\work"), Path::new(r"C:\Jobs"));
        let mut now: Vec<String> = s.paths_with(5).iter().map(|p| p.to_string_lossy().into_owned()).collect();
        now.sort();
        assert_eq!(now, [r"C:\Jobs", r"C:\Jobs\Sub\deep.txt", r"C:\Jobs\a.txt", r"C:\Jobs\long.txt", r"C:\Workshop\b.txt"]);
        assert!(s.has(Path::new(r"C:\Jobs\a.txt"), 5) && !s.has(Path::new(r"C:\Work\a.txt"), 5));
    }

    #[test]
    fn items_renamed_together_keep_their_own_tags() {
        let dir = Path::new(if cfg!(windows) { r"C:\Work" } else { "/work" });
        let pairs = |list: &[(&str, &str)]| -> Vec<(PathBuf, PathBuf)> { list.iter().map(|(from, to)| (dir.join(from), dir.join(to))).collect() };
        let mut s = TagStore::default();
        s.toggle(&[dir.join("1"), dir.join("a")], 1);
        s.toggle(&[dir.join("2"), dir.join("a").join("in.txt")], 2);
        // shifted by one, onto each other; "3" has no tag, and a folder and a file swap
        s.moved_together(&pairs(&[("1", "2"), ("2", "3"), ("3", "4"), ("a", "b"), ("b", "a")]));
        let tags = |s: &TagStore, name: &str| s.tags_of(&dir.join(name)).to_vec();
        assert_eq!(["1", "2", "3", "4", "a", "b"].map(|n| tags(&s, n)), [vec![], vec![1], vec![2], vec![], vec![], vec![1]]);
        assert_eq!(s.tags_of(&dir.join("b").join("in.txt")), [2]);
        assert_eq!(s.items.len(), 4);
        // and back
        s.moved_together(&pairs(&[("2", "1"), ("3", "2"), ("4", "3"), ("b", "a"), ("a", "b")]));
        assert_eq!(["1", "2", "3", "a"].map(|n| tags(&s, n)), [vec![1], vec![2], vec![], vec![1]]);
    }

    #[test]
    fn a_neighbour_whose_name_only_begins_the_same_is_not_under_a_folder() {
        // `Work.txt` and `Work-2` sort between `Work` and what is inside it, so reading the
        // folder as one range from its own name would take them along on a move.
        let base = Path::new(if cfg!(windows) { r"C:\" } else { "/" });
        let work = base.join("Work");
        let mut s = TagStore::default();
        s.toggle(
            &[work.clone(), work.join("a.txt"), work.join("sub").join("deep.txt"), base.join("Work.txt"), base.join("Work-2").join("c.txt"), base.join("Workshop").join("b.txt")],
            5,
        );
        // roots that overlap give each item once, in the order the items are kept in
        assert_eq!(s.under(&[work.clone(), work.join("sub"), work.join("a.txt")]), [work.clone(), work.join("a.txt"), work.join("sub").join("deep.txt")]);
        assert_eq!(s.under(&[base.to_path_buf()]).len(), 6, "everything is under the root of the disk");
        s.moved(&work, &base.join("Jobs"));
        let mut now: Vec<String> = s.paths_with(5).iter().map(|p| p.to_string_lossy().into_owned()).collect();
        now.sort();
        let spelled = |p: PathBuf| p.to_string_lossy().into_owned();
        assert_eq!(
            now,
            [
                spelled(base.join("Jobs")),
                spelled(base.join("Jobs").join("a.txt")),
                spelled(base.join("Jobs").join("sub").join("deep.txt")),
                spelled(base.join("Work-2").join("c.txt")),
                spelled(base.join("Work.txt")),
                spelled(base.join("Workshop").join("b.txt")),
            ]
        );
    }

    #[test]
    fn toggle_and_query() {
        let mut s = TagStore::default();
        let a = PathBuf::from(r"C:\A.txt");
        let b = PathBuf::from(r"C:\b.txt");
        s.toggle(&[a.clone()], 1);
        assert!(s.has(Path::new(r"c:\a.TXT"), 1));
        s.toggle(&[a.clone(), b.clone()], 1); // b lacks it → add to both
        assert!(s.has(&b, 1));
        s.toggle(&[a.clone(), b.clone()], 1); // all have → remove
        assert!(!s.has(&a, 1) && !s.has(&b, 1));
        assert!(s.items.is_empty());
        s.toggle(&[a.clone()], 2);
        s.moved(&a, Path::new(r"C:\x.txt"));
        assert_eq!(s.paths_with(2), vec![PathBuf::from(r"C:\x.txt")]);
        let json = serde_json::to_string(&s).unwrap();
        let back: TagStore = serde_json::from_str(&json).unwrap();
        assert_eq!(back.defs.len(), 7);
    }

    #[test]
    fn folder_first_color_and_trailing_slash() {
        let mut s = TagStore::default();
        let folder = PathBuf::from(r"C:\Work\Sub");
        assert_eq!(s.first_color(&folder), None);

        s.toggle(&[folder.clone()], 3);
        assert_eq!(s.first_color(&folder), Some(0xFFD60A));
        assert_eq!(s.first_color(Path::new(r"c:\work\sub\")), Some(0xFFD60A));

        s.toggle(&[folder.clone()], 5);
        assert_eq!(s.first_color(&folder), Some(0xFFD60A));

        s.toggle(&[folder.clone()], 3);
        assert_eq!(s.first_color(&folder), Some(0x0A84FF));
    }

    #[test]
    fn one_file_under_two_spellings_is_one_item_that_a_delete_forgets() {
        // The same path reaches the store spelled more than one way: a folder opened from the
        // address bar with forward slashes, a long path with its verbatim prefix, a drive root with or
        // without its separator. Each spelling was an item of its own, so Home counted the file
        // twice and permanently deleting it took only one of them off its tag, the count staying
        // up (issue 2187).
        let p = |x: &str| PathBuf::from(x);
        let mut s = TagStore::default();
        s.toggle(&[p(r"C:\A\b.txt")], 1);
        s.toggle(&[p("C:/A/b.txt")], 2);
        assert_eq!(s.items.len(), 1, "one file, one item");
        assert_eq!(s.tags_of(Path::new(r"c:\a\B.TXT")).to_vec(), [1, 2]);

        s.toggle(&[p(r"\\?\C:\A\b.txt")], 3);
        assert_eq!(s.items.len(), 1, "a long path names the same file");

        s.forget(&[p("c:/A")]);
        assert!(s.items.is_empty(), "the delete leaves nothing of it");
        assert!(s.paths_with(1).is_empty() && s.paths_with(2).is_empty() && s.paths_with(3).is_empty());

        // a drive root keeps its separator: "C:" and "C:\\" are one place
        let mut s = TagStore::default();
        s.toggle(&[p("C:")], 4);
        s.forget(&[p(r"C:\")]);
        assert!(s.items.is_empty());
    }

    #[test]
    fn a_store_written_under_another_spelling_is_read_under_todays_key() {
        // tags.json from an older version: one file kept under two spellings, a folder with its
        // trailing separator. No lookup reached those items, so Home counted them and no delete
        // took them away (issues 1722, 2187).
        let dir = std::env::temp_dir().join(format!("rf-tags-2187-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("tags.json");
        std::fs::write(
            &file,
            r#"{"defs":[],"items":{"c:/a/b.txt":{"path":"C:/A/b.txt","tags":[1]},"c:\\a\\b.txt":{"path":"C:\\A\\b.txt","tags":[2]},"c:\\a\\":{"path":"C:\\A\\","tags":[3]}},"next_id":4}"#,
        )
        .unwrap();
        let mut s = TagStore::load(&file);
        assert_eq!(s.items.len(), 2, "the file once, the folder once");
        assert_eq!(s.tags_of(Path::new(r"C:\A\b.txt")).to_vec(), [1, 2]);
        assert_eq!(s.tags_of(Path::new(r"C:\A")).to_vec(), [3]);
        s.forget(&[PathBuf::from(r"C:\A")]);
        assert!(s.items.is_empty(), "a delete takes away what it found");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_late_save_does_not_bring_back_an_older_tag() {
        let dir = std::env::temp_dir().join(format!("rf-tags-1633-{}", std::process::id()));
        let file = dir.join("tags.json");
        let item = dir.join("item.txt");
        let mut first = TagStore::default();
        let id = first.add("Draft", 0x123456);
        first.toggle(std::slice::from_ref(&item), id);
        let mut last = first.clone();
        last.rename(id, "Published");
        last.clear(std::slice::from_ref(&item));

        // Both workers passed their initial check. The newer one reached the save lock first.
        last.save_if(&file, || true).unwrap();
        first.save_if(&file, || false).unwrap();
        let saved = TagStore::load(&file);
        assert_eq!(saved.def(id).unwrap().name, "Published");
        assert!(!saved.has(&item, id));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn an_unreadable_store_is_not_overwritten_on_save() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = std::env::temp_dir().join(format!("rf-tags-locked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("tags.json");

        let mut original = TagStore::default();
        let custom_id = original.add("Client", 0x123456);
        original.toggle(&[PathBuf::from(r"C:\Work\keep.txt")], custom_id);
        original.save(&file).unwrap();

        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&file)
            .unwrap();
        let mut loaded = TagStore::load(&file);
        drop(lock);

        assert!(loaded.items.is_empty());
        loaded.toggle(&[PathBuf::from(r"C:\Work\new.txt")], 1);
        let err = loaded.save(&file).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);

        let recovered = TagStore::load(&file);
        assert!(
            recovered
                .defs
                .iter()
                .any(|d| d.id == custom_id && d.name == "Client")
        );
        assert!(recovered.has(Path::new(r"C:\Work\keep.txt"), custom_id));
        assert!(!recovered.has(Path::new(r"C:\Work\new.txt"), 1));
        recovered.save(&file).unwrap();

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Issue 4904: removing all tags clears every tag from the selected items only, without touching other items or tagged
    /// children inside a selected folder.
    #[test]
    fn clear_removes_every_tag_from_selected_paths_only() {
        let p = |x: &str| PathBuf::from(x);
        let mut s = TagStore::default();
        let a = p(r"C:\Work\a.txt");
        let b = p(r"C:\Work\b.txt");
        let folder = p(r"C:\Work\Folder");
        let inside = p(r"C:\Work\Folder\child.txt");
        let other = p(r"C:\Work\keep.txt");

        assert!(!s.any_tagged(&[]));
        assert!(!s.any_tagged(&[a.clone(), b.clone()]));

        s.toggle(&[a.clone()], 1);
        s.toggle(&[a.clone()], 2);
        s.toggle(&[folder.clone()], 3);
        s.toggle(&[inside.clone()], 4);
        s.toggle(&[other.clone()], 5);

        // mixed selection (one tagged, one untagged) and different letter case still count as tagged
        assert!(s.any_tagged(&[b.clone(), p(r"c:\work\A.TXT")]));
        assert!(!s.any_tagged(&[b.clone()]));

        s.clear(&[p(r"c:\work\A.TXT"), b.clone(), folder.clone()]);
        assert!(!s.any_tagged(&[a.clone(), b.clone(), folder.clone()]));
        assert!(s.tags_of(&a).is_empty());
        assert!(s.tags_of(&folder).is_empty());
        // a tagged child inside the cleared folder and an unselected sibling keep their tags
        assert_eq!(s.tags_of(&inside), &[4]);
        assert_eq!(s.tags_of(&other), &[5]);
    }

    #[test]
    fn clear_tag_removes_only_that_tag_from_all_items_and_keeps_definition() {
        let p = |x: &str| PathBuf::from(x);
        let mut s = TagStore::default();
        let a = p(r"C:\Work\a.txt");
        let b = p(r"C:\Work\b.txt");
        let c = p(r"C:\Work\c.txt");
        s.toggle(&[a.clone(), b.clone()], 1);
        s.toggle(&[b.clone(), c.clone()], 2);

        assert_eq!(s.clear_tag(1), 2);
        assert!(s.def(1).is_some(), "the tag definition stays");
        assert!(s.paths_with(1).is_empty());
        assert!(!s.items.contains_key(&key(&a)), "entry with no tags left is pruned");
        assert_eq!(s.tags_of(&b), &[2], "other tags on the same file stay");
        assert_eq!(s.tags_of(&c), &[2]);
        assert_eq!(s.clear_tag(1), 0);
    }
}
