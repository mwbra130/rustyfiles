use std::borrow::Cow;
use std::cmp::Ordering;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::entry::Entry;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum SortKey {
    #[default]
    Name,
    Modified,
    Created,
    Size,
    Type,
    /// By tag (the order of the tags in Settings, untagged last). Needs one rank per entry:
    /// see `sortkeys`. Stored apart from the five above in the layout file.
    Tag,
    /// By the folder the item lies in, then its name (results from several folders).
    Path,
    /// By the sync column's state (online only, here, always here, no state last).
    Sync,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum SortDir {
    #[default]
    Asc,
    Desc,
}

impl SortDir {
    pub fn flip(self) -> Self {
        match self {
            SortDir::Asc => SortDir::Desc,
            SortDir::Desc => SortDir::Asc,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SortSpec {
    pub key: SortKey,
    pub dir: SortDir,
    pub dirs_first: bool,
    /// Files before folders (Files' "sort files first"); both false = mixed.
    pub files_first: bool,
}

impl Default for SortSpec {
    fn default() -> Self {
        Self { key: SortKey::Name, dir: SortDir::Asc, dirs_first: true, files_first: false }
    }
}

impl SortSpec {
    /// Clicking a column header: same key flips direction, new key starts ascending
    /// (except dates/size which feel more natural newest/biggest first).
    pub fn toggled(self, key: SortKey) -> Self {
        if self.key == key {
            Self { dir: self.dir.flip(), ..self }
        } else {
            self.with_key(key)
        }
    }

    /// Choosing `key` from the Sort menu: the same key stays as it is, a new key starts in its natural direction, as a header
    /// click does (issue 4521: the menu kept the old direction, so "Date modified" after a sort by name came oldest first, and a
    /// second trip to the menu was needed for the newest first that File Explorer gives).
    pub fn with_key(self, key: SortKey) -> Self {
        if self.key == key {
            return self;
        }
        let dir = match key {
            SortKey::Modified | SortKey::Created | SortKey::Size => SortDir::Desc,
            _ => SortDir::Asc,
        };
        Self { key, dir, ..self }
    }

    /// Folders before files (or the reverse), when the spec asks; `None` = decided by the key.
    /// `by_name_only`: [`set_folders_first_by_name_only`].
    fn folder_order_when(&self, by_name_only: bool, a: &Entry, b: &Entry) -> Option<Ordering> {
        if by_name_only && !matches!(self.key, SortKey::Name | SortKey::Path) {
            return None;
        }
        if (self.dirs_first || self.files_first) && a.is_dir() != b.is_dir() {
            return Some(if a.is_dir() == self.dirs_first { Ordering::Less } else { Ordering::Greater });
        }
        None
    }

    /// An item with no sync state sorts after every item that has one, in both directions, the
    /// way an untagged item does in a tag sort (issue 2613).
    fn sync_none_order(&self, a: &Entry, b: &Entry) -> Option<Ordering> {
        if self.key != SortKey::Sync {
            return None;
        }
        use crate::sortkeys::SYNC_NONE;
        match (crate::sortkeys::sync_rank(a) == SYNC_NONE, crate::sortkeys::sync_rank(b) == SYNC_NONE) {
            (true, false) => Some(Ordering::Greater),
            (false, true) => Some(Ordering::Less),
            _ => None,
        }
    }

    fn directed(&self, ord: Ordering) -> Ordering {
        match self.dir {
            SortDir::Asc => ord,
            SortDir::Desc => ord.reverse(),
        }
    }

    /// Compares two entries by their own fields. The keys that need a value made beforehand
    /// (`Tag`, `Path`: see [`SortSpec::compare_ranked`]) fall back to the name here.
    pub fn compare(&self, a: &Entry, b: &Entry) -> Ordering {
        self.compare_with(a, b, || natural_cmp(a.shown(), b.shown()))
    }

    /// [`compare`](Self::compare) with the order of the two names handed in: `names` is asked
    /// only where the name decides, and must give [`natural_cmp`]'s order (a sort gives it from
    /// [`NameKeys`]).
    fn compare_with(&self, a: &Entry, b: &Entry, names: impl FnOnce() -> Ordering) -> Ordering {
        self.compare_with_when(folders_first_by_name_only(), a, b, names)
    }

    /// [`compare_with`](Self::compare_with) with the folders-first setting handed in, so a sort
    /// reads it once instead of once per comparison.
    fn compare_with_when(&self, by_name_only: bool, a: &Entry, b: &Entry, names: impl FnOnce() -> Ordering) -> Ordering {
        self.compare_key_with_when(by_name_only, a, b, || Ordering::Equal).then_with(|| self.directed(names()))
    }

    /// [`compare`](Self::compare) by the key alone, without breaking ties by name: entries the
    /// key cannot tell apart compare equal, so a second sort can order them (the items inside
    /// one group of a grouped list, sorted by the column the user picked).
    pub fn compare_key(&self, a: &Entry, b: &Entry) -> Ordering {
        self.compare_key_with(a, b, || natural_cmp(a.shown(), b.shown()))
    }

    /// [`compare_key`](Self::compare_key) with the order of the two names handed in, for a
    /// caller that made it once (see [`NameKeys`]).
    #[inline]
    fn compare_key_with(&self, a: &Entry, b: &Entry, names: impl FnOnce() -> Ordering) -> Ordering {
        self.compare_key_with_when(folders_first_by_name_only(), a, b, names)
    }

    #[inline]
    fn compare_key_with_when(&self, by_name_only: bool, a: &Entry, b: &Entry, names: impl FnOnce() -> Ordering) -> Ordering {
        if let Some(o) = self.folder_order_when(by_name_only, a, b) {
            return o;
        }
        if let Some(o) = self.sync_none_order(a, b) {
            return o;
        }
        let primary = match self.key {
            SortKey::Name | SortKey::Tag | SortKey::Path => names(),
            SortKey::Modified => a.modified_ms.cmp(&b.modified_ms),
            SortKey::Created => a.created_ms.cmp(&b.created_ms),
            SortKey::Size => a.size.cmp(&b.size),
            SortKey::Type => a.ext.cmp(&b.ext),
            SortKey::Sync => crate::sortkeys::sync_rank(a).cmp(&crate::sortkeys::sync_rank(b)),
        };
        self.directed(primary)
    }

    /// [`compare`](Self::compare) for the keys that sort by a rank made beforehand (one `u32` per
    /// entry: `ra`, `rb`). A tag sort keeps the entries without a tag ([`crate::sortkeys::NO_RANK`])
    /// last in both directions, the way folders stay first; ties are broken by name.
    pub fn compare_ranked(&self, a: &Entry, ra: u32, b: &Entry, rb: u32) -> Ordering {
        self.compare_ranked_with(a, ra, b, rb, || natural_cmp(a.shown(), b.shown()))
    }

    /// [`compare_ranked`](Self::compare_ranked) with the order of the two names handed in (see
    /// [`compare_with`](Self::compare_with)).
    fn compare_ranked_with(&self, a: &Entry, ra: u32, b: &Entry, rb: u32, names: impl FnOnce() -> Ordering) -> Ordering {
        self.compare_ranked_with_when(folders_first_by_name_only(), a, ra, b, rb, names)
    }

    fn compare_ranked_with_when(&self, by_name_only: bool, a: &Entry, ra: u32, b: &Entry, rb: u32, names: impl FnOnce() -> Ordering) -> Ordering {
        if !self.key.needs_ranks() {
            return self.compare_with_when(by_name_only, a, b, names);
        }
        if self.key == SortKey::Path {
            // The folder of the hit comes first, so every folder's hits stay one run. "Folders
            // first" then applies inside a folder (a directory leads its own folder's hits);
            // putting every directory before every file would split each folder's hits in two.
            let by_folder = self.directed(ra.cmp(&rb));
            if by_folder != Ordering::Equal {
                return by_folder;
            }
            return self.folder_order_when(by_name_only, a, b).unwrap_or_else(|| self.directed(names()));
        }
        if let Some(o) = self.folder_order_when(by_name_only, a, b) {
            return o;
        }
        if self.key == SortKey::Tag {
            use crate::sortkeys::NO_RANK;
            match (ra == NO_RANK, rb == NO_RANK) {
                (true, false) => return Ordering::Greater,
                (false, true) => return Ordering::Less,
                _ => {}
            }
        }
        self.directed(ra.cmp(&rb).then_with(names))
    }

    /// Whether this sort breaks many ties by name, so that making each name's key once
    /// ([`NameKeys`]) pays: a sort by name, and the keys most entries share a value of (type,
    /// tag, folder, sync state). A sort by a date or the size meets few ties, and its names are
    /// compared directly; so does a key added later until it is listed here.
    fn names_decide(&self) -> bool {
        matches!(self.key, SortKey::Name | SortKey::Type | SortKey::Tag | SortKey::Path | SortKey::Sync)
    }

    /// Sorts indices into `entries` (we sort indices, not entries, so re-sorting is cheap).
    pub fn sort_indices(&self, entries: &[Entry], idx: &mut [u32]) {
        // Read once for the whole sort, not once per comparison.
        let (spec, by_name_only) = (*self, folders_first_by_name_only());
        // Directory listings often arrive in name order (NTFS enumerates roughly so). Checking
        // that order avoids building a key for every name when there is nothing to rearrange.
        // A few pairs spread over the listing are asked first, so a listing that is not in
        // order usually fails on one of them instead of after a scan of the whole of it; the
        // early return still needs every neighbouring pair in order, ties included the way
        // `sort_big` breaks them, so what it returns is what the sort would have made.
        if spec.key == SortKey::Name && idx.len() >= 1_000 {
            let in_order = |at: usize| {
                let (x, y) = (idx[at], idx[at + 1]);
                match spec.compare_with_when(by_name_only, &entries[x as usize], &entries[y as usize], || {
                    natural_cmp(entries[x as usize].shown(), entries[y as usize].shown())
                }) {
                    Ordering::Less => true,
                    Ordering::Equal => x < y,
                    Ordering::Greater => false,
                }
            };
            let last = idx.len() - 2;
            if [last / 4, last / 2, last * 3 / 4, last].iter().all(|&at| in_order(at)) && (0..=last).all(in_order) {
                return;
            }
        }
        if !spec.names_decide() {
            sort_big(idx, |&x, &y| {
                spec.compare_with_when(by_name_only, &entries[x as usize], &entries[y as usize], || {
                    natural_cmp(entries[x as usize].shown(), entries[y as usize].shown())
                })
            });
            return;
        }
        let keys = NameKeys::new(entries, idx, COLLATOR.get().copied());
        sort_big(idx, |&x, &y| {
            let (a, b) = (&entries[x as usize], &entries[y as usize]);
            spec.compare_with_when(by_name_only, a, b, || keys.compare(x, y, a, b))
        });
    }

    /// [`sort_indices`](Self::sort_indices) with one rank per entry (`ranks[i]` for `entries[i]`;
    /// a missing rank counts as none). Keys that need no rank sort as usual.
    pub fn sort_indices_ranked(&self, entries: &[Entry], ranks: &[u32], idx: &mut [u32]) {
        if !self.key.needs_ranks() {
            return self.sort_indices(entries, idx);
        }
        let rank = |i: u32| ranks.get(i as usize).copied().unwrap_or(crate::sortkeys::NO_RANK);
        let (spec, by_name_only) = (*self, folders_first_by_name_only());
        let keys = NameKeys::new(entries, idx, COLLATOR.get().copied());
        sort_big(idx, |&x, &y| {
            let (a, b) = (&entries[x as usize], &entries[y as usize]);
            spec.compare_ranked_with_when(by_name_only, a, rank(x), b, rank(y), || keys.compare(x, y, a, b))
        });
    }
}

/// From how many entries a sort is spread over the cores. Below it a sort takes under ~5 ms on
/// one core and waking the others is not worth it; from 5,000 entries up, 2 cores already sort
/// faster than one (measured with names, types and dates).
const PARALLEL_FROM: usize = 10_000;

/// Whether a sort of `len` entries is spread over the cores: a big folder, and more than one core
/// to spread it over (on one, rayon's parallel sort is ~10–20 % slower than the plain one).
fn spread(len: usize) -> bool {
    len >= PARALLEL_FROM && rayon::current_num_threads() > 1
}

/// Entries per piece when a big folder's keys are made on several cores.
const KEY_PIECE: usize = 4_096;

/// Sorts `idx` by `cmp`, on all cores for a big folder (rayon's shared pool; search, the name
/// index, disk usage, duplicates and conversions have pools of their own). Entries `cmp` cannot
/// tell apart (search results of one name from several folders) stay in the order of the
/// listing: an unstable sort leaves them anywhere, and not in the same place on one core and on
/// several.
fn sort_big(idx: &mut [u32], cmp: impl Fn(&u32, &u32) -> Ordering + Sync) {
    let cmp = |x: &u32, y: &u32| cmp(x, y).then_with(|| x.cmp(y));
    if spread(idx.len()) {
        use rayon::slice::ParallelSliceMut;
        idx.par_sort_unstable_by(cmp);
    } else {
        idx.sort_unstable_by(cmp);
    }
}

/// Weight of the start of a digit run in a [`NameKeys`] key: the weight every digit has, so that
/// a run against any other character compares as the digit does in [`natural_cmp`] (no other
/// character's weight lies among the ten digits').
const DIGIT_RUN: u32 = 0x100 + b'0' as u32;

/// Weight between the stem of a name and its extension in a [`NameKeys`] key. It stands below
/// every character weight so a name whose stem has ended stands before a longer stem that
/// carries on from the same letters. That is the order Explorer gives a parent document and
/// the documents named after it (issue 5526).
const STEM_END: u32 = 0;

/// Each name of a sort turned once into the weights [`natural_cmp`] would work out on every
/// comparison. WHY: a sort compares ~n·log₂ n pairs, and `natural_cmp` reads both names again
/// for each, folding case and parsing digit runs every time; 100,000 names took about 130 ms of a
/// frozen window (see `rebuild_after_sort` in the folder view). Made once, the weights are compared
/// as plain numbers: the same order in less time (100,000 names: 59 ms → 35 ms on a Windows 11
/// desktop, 129 ms → 62 ms on a 2-core Linux VM).
///
/// A key is one weight per character ([`rank`]), and a digit run is `[DIGIT_RUN, digits without
/// leading zeros + 1, each of those digits + 1, all digits + 1]`, which orders two runs as
/// `cmp_digits` does: by value, then the shorter run (fewer leading zeros) first.
struct NameKeys {
    /// Every key, end to end (one block, not one allocation per name: 100,000 of those took a
    /// quarter of the time).
    weights: Vec<u32>,
    /// By entry index: where its key starts in `weights` and how long it is; [`NO_KEY`] for the
    /// entries not being sorted. A small subset of a big folder keeps only its own spans, sorted
    /// by entry index, instead of a slot for every entry in the folder.
    spans: Spans,
    /// The characters themselves at the places of the weights the platform's collation orders
    /// (`OTHER` and above), which it must be asked with as `natural_cmp` asks it. Beside
    /// `weights`, and empty until a name holds such a character (a folder of Latin names never
    /// fills it).
    others: Vec<char>,
    collate: Option<fn(char, char) -> Ordering>,
    /// [`turkish`], read once for the whole sort instead of once per character in [`rank`].
    turkish: bool,
}

const NO_KEY: (u32, u32) = (u32::MAX, 0);

enum Spans {
    Dense(Vec<(u32, u32)>),
    Sparse(Vec<(u32, (u32, u32))>),
}

impl Spans {
    fn get(&self, i: u32) -> Option<(u32, u32)> {
        match self {
            Spans::Dense(v) => v.get(i as usize).copied(),
            Spans::Sparse(v) => v.binary_search_by_key(&i, |&(k, _)| k).ok().map(|at| v[at].1),
        }
    }
}

impl NameKeys {
    fn new(entries: &[Entry], idx: &[u32], collate: Option<fn(char, char) -> Ordering>) -> Self {
        // About twenty weights a name (its letters, the stem's end, a digit run's extra
        // weights): room for them made once, instead of the block doubling its way there.
        let sparse = idx.len().saturating_mul(32) < entries.len();
        let mut keys = NameKeys {
            weights: Vec::new(),
            spans: if sparse { Spans::Sparse(Vec::with_capacity(idx.len())) } else { Spans::Dense(vec![NO_KEY; entries.len()]) },
            others: Vec::new(),
            collate,
            turkish: turkish(),
        };
        if !spread(idx.len()) {
            keys.weights.reserve(idx.len().saturating_mul(20));
            for &i in idx {
                if let Some(e) = entries.get(i as usize) {
                    let span = keys.push_key(e.shown());
                    match &mut keys.spans {
                        Spans::Dense(v) => v[i as usize] = span,
                        Spans::Sparse(v) => v.push((i, span)),
                    }
                }
            }
            if let Spans::Sparse(v) = &mut keys.spans {
                v.sort_unstable_by_key(|&(k, _)| k);
            }
            return keys;
        }
        // a big folder: pieces made on all cores, then put end to end in their order
        use rayon::prelude::*;
        let turkish = keys.turkish;
        let pieces: Vec<(NameKeys, Vec<(u32, u32, u32)>)> = idx
            .par_chunks(KEY_PIECE)
            .map(|chunk| {
                let mut piece = NameKeys {
                    weights: Vec::with_capacity(chunk.len().saturating_mul(20)),
                    spans: Spans::Sparse(Vec::new()),
                    others: Vec::new(),
                    collate,
                    turkish,
                };
                let mut spans = Vec::with_capacity(chunk.len());
                for &i in chunk {
                    if let Some(e) = entries.get(i as usize) {
                        let (start, len) = piece.push_key(e.shown());
                        spans.push((i, start, len));
                    }
                }
                (piece, spans)
            })
            .collect();
        keys.weights.reserve(pieces.iter().map(|(p, _)| p.weights.len()).sum());
        for (piece, spans) in pieces {
            let base = keys.weights.len();
            if !piece.others.is_empty() {
                // (`others` stands beside `weights`, so it is lengthened to where this piece starts)
                keys.others.resize(base, '\0');
                keys.others.extend_from_slice(&piece.others);
            }
            keys.weights.extend_from_slice(&piece.weights);
            for (i, start, len) in spans {
                match &mut keys.spans {
                    Spans::Dense(v) => v[i as usize] = (base as u32 + start, len),
                    Spans::Sparse(v) => v.push((i, (base as u32 + start, len))),
                }
            }
        }
        if let Spans::Sparse(v) = &mut keys.spans {
            v.sort_unstable_by_key(|&(k, _)| k);
        }
        keys
    }

    fn push_key(&mut self, name: &str) -> (u32, u32) {
        let start = self.weights.len();
        let (stem, extension) = split_name(name);
        self.push_part(stem);
        self.weights.push(STEM_END);
        self.push_part(extension);
        (start as u32, (self.weights.len() - start) as u32)
    }

    fn push_digit_run(&mut self, run: &[u8]) {
        let zeros = run.iter().take_while(|&&d| d == b'0').count();
        self.weights.push(DIGIT_RUN);
        self.weights.push((run.len() - zeros) as u32 + 1);
        self.weights.extend(run[zeros..].iter().map(|&d| u32::from(d - b'0') + 1));
        self.weights.push(run.len() as u32 + 1);
    }

    fn push_part(&mut self, name: &str) {
        // A plain ASCII part is already in the spelling its order is taken from, so it needs
        // neither of `as_sorted`'s two scans for a character it cannot hold, nor a `char` at a
        // time: its bytes weigh what [`RANK_ASCII`] says, the Turkish capital I aside.
        if name.is_ascii() {
            let bytes = name.as_bytes();
            let mut at = 0;
            while at < bytes.len() {
                let b = bytes[at];
                if b.is_ascii_digit() {
                    let end = digit_end(bytes, at);
                    self.push_digit_run(&bytes[at..end]);
                    at = end;
                } else {
                    self.weights.push(if self.turkish && b == b'I' { RANK_TURKISH_I } else { RANK_ASCII[b as usize] });
                    at += 1;
                }
            }
            return;
        }
        let name = as_sorted(name);
        let mut name = &*name;
        while let Some(c) = name.chars().next() {
            if c.is_ascii_digit() {
                let end = digit_end(name.as_bytes(), 1);
                self.push_digit_run(&name.as_bytes()[..end]);
                name = &name[end..];
            } else {
                let w = rank(c);
                self.weights.push(w);
                if w >= OTHER && self.collate.is_some() {
                    self.others.resize(self.weights.len(), '\0');
                    self.others[self.weights.len() - 1] = c;
                }
                name = &name[c.len_utf8()..];
            }
        }
    }

    fn key(&self, i: u32) -> Option<(usize, &[u32])> {
        let (start, len) = self.spans.get(i)?;
        let start = start as usize;
        Some((start, self.weights.get(start..start + len as usize)?))
    }

    /// The order [`natural_cmp`] gives `a` and `b` (entries `x` and `y`).
    fn compare(&self, x: u32, y: u32, a: &Entry, b: &Entry) -> Ordering {
        let (Some((sa, ka)), Some((sb, kb))) = (self.key(x), self.key(y)) else {
            return natural_cmp_inner(self.collate, a.shown(), b.shown());
        };
        let by_weights = match ka.iter().zip(kb).position(|(p, q)| p != q) {
            Some(i) => {
                let (p, q) = (ka[i], kb[i]);
                // the same rule as `natural_cmp_inner`: only two characters the weights cannot place are the collation's
                let asked = if p >= OTHER && q >= OTHER { self.collated(sa + i, sb + i) } else { None };
                asked.unwrap_or(p.cmp(&q))
            }
            None => ka.len().cmp(&kb.len()),
        };
        // (names alike in every weight: their exact bytes, as `natural_cmp` breaks the tie)
        by_weights.then_with(|| a.shown().cmp(b.shown()))
    }

    fn collated(&self, at_a: usize, at_b: usize) -> Option<Ordering> {
        let (ca, cb) = (*self.others.get(at_a)?, *self.others.get(at_b)?);
        locale_order(self.collate, ca, cb)
    }
}

/// Sorts `idx` by the names at those places in `names`, in [`natural_cmp`]'s order, with each
/// name's key made once instead of comparing the names afresh at every step of the sort.
pub(crate) fn sort_by_names(names: &[&str], idx: &mut [u32]) {
    if idx.len() < 32 {
        idx.sort_by(|&a, &b| natural_cmp(names[a as usize], names[b as usize]));
        return;
    }
    let mut keys = NameKeys {
        weights: Vec::with_capacity(idx.len().saturating_mul(20)),
        spans: Spans::Sparse(Vec::new()),
        others: Vec::new(),
        collate: COLLATOR.get().copied(),
        turkish: turkish(),
    };
    let mut spans = vec![NO_KEY; names.len()];
    for &i in idx.iter() {
        if let Some(name) = names.get(i as usize) {
            spans[i as usize] = keys.push_key(name);
        }
    }
    keys.spans = Spans::Dense(spans);
    idx.sort_by(|&a, &b| {
        let (Some((sa, ka)), Some((sb, kb))) = (keys.key(a), keys.key(b)) else {
            return natural_cmp(names[a as usize], names[b as usize]);
        };
        let by_weights = match ka.iter().zip(kb).position(|(p, q)| p != q) {
            Some(i) => {
                let (p, q) = (ka[i], kb[i]);
                let asked = if p >= OTHER && q >= OTHER { keys.collated(sa + i, sb + i) } else { None };
                asked.unwrap_or(p.cmp(&q))
            }
            None => ka.len().cmp(&kb.len()),
        };
        by_weights.then_with(|| names[a as usize].cmp(names[b as usize]))
    });
}

/// How many keys come after the first one in a sort by several columns (so four columns at most).
pub const MAX_THEN: usize = 3;

/// The keys that break a tie of the [`SortSpec`]'s own key, in order (Shift+click on more column
/// headers in Details). A separate small value, not a field of `SortSpec`: that struct is built
/// by field in the Mac app and elsewhere, and a new field would break those. Only keys an entry
/// alone can answer are kept (no tag or path: they need ranks made beforehand), each once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct SortThen {
    keys: [Option<(SortKey, SortDir)>; MAX_THEN],
}

impl SortThen {
    pub const NONE: SortThen = SortThen { keys: [None; MAX_THEN] };

    /// Builds from a list (a saved layout): keys that cannot be a second key, repeats and the
    /// ones past the limit are dropped. `first` is the spec's own key, which is never repeated.
    pub fn from_list(first: SortKey, list: &[(SortKey, SortDir)]) -> SortThen {
        let mut out = SortThen::NONE;
        let mut n = 0;
        for &(k, d) in list {
            if k.needs_ranks() || k == first || out.position(k).is_some() || n == MAX_THEN {
                continue;
            }
            out.keys[n] = Some((k, d));
            n += 1;
        }
        out
    }

    pub fn is_empty(&self) -> bool {
        self.keys[0].is_none()
    }

    pub fn len(&self) -> usize {
        self.keys.iter().flatten().count()
    }

    pub fn to_list(&self) -> Vec<(SortKey, SortDir)> {
        self.keys.iter().flatten().copied().collect()
    }

    fn position(&self, key: SortKey) -> Option<usize> {
        self.keys.iter().position(|k| k.is_some_and(|(x, _)| x == key))
    }
}

impl SortSpec {
    /// Where `key` stands in the sort: `Some((0, dir))` for the spec's own key, `Some((1, dir))` for
    /// the first of `then`, and so on; `None` when it does not sort. The header draws its arrow
    /// and its number from this.
    pub fn place_of(&self, then: &SortThen, key: SortKey) -> Option<(usize, SortDir)> {
        if self.key == key {
            return Some((0, self.dir));
        }
        then.position(key).map(|i| (i + 1, then.keys[i].map_or(SortDir::Asc, |(_, d)| d)))
    }

    /// Shift+click on a header: a key already sorting flips its direction (the first key too), a new
    /// one becomes the next key, starting the way a plain click would start it. With the list full
    /// the last extra key is replaced. A key that cannot be a second key (tag, path) acts as a
    /// plain click.
    pub fn shift_toggled(self, then: SortThen, key: SortKey) -> (SortSpec, SortThen) {
        if key.needs_ranks() || self.key.needs_ranks() {
            return (self.toggled(key), SortThen::NONE);
        }
        if key == self.key {
            return (Self { dir: self.dir.flip(), ..self }, then);
        }
        let mut then = then;
        if let Some(i) = then.position(key) {
            then.keys[i] = then.keys[i].map(|(k, d)| (k, d.flip()));
            return (self, then);
        }
        let dir = self.toggled(key).dir;
        let slot = then.keys.iter().position(|k| k.is_none()).unwrap_or(MAX_THEN - 1);
        then.keys[slot] = Some((key, dir));
        (self, then)
    }

    /// [`compare`](Self::compare) with the keys of `then` breaking ties of the spec's own key, in
    /// order. Folders-first (or files-first) stays above every key. Entries equal in all keys are
    /// ordered by name, ascending, so the order is the same on every sort. With `then` empty this
    /// is `compare`.
    pub fn compare_then(&self, then: &SortThen, a: &Entry, b: &Entry) -> Ordering {
        self.compare_then_with(then, a, b, || natural_cmp(a.shown(), b.shown()))
    }

    /// [`compare_then`](Self::compare_then) with the order of the two names handed in, so a
    /// sort of several keys makes each name's key once too (see [`NameKeys`]).
    #[inline]
    fn compare_then_with(&self, then: &SortThen, a: &Entry, b: &Entry, names: impl Fn() -> Ordering) -> Ordering {
        self.compare_then_with_when(folders_first_by_name_only(), then, a, b, names)
    }

    #[inline]
    fn compare_then_with_when(&self, by_name_only: bool, then: &SortThen, a: &Entry, b: &Entry, names: impl Fn() -> Ordering) -> Ordering {
        if then.is_empty() {
            return self.compare_with_when(by_name_only, a, b, &names);
        }
        let mut o = self.compare_key_with_when(by_name_only, a, b, &names);
        for (key, dir) in then.keys.iter().flatten() {
            if o != Ordering::Equal {
                return o;
            }
            // (no folder preference here: it was applied by the first comparison)
            let next = SortSpec { key: *key, dir: *dir, dirs_first: false, files_first: false };
            o = next.compare_key_with_when(by_name_only, a, b, &names);
        }
        if o == Ordering::Equal && self.key != SortKey::Name && then.position(SortKey::Name).is_none() { names() } else { o }
    }

    /// [`sort_indices`](Self::sort_indices) with `then`. For a key that needs ranks the chain is
    /// not used (see [`shift_toggled`](Self::shift_toggled): such a spec has none).
    pub fn sort_indices_then(&self, then: &SortThen, entries: &[Entry], idx: &mut [u32]) {
        if then.is_empty() || self.key.needs_ranks() {
            return self.sort_indices(entries, idx);
        }
        // A date usually settles the order before the name, even inside a type or sync group.
        let by_date = matches!(self.key, SortKey::Modified | SortKey::Created)
            || (self.key != SortKey::Name && matches!(then.keys[0], Some((SortKey::Modified | SortKey::Created, _))));
        let (spec, by_name_only) = (*self, folders_first_by_name_only());
        if by_date || (!spec.names_decide() && then.position(SortKey::Name).is_none()) {
            sort_big(idx, |&x, &y| {
                let (a, b) = (&entries[x as usize], &entries[y as usize]);
                spec.compare_then_with_when(by_name_only, then, a, b, || natural_cmp(a.shown(), b.shown()))
            });
            return;
        }
        let keys = NameKeys::new(entries, idx, COLLATOR.get().copied());
        sort_big(idx, |&x, &y| {
            let (a, b) = (&entries[x as usize], &entries[y as usize]);
            spec.compare_then_with_when(by_name_only, then, a, b, || keys.compare(x, y, a, b))
        });
    }
}

/// The platform's own order for two characters, once a platform crate has installed it (see
/// [`set_char_collator`]).
static COLLATOR: OnceLock<fn(char, char) -> Ordering> = OnceLock::new();

/// Gives name sorting the user's collation for the characters the weights below cannot place: on
/// a zh-CN Windows that is pinyin (白菜 before 苹果, as Explorer has it), on a Japanese one kana
/// among themselves. It orders those characters among themselves, never against a character the
/// weights already place: one source of order per pair, or three names can cycle and
/// `sort_unstable_by` may panic on a comparison that is not a total order. Installed once at
/// startup; where no platform installs one (tests, macOS for now) those characters keep code
/// point order.
pub fn set_char_collator(collate: fn(char, char) -> Ordering) {
    let _ = COLLATOR.set(collate);
}

/// Explorer-like "logical" comparison: case-insensitive, digit runs compared numerically
/// ("file2" < "file10"). Allocation-free on the ASCII path, which is the one a big folder takes
/// ~n·log n times; a character the weights cannot place pays a lookup (the platform's collator
/// caches its key).
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    natural_cmp_inner(COLLATOR.get().copied(), a, b)
}

/// [`natural_cmp`] with the collation handed in: a platform crate's tests sort through their own
/// without installing it for every other test in the process (see the Turkish note below).
pub fn natural_cmp_with(collate: fn(char, char) -> Ordering, a: &str, b: &str) -> Ordering {
    natural_cmp_inner(Some(collate), a, b)
}

fn natural_cmp_inner(collate: Option<fn(char, char) -> Ordering>, a: &str, b: &str) -> Ordering {
    // The stem decides before the extension. Explorer puts a parent document before
    // the documents named after it because the shorter stem has ended where the longer
    // stem carries on. Reading the whole name at once compared the next letter of the
    // longer stem with the dot of the shorter name and sent the parent document last
    // (issue 5526).
    let (a_stem, a_extension) = split_name(a);
    let (b_stem, b_extension) = split_name(b);
    natural_cmp_part(collate, a_stem, b_stem)
        .then_with(|| natural_cmp_part(collate, a_extension, b_extension))
        .then_with(|| a.cmp(b))
}

/// The stem and the extension of a name. The extension starts at the last dot of the last
/// path part. A dot at the start of that part belongs to the stem so a name such as
/// .gitignore keeps its whole stem. A name with no such dot has an empty extension.
/// What stands after the dot of a version number is no extension: "1.10" and "1.9.1" are compared
/// whole, or the stems "1" and "1.9" would put 1.10 before 1.9.1.
fn split_name(name: &str) -> (&str, &str) {
    let Some(dot) = name.rfind('.') else { return (name, "") };
    if dot == 0 || matches!(name.as_bytes()[dot - 1], b'/' | b'\\') || !is_extension(&name[dot + 1..]) {
        return (name, "");
    }
    (&name[..dot], &name[dot + 1..])
}

/// Letters and digits that begin with a letter ("docx", "mp4"), and the few known extensions that begin with a digit. Not "10",
/// "3-beta" or "1b" (the end of a version number), nor " Smith".
fn is_extension(ext: &str) -> bool {
    const FROM_A_DIGIT: [&str; 6] = ["7z", "3gp", "3g2", "3ds", "3mf", "3dm"];
    (ext.starts_with(char::is_alphabetic) && ext.chars().all(char::is_alphanumeric)) || FROM_A_DIGIT.iter().any(|e| ext.eq_ignore_ascii_case(e))
}

/// `part` with every letter and the separate marks written after it as one character, which [`rank`] and the collation know. A Mac
/// writes names the other way (é as e and U+0301), and the lone accent weighed more than any letter: "Résumé" copied from a Mac
/// stood after "Rezept" (issue #8548).
fn composed(part: &str) -> Cow<'_, str> {
    use unicode_normalization::{IsNormalized, UnicodeNormalization as _, is_nfc_quick};
    if part.is_ascii() || is_nfc_quick(part.chars()) == IsNormalized::Yes { Cow::Borrowed(part) } else { Cow::Owned(part.nfc().collect()) }
}

/// `part` with the German sharp s as the two letters it is sorted as: alone it stood after z, so "Fußball" came after "Futter"
/// (issue #8549).
fn sharp_s_as_two(part: &str) -> Cow<'_, str> {
    const SHARP_S: [char; 2] = ['ß', 'ẞ'];
    if part.is_ascii() || !part.contains(SHARP_S) { Cow::Borrowed(part) } else { Cow::Owned(part.replace(SHARP_S, "ss")) }
}

/// `part` in the spelling its order is taken from: see [`composed`] and [`sharp_s_as_two`].
fn as_sorted(part: &str) -> Cow<'_, str> {
    match composed(part) {
        Cow::Borrowed(p) => sharp_s_as_two(p),
        Cow::Owned(p) => Cow::Owned(sharp_s_as_two(&p).into_owned()),
    }
}

/// One part of a name in [`natural_cmp`] order. Parts that weigh the same compare equal
/// here. The whole name breaks that tie once both parts have had their say.
fn natural_cmp_part(collate: Option<fn(char, char) -> Ordering>, a: &str, b: &str) -> Ordering {
    if a.is_ascii() && b.is_ascii() {
        return natural_ascii(a.as_bytes(), b.as_bytes());
    }
    let (a, b) = (&*as_sorted(a), &*as_sorted(b));
    let mut ai = a.char_indices().peekable();
    let mut bi = b.char_indices().peekable();
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some((ia, ca)), Some((ib, cb))) => {
                if ca.is_ascii_digit() && cb.is_ascii_digit() {
                    let ea = digit_end(a.as_bytes(), ia);
                    let eb = digit_end(b.as_bytes(), ib);
                    let o = cmp_digits(&a.as_bytes()[ia..ea], &b.as_bytes()[ib..eb]);
                    if o != Ordering::Equal {
                        return o;
                    }
                    while ai.peek().is_some_and(|(i, _)| *i < ea) {
                        ai.next();
                    }
                    while bi.peek().is_some_and(|(i, _)| *i < eb) {
                        bi.next();
                    }
                } else {
                    let (la, lb) = (rank(ca), rank(cb));
                    if la != lb {
                        // One source of order for this pair: the weights decide every character
                        // they can place, and the collation only those they cannot, among
                        // themselves (issue 1071). Asking it about a pair the weights also have
                        // an opinion on lets the two disagree, and a < b < c < a is not a total
                        // order — `sort_unstable_by` may panic on one.
                        if la >= OTHER && lb >= OTHER {
                            if let Some(order) = locale_order(collate, ca, cb) {
                                return order;
                            }
                        }
                        return la.cmp(&lb);
                    }
                    ai.next();
                    bi.next();
                }
            }
        }
    }
}

/// The collation's answer for two characters, when it has one to give. Only characters the
/// weights cannot place reach it (see `rank`), so its order never has to agree with theirs.
fn locale_order(collate: Option<fn(char, char) -> Ordering>, a: char, b: char) -> Option<Ordering> {
    let order = collate?(a, b);
    (order != Ordering::Equal).then_some(order)
}

fn digit_end(s: &[u8], mut i: usize) -> usize {
    while i < s.len() && s[i].is_ascii_digit() {
        i += 1;
    }
    i
}

/// Numeric comparison of two digit runs of any length (no overflow), then shorter run first.
fn cmp_digits(x: &[u8], y: &[u8]) -> Ordering {
    let tx = &x[x.iter().take_while(|&&c| c == b'0').count()..];
    let ty = &y[y.iter().take_while(|&&c| c == b'0').count()..];
    tx.len().cmp(&ty.len()).then_with(|| tx.cmp(ty)).then_with(|| x.len().cmp(&y.len()))
}

fn natural_ascii(a: &[u8], b: &[u8]) -> Ordering {
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        let (ca, cb) = (a[i], b[j]);
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let (ea, eb) = (digit_end(a, i), digit_end(b, j));
            let o = cmp_digits(&a[i..ea], &b[j..eb]);
            if o != Ordering::Equal {
                return o;
            }
            i = ea;
            j = eb;
        } else {
            if ca != cb {
                let order = rank(ca as char).cmp(&rank(cb as char));
                if order != Ordering::Equal {
                    return order;
                }
            }
            i += 1;
            j += 1;
        }
    }
    (a.len() - i).cmp(&(b.len() - j))
}

static FOLDERS_FIRST_BY_NAME_ONLY: AtomicBool = AtomicBool::new(false);

/// Folders stand apart from the files only in a list sorted by name (or by folder): sorted by a date, the size, the type or another
/// column they are mixed, so that the newest file is at the top (Settings, issue 5641). For the whole process, not a part of
/// [`SortSpec`]: a folder's remembered order stays as it is and counts again as soon as the list is sorted by name.
pub fn set_folders_first_by_name_only(on: bool) {
    FOLDERS_FIRST_BY_NAME_ONLY.store(on, AtomicOrdering::Relaxed);
}

/// Whether layouts should keep folders apart only when sorting by name or path.
pub fn folders_first_by_name_only() -> bool {
    FOLDERS_FIRST_BY_NAME_ONLY.load(AtomicOrdering::Relaxed)
}

static TURKISH: AtomicBool = AtomicBool::new(false);

/// First weight of a character the table above has no place for: every character it can place
/// sorts below this, so a pair above it is the collation's and a pair straddling it is the
/// weights' (see `natural_cmp_inner`).
const OTHER: u32 = 0x10000;

/// Turkish collation: capital `I` is the capital of dotless `ı` (as Explorer sorts on Turkish
/// Windows). Set once at startup from the user locale.
pub fn set_turkish_collation(on: bool) {
    TURKISH.store(on, AtomicOrdering::Relaxed);
}

pub(crate) fn turkish() -> bool {
    TURKISH.load(AtomicOrdering::Relaxed)
}

/// Uppercase. On a Turkish locale, words that are visibly Turkish (contain ç ğ ı ö ş ü or
/// their capitals, or İ) use Turkish rules (i → İ); other words — English file names such as
/// "windows", "readme" — use standard rules, so they don't turn into "WİNDOWS".
pub fn upper(s: &str) -> String {
    upper_with(s, turkish())
}

/// Lowercase; see `upper` for when Turkish rules (I → ı) apply. İ always becomes plain i.
pub fn lower(s: &str) -> String {
    lower_with(s, turkish())
}

fn is_turkish_word(w: &str) -> bool {
    w.chars().any(|c| matches!(c, 'ç' | 'ğ' | 'ı' | 'ö' | 'ş' | 'ü' | 'Ç' | 'Ğ' | 'İ' | 'Ö' | 'Ş' | 'Ü'))
}

/// Applies `f(word, turkish_rules, out)` to each alphanumeric run, keeping separators as they
/// are. The word is a slice of the input and `f` writes straight into the output: building a
/// string for the word and another for every character in it was most of a case change.
fn map_words(s: &str, turkish: bool, mut f: impl FnMut(&str, bool, &mut String)) -> String {
    let mut out = String::with_capacity(s.len());
    let mut start = None;
    for (i, c) in s.char_indices() {
        if c.is_alphanumeric() {
            start.get_or_insert(i);
        } else {
            if let Some(from) = start.take() {
                let word = &s[from..i];
                f(word, turkish && is_turkish_word(word), &mut out);
            }
            out.push(c);
        }
    }
    if let Some(from) = start {
        let word = &s[from..];
        f(word, turkish && is_turkish_word(word), &mut out);
    }
    out
}

fn push_upper(out: &mut String, c: char, tr: bool) {
    match c {
        'i' if tr => out.push('İ'),
        'ı' => out.push('I'),
        _ if c.is_ascii() => out.push(c.to_ascii_uppercase()),
        _ => out.extend(c.to_uppercase()),
    }
}

fn push_lower(out: &mut String, c: char, tr: bool) {
    match c {
        'I' if tr => out.push('ı'),
        'İ' => out.push('i'),
        _ if c.is_ascii() => out.push(c.to_ascii_lowercase()),
        _ => out.extend(c.to_lowercase()),
    }
}

fn upper_with(s: &str, turkish: bool) -> String {
    map_words(s, turkish, |w, tr, out| {
        for c in w.chars() {
            push_upper(out, c, tr);
        }
    })
}

fn lower_with(s: &str, turkish: bool) -> String {
    map_words(s, turkish, |w, tr, out| {
        for c in w.chars() {
            push_lower(out, c, tr);
        }
    })
}

/// "hELLO wORLD-foo" → "Hello World-Foo", with the same per-word Turkish rule.
pub fn title(s: &str) -> String {
    title_with(s, turkish())
}

/// The apostrophes a word can keep (straight and curly).
fn is_apostrophe(c: char) -> bool {
    matches!(c, '\'' | '\u{2019}')
}

/// Title Case of one word that may hold apostrophes (issues 1919, 1924): the part after an
/// apostrophe is only joined to the word when it is a contraction or possessive ending (s, t, d,
/// m, re, ve, ll, am, i, n), so "Life's" stays "Life's" and "ma'am" is not "Ma'Am". Any other part
/// starts a new word, which keeps the capital of a name: "O'Brien", "D'Angelo".
///
/// On a Turkish locale the endings Turkish writes after a name are joined too: "Ankara'dan", "Ayşe'nin", "A'dan Z'ye".
fn title_word(w: &str, turkish: bool) -> String {
    const JOINED: [&str; 10] = ["s", "t", "d", "m", "re", "ve", "ll", "am", "i", "n"];
    const TURKISH_ENDINGS: &[&str] = &[
        "a", "e", "ı", "i", "u", "ü", "ya", "ye", "yı", "yi", "yu", "yü", "na", "ne", "nı", "ni", "nu", "nü",
        "da", "de", "ta", "te", "nda", "nde", "dan", "den", "tan", "ten", "ndan", "nden", "daki", "deki", "taki", "teki", "ndaki", "ndeki", "dakiler", "dekiler", "takiler", "tekiler",
        "ın", "in", "un", "ün", "nın", "nin", "nun", "nün", "la", "le", "yla", "yle", "ca", "ce", "ça", "çe", "lı", "li", "lu", "lü", "ki",
        "lar", "ler", "lara", "lere", "ları", "leri", "ların", "lerin", "larda", "lerde", "lardan", "lerden",
    ];
    let tr = turkish && is_turkish_word(w);
    let mut out = String::with_capacity(w.len());
    let mut rest = w;
    let mut first = true;
    loop {
        let (part, tail) = match rest.find(is_apostrophe) {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, ""),
        };
        let joined = !first && JOINED.iter().any(|e| part.eq_ignore_ascii_case(e));
        // (a capital I in an ending may be either i: the vowel before it says which, "ANKARA'NIN" is "Ankara'nın" and "AYŞE'NIN" "Ayşe'nin")
        let ending = |before: &str| {
            let back = before.chars().rev().find(|c| "aeıioöuüAEIİOÖUÜ".contains(*c)).is_some_and(|c| "aıouAIOU".contains(c));
            // the ending as it would be written, compared without building it first
            [back, !back].into_iter().find_map(|dotless| {
                TURKISH_ENDINGS.iter().copied().find(|e| {
                    let mut want = e.chars();
                    part.chars().all(|c| {
                        let c = match c {
                            'I' if dotless => 'ı',
                            'İ' => 'i',
                            _ => c,
                        };
                        c.to_lowercase().all(|l| want.next() == Some(l))
                    }) && want.next().is_none()
                })
            })
        };
        let mut cs = part.chars();
        if joined {
            for c in cs {
                push_lower(&mut out, c, tr);
            }
        } else if let Some(ending) = (!first && turkish).then(|| ending(&w[..w.len() - rest.len()])).flatten() {
            out.push_str(ending);
        } else if let Some(f) = cs.next() {
            push_upper(&mut out, f, tr);
            for c in cs {
                push_lower(&mut out, c, tr);
            }
        }
        let Some(apos) = tail.chars().next() else { break };
        out.push(apos);
        rest = &tail[apos.len_utf8()..];
        first = false;
    }
    out
}

fn title_with(s: &str, turkish: bool) -> String {
    use unicode_normalization::char::is_combining_mark;
    let mut out = String::with_capacity(s.len());
    // the word being gathered, as a slice of the input; its last character is kept beside it
    let mut start = None;
    let mut last = None;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        // an apostrophe between two letters belongs to the word, so the part after it can be judged
        let in_word = c.is_alphanumeric()
            || (is_combining_mark(c) && last.is_some_and(|p: char| p.is_alphabetic() || is_combining_mark(p)))
            || (is_apostrophe(c) && start.is_some() && chars.peek().is_some_and(|(_, n)| n.is_alphanumeric()));
        if in_word {
            start.get_or_insert(i);
            last = Some(c);
        } else {
            if let Some(from) = start.take() {
                out.push_str(&title_word(&s[from..i], turkish));
            }
            last = None;
            out.push(c);
        }
    }
    if let Some(from) = start {
        out.push_str(&title_word(&s[from..], turkish));
    }
    out
}

/// What [`rank`] gives each ASCII character, worked out once: a name's key is made a character
/// at a time, and the branchy way through `rank` (and its read of the Turkish setting) was paid
/// for every one of them. The Turkish capital I is the one character whose weight depends on
/// that setting, so it stands apart.
const RANK_ASCII: [u32; 128] = {
    let mut table = [0; 128];
    let mut at = 0;
    while at < 128 {
        let l = (at as u8).to_ascii_lowercase();
        table[at] = match l {
            b'a'..=b'z' => 0x1000 + (l - b'a') as u32 * 4,
            b'0'..=b'9' => 0x100 + l as u32,
            _ => l as u32,
        };
        at += 1;
    }
    table
};

/// The weight of a capital `I` on a Turkish locale: the dotless ı, just before i (see [`rank`]).
const RANK_TURKISH_I: u32 = 0x1000 + (b'i' - b'a') as u32 * 4 - 2;

/// Case-insensitive sort weight of a character (two digits are compared as numbers before this is asked).
/// - Punctuation and symbols (ASCII) before digits and letters, as in Explorer. WHY the digits have a weight of their own (issue
///   315): by code point `_` and the other signs after `9` (`: ; = @ [ ] ^ { } ~`) came after the digits, so "_test" stood below
///   "1_test" where Explorer has it on top.
/// - Digits, then letters.
/// - Latin letters in alphabet order, with the Turkish letters right after their base letter
///   (c ç d … g ğ h ı i … o ö p … s ş t u ü v) instead of after `z` by code point.
/// - Everything else after, by code point — or, where a collation is installed
///   ([`set_char_collator`]), in the collation's order among themselves. These are the characters
///   whose place in the alphabet a code point cannot name (Han, kana, accented Latin).
#[inline]
fn rank(c: char) -> u32 {
    // The table above already holds every ASCII weight; the branches below are for the rest.
    // (`natural_cmp` and a mixed name's key still weigh their ASCII characters through here.)
    if c.is_ascii() {
        return if c == 'I' && TURKISH.load(AtomicOrdering::Relaxed) { RANK_TURKISH_I } else { RANK_ASCII[c as usize] };
    }
    const LETTERS: u32 = 0x1000;
    const DIGITS: u32 = 0x100;
    let r = |b: char| LETTERS + (b as u32 - 'a' as u32) * 4;
    let c = match c {
        'I' if TURKISH.load(AtomicOrdering::Relaxed) => 'ı',
        'İ' => 'i',
        _ => c,
    };
    let l = if c.is_ascii() { c.to_ascii_lowercase() } else { c.to_lowercase().next().unwrap_or(c) };
    match l {
        'a'..='z' => r(l),
        '0'..='9' => DIGITS + l as u32,
        'ç' => r('c') + 2,
        'ğ' => r('g') + 2,
        'ı' => r('i') - 2,
        'ö' => r('o') + 2,
        'ş' => r('s') + 2,
        'ü' => r('u') + 2,
        _ if l.is_ascii() => l as u32,
        _ => match latin_base(l) {
            Some(b) => r(b),
            None => OTHER + l as u32,
        },
    }
}

/// The letter an accented Latin letter is written on (`l` in lower case): á, ă, â, ạ are an a, đ a d, ơ an o, ư a u, é an e. Such a
/// name sorts by its letters, as Explorer sorts it, where the weights above put every one of them after z (Vietnamese names,
/// Discord, 2026-12-20; French and German names the same). The Turkish letters keep their own places above. `None` for anything
/// else, which the collation orders.
pub(crate) fn latin_base(l: char) -> Option<char> {
    match l as u32 {
        // Vietnamese: the block of letters with a tone mark (Ạ U+1EA0 to ỹ U+1EF9) runs a, e, i, o, u, y in order
        0x1EA0..=0x1EB7 => Some('a'),
        0x1EB8..=0x1EC7 => Some('e'),
        0x1EC8..=0x1ECB => Some('i'),
        0x1ECC..=0x1EE3 => Some('o'),
        0x1EE4..=0x1EF1 => Some('u'),
        0x1EF2..=0x1EF9 => Some('y'),
        // Latin-1 Supplement and Latin Extended-A, grouped by the letter they are written on
        0x00E0..=0x00E5 | 0x0101 | 0x0103 | 0x0105 => Some('a'),
        0x0107 | 0x0109 | 0x010B | 0x010D => Some('c'),
        0x00F0 | 0x010F | 0x0111 => Some('d'),
        0x00E8..=0x00EB | 0x0113 | 0x0115 | 0x0117 | 0x0119 | 0x011B => Some('e'),
        0x011D | 0x0121 | 0x0123 => Some('g'),
        0x0125 | 0x0127 => Some('h'),
        0x00EC..=0x00EF | 0x0129 | 0x012B | 0x012D | 0x012F => Some('i'),
        0x0135 => Some('j'),
        0x0137 => Some('k'),
        0x013A | 0x013C | 0x013E | 0x0140 | 0x0142 => Some('l'),
        0x00F1 | 0x0144 | 0x0146 | 0x0148..=0x0149 => Some('n'),
        0x00F2..=0x00F5 | 0x00F8 | 0x014D | 0x014F | 0x0151 | 0x01A1 => Some('o'),
        0x0155 | 0x0157 | 0x0159 => Some('r'),
        0x015B | 0x015D | 0x0161 => Some('s'),
        0x0163 | 0x0165 | 0x0167 => Some('t'),
        0x00F9..=0x00FB | 0x0169 | 0x016B | 0x016D | 0x016F | 0x0171 | 0x0173 | 0x01B0 => Some('u'),
        0x0175 => Some('w'),
        0x00FD | 0x00FF | 0x0177 => Some('y'),
        0x017A | 0x017C | 0x017E => Some('z'),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::EntryKind;

    #[test]
    fn an_accented_latin_letter_sorts_by_its_letter_not_after_z() {
        // every accented letter of the groups maps to its base, and only those do
        for (letters, base) in [
            ("àáâãäåāăą", 'a'),
            ("ćĉċč", 'c'),
            ("ðďđ", 'd'),
            ("èéêëēĕėęě", 'e'),
            ("ĝġģ", 'g'),
            ("ĥħ", 'h'),
            ("ìíîïĩīĭį", 'i'),
            ("ĵ", 'j'),
            ("ķ", 'k'),
            ("ĺļľŀł", 'l'),
            ("ñńņňŉ", 'n'),
            ("òóôõøōŏőơ", 'o'),
            ("ŕŗř", 'r'),
            ("śŝš", 's'),
            ("ţťŧ", 't'),
            ("ùúûũūŭůűųư", 'u'),
            ("ŵ", 'w'),
            ("ýÿŷ", 'y'),
            ("źżž", 'z'),
        ] {
            for c in letters.chars() {
                assert_eq!(latin_base(c), Some(base), "{c:?}");
            }
        }
        for (range, base) in [
            (0x1EA0..=0x1EB7u32, 'a'),
            (0x1EB8..=0x1EC7, 'e'),
            (0x1EC8..=0x1ECB, 'i'),
            (0x1ECC..=0x1EE3, 'o'),
            (0x1EE4..=0x1EF1, 'u'),
            (0x1EF2..=0x1EF9, 'y'),
        ] {
            for cp in range {
                let c = char::from_u32(cp).unwrap();
                assert_eq!(latin_base(c), Some(base), "{c:?}");
            }
        }
        assert_eq!(latin_base('Ω'), None);
        assert_eq!(latin_base('ß'), None);
        // Vietnamese (Discord, 2026-12-20), with a French one among them: each by the letter it is written on
        let mut v = vec!["Zoo", "bình", "ăn", "an", "đá", "dê", "ước", "uống", "ơi", "ở", "éclair", "em"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, vec!["an", "ăn", "bình", "đá", "dê", "éclair", "em", "ở", "ơi", "ước", "uống", "Zoo"]);
        assert_eq!(natural_cmp("Ạn", "b"), Ordering::Less);
        assert_eq!(natural_cmp("Đà Nẵng", "Dz"), Ordering::Less);
        assert_eq!(natural_cmp("Ỹ", "z"), Ordering::Less);
        // the Turkish letters keep their places
        assert_eq!(natural_cmp("çay", "cz"), Ordering::Greater);
        // still a total order: a list of every letter of the Vietnamese block sorts without a panic and the same both ways
        let all: Vec<String> = (0x1EA0u32..=0x1EF9).filter_map(char::from_u32).map(|c| format!("{c}x")).chain(["ax".into(), "zx".into()]).collect();
        let mut fwd = all.clone();
        fwd.sort_by(|a, b| natural_cmp(a, b));
        let mut back: Vec<String> = all.into_iter().rev().collect();
        back.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(fwd, back);
        assert_eq!(fwd.last().map(String::as_str), Some("zx"));
    }

    #[test]
    fn a_name_from_a_mac_sorts_like_the_same_name_typed_on_windows() {
        // a Mac writes é as e and a separate accent, a Korean syllable as its letters, が as か and its mark (#8548)
        let mut v = vec!["Rezept", "Re\u{301}sume\u{301}", "Rest", "E\u{301}cole", "Zoo", "Edel", "U\u{308}ber", "Uhr", "Uwe"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, vec!["E\u{301}cole", "Edel", "Rest", "Re\u{301}sume\u{301}", "Rezept", "Uhr", "Uwe", "U\u{308}ber", "Zoo"]);
        assert_eq!(natural_cmp("\u{1100}\u{1161}\u{1102}\u{1161}", "나비"), Ordering::Less, "가나 stands before 나비");
        assert_eq!(natural_cmp("か\u{3099}くせい", "きもち"), Ordering::Less, "がくせい stands before きもち");
        // the two spellings stand side by side and are still told apart
        assert_eq!(natural_cmp("Re\u{301}sume\u{301} 2.docx", "Résumé 10.docx"), Ordering::Less);
        assert_ne!(natural_cmp("Re\u{301}sume\u{301}.docx", "Résumé.docx"), Ordering::Equal);
        // a sorted folder has the same order
        let entries: Vec<Entry> = ["Zoo.txt", "Re\u{301}sume\u{301}.txt", "Rezept.txt", "Rest.txt"].iter().map(|n| e(n, EntryKind::File, 0, 0)).collect();
        let mut idx: Vec<u32> = (0..4).collect();
        SortSpec::default().sort_indices(&entries, &mut idx);
        assert_eq!(idx, vec![3, 1, 2, 0]);
    }

    #[test]
    fn a_german_sharp_s_sorts_as_two_s_not_after_z() {
        // the order of the Unicode collation (#8549)
        let mut v = vec!["Futter", "Fuzzy", "Fußball", "Fussel", "Fuchs", "Straße", "Strauch", "Strand", "Zug", "Masten", "Maße", "Masse"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, vec!["Fuchs", "Fußball", "Fussel", "Futter", "Fuzzy", "Masse", "Maße", "Masten", "Strand", "Straße", "Strauch", "Zug"]);
        assert_eq!(natural_cmp("STRAẞE 2", "Straße 10"), Ordering::Less, "the capital one too");
        // a sorted folder has the same order
        let entries: Vec<Entry> = ["Futter.jpg", "Fußball.jpg", "Fussel.jpg"].iter().map(|n| e(n, EntryKind::File, 0, 0)).collect();
        let mut idx: Vec<u32> = (0..3).collect();
        SortSpec::default().sort_indices(&entries, &mut idx);
        assert_eq!(idx, vec![1, 2, 0]);
    }

    #[test]
    fn natural_order() {
        let mut v = vec!["file10", "File2", "file1", "a", "B", "file02"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, vec!["a", "B", "file1", "File2", "file02", "file10"]);
        // non-ASCII path agrees with the ASCII fast path
        let mut t = vec!["dosya10", "Çalışma2", "dosya2", "çalışma10", "Dosya1"];
        t.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(t, vec!["Çalışma2", "çalışma10", "Dosya1", "dosya2", "dosya10"]);
        assert_eq!(natural_cmp("x99999999999999999999999", "x100000000000000000000000"), Ordering::Less);
        // Turkish letters next to their base letter, not after z
        let mut tr = vec!["Zebra", "Çanta", "Dosya", "Ceket", "Şeker", "Su", "Tuz", "Ödev", "Ov", "Üzüm", "Uçak", "Vazo", "ılık", "iki", "hava", "ğ", "h"];
        tr.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(tr, vec!["Ceket", "Çanta", "Dosya", "ğ", "h", "hava", "ılık", "iki", "Ov", "Ödev", "Su", "Şeker", "Tuz", "Uçak", "Üzüm", "Vazo", "Zebra"]);
        // Turkish case rules only when enabled
        // (explicit flag: tests must not flip the global while others run in parallel)
        // Turkish words get Turkish rules, English-looking words standard ones
        assert_eq!(upper_with("işlem ılık windows", true), "İŞLEM ILIK WINDOWS");
        assert_eq!(lower_with("İZMİR WINDOWS README", true), "izmir windows readme");
        assert_eq!(upper_with("istanbul", false), "ISTANBUL");
        assert_eq!(title_with("şİMDİ readME", true), "Şimdi Readme");
        // consistent total order between the ASCII fast path and the general path
        let words = ["a", "B", "_x", "ç", "c", "I", "ı", "i", "İ", "z", "10", "9", "~", "é", "e"];
        for x in words {
            for y in words {
                assert_eq!(natural_cmp(x, y), natural_cmp(y, x).reverse(), "{x} {y}");
            }
        }
    }

    #[test]
    fn the_collation_orders_the_scripts_the_weights_only_know_by_code_point() {
        // a stand-in for Windows' CompareStringEx: the pinyin order of these four
        fn pinyin(a: char, b: char) -> Ordering {
            let weight = |c| match c {
                '白' => 0,
                '大' => 1,
                '电' => 2,
                '苹' => 3,
                _ => 4,
            };
            weight(a).cmp(&weight(b))
        }
        let mut v = vec!["苹果", "白菜", "大米", "电脑"];
        v.sort_by(|a, b| natural_cmp_with(pinyin, a, b));
        assert_eq!(v, vec!["白菜", "大米", "电脑", "苹果"]);
        // without one, the code point order is what it always was
        let mut w = vec!["苹果", "白菜", "大米", "电脑"];
        w.sort_by(|a, b| natural_cmp_inner(None, a, b));
        assert_eq!(w, vec!["大米", "电脑", "白菜", "苹果"]);
        // and ASCII names never reach it: the fast path answers first
        fn never(_: char, _: char) -> Ordering {
            panic!("an ASCII name must not ask the collation")
        }
        assert_eq!(natural_cmp_with(never, "file2", "file10"), Ordering::Less);
        assert_eq!(natural_cmp_with(never, "_test.txt", "1_test.txt"), Ordering::Less);
        // in a name that mixes the two, only the pairs the weights cannot place are handed over:
        // a character they place is never compared by the collation, even against one they cannot
        fn placed(_: char, _: char) -> Ordering {
            panic!("a character the weights place must not ask the collation")
        }
        assert_eq!(natural_cmp_with(placed, "苹.txt", "a.txt"), Ordering::Greater);
        assert_eq!(natural_cmp_with(placed, "苹.txt", "1.txt"), Ordering::Greater);
    }

    /// Names of every kind the weights treat apart: signs, digit runs with and without leading
    /// zeros, cases, Turkish letters, accented Latin, Han and kana, prefixes of each other.
    fn mixed_names(count: usize, seed: u64) -> Vec<String> {
        const PARTS: [&str; 30] = [
            "a", "A", "b", "z", "Z", "file", "File", "_", "-", " ", ".", "~", "(", "0", "00", "007", "1", "9", "10", "42",
            "ç", "Ç", "ı", "I", "i", "İ", "é", "ö", "白", "苹",
        ];
        const MORE: [&str; 15] = ["大", "あ", "ア", "電", "Ö", "e", "É", "Ñ", "ñ", "à", "e\u{301}", "o\u{308}", "ß", "ẞ", "s"];
        let mut s = seed;
        let mut next = move |n: usize| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s % n as u64) as usize
        };
        (0..count)
            .map(|_| {
                let len = 1 + next(6);
                (0..len).map(|_| if next(5) == 0 { MORE[next(MORE.len())] } else { PARTS[next(PARTS.len())] }).collect()
            })
            .collect()
    }

    /// The order made from the keys of a sort is `natural_cmp`'s, with no collation, with one that
    /// orders Han and kana its own way, and with one that reverses the code points.
    #[test]
    fn name_keys_give_natural_cmps_order() {
        fn pinyin(a: char, b: char) -> Ordering {
            let w = |c| match c {
                '白' => 0,
                '大' => 1,
                '电' | '電' => 2,
                '苹' => 3,
                _ => 9,
            };
            w(a).cmp(&w(b))
        }
        // (case comes last in a real collation, as in Windows' sort keys: one that let case
        // decide between É and à but not between É and é would make even `natural_cmp` circle)
        fn reversed(a: char, b: char) -> Ordering {
            let low = |c: char| c.to_lowercase().next().unwrap_or(c);
            low(b).cmp(&low(a))
        }
        let names = mixed_names(4000, 0x5eed);
        let entries: Vec<Entry> = names.iter().map(|n| e(n, EntryKind::File, 0, 0)).collect();
        let all: Vec<u32> = (0..entries.len() as u32).collect();
        for collate in [None, Some(pinyin as fn(char, char) -> Ordering), Some(reversed as fn(char, char) -> Ordering)] {
            let keys = NameKeys::new(&entries, &all, collate);
            let mut by_keys = all.clone();
            by_keys.sort_by(|&x, &y| keys.compare(x, y, &entries[x as usize], &entries[y as usize]));
            let mut by_cmp = all.clone();
            by_cmp.sort_by(|&x, &y| natural_cmp_inner(collate, entries[x as usize].shown(), entries[y as usize].shown()));
            let shown = |v: &[u32]| v.iter().map(|&i| entries[i as usize].name.to_string()).collect::<Vec<_>>();
            assert_eq!(shown(&by_keys), shown(&by_cmp));
            // and pair by pair, so a difference the sort happens not to meet is caught as well
            for x in (0..entries.len() as u32).step_by(7) {
                for y in (0..entries.len() as u32).step_by(13) {
                    let (a, b) = (&entries[x as usize], &entries[y as usize]);
                    assert_eq!(keys.compare(x, y, a, b), natural_cmp_inner(collate, a.shown(), b.shown()), "{:?} vs {:?}", a.name, b.name);
                }
            }
        }
    }

    /// The collation is asked with the characters of the names, as `natural_cmp` asks it, not
    /// with the lower-case ones the weights are made of. (Greek: the weights place accented Latin letters by their letter now.)
    #[test]
    fn name_keys_ask_the_collation_with_the_names_own_characters() {
        fn capital_omega_first(a: char, b: char) -> Ordering {
            match (a, b) {
                ('Ω', _) => Ordering::Less,
                (_, 'Ω') => Ordering::Greater,
                _ => Ordering::Equal,
            }
        }
        let entries = [e("Ω1", EntryKind::File, 0, 0), e("α1", EntryKind::File, 0, 0)];
        let keys = NameKeys::new(&entries, &[0, 1], Some(capital_omega_first));
        assert_eq!(keys.compare(0, 1, &entries[0], &entries[1]), natural_cmp_inner(Some(capital_omega_first), "Ω1", "α1"));
        assert_eq!(keys.compare(0, 1, &entries[0], &entries[1]), Ordering::Less);
    }

    /// A folder big enough to be sorted on several cores, its keys made in pieces, comes out in
    /// the order of one core, Han and accented names (whose characters the pieces put beside their
    /// weights) and entries of the same name included.
    #[test]
    fn a_big_folder_sorts_on_all_cores_in_the_same_order() {
        fn pinyin(a: char, b: char) -> Ordering {
            let w = |c| match c {
                '白' => 0,
                '大' => 1,
                '電' => 2,
                '苹' => 3,
                _ => 9,
            };
            w(a).cmp(&w(b))
        }
        let names = mixed_names(PARALLEL_FROM + 3 * KEY_PIECE + 17, 0xb16);
        let entries: Vec<Entry> = names.iter().map(|n| e(n, EntryKind::File, 0, 0)).collect();
        let all: Vec<u32> = (0..entries.len() as u32).collect();
        assert!(all.len() >= PARALLEL_FROM);
        assert!(names.iter().collect::<std::collections::HashSet<_>>().len() < names.len(), "some names come twice");
        for collate in [None, Some(pinyin as fn(char, char) -> Ordering)] {
            let keys = NameKeys::new(&entries, &all, collate);
            let mut fast = all.clone();
            sort_big(&mut fast, |&x, &y| keys.compare(x, y, &entries[x as usize], &entries[y as usize]));
            let mut plain = all.clone();
            plain.sort_by(|&x, &y| natural_cmp_inner(collate, entries[x as usize].shown(), entries[y as usize].shown()));
            assert_eq!(fast, plain);
            for x in (0..entries.len() as u32).step_by(97) {
                for y in (0..entries.len() as u32).step_by(89) {
                    let (a, b) = (&entries[x as usize], &entries[y as usize]);
                    assert_eq!(keys.compare(x, y, a, b), natural_cmp_inner(collate, a.shown(), b.shown()), "{:?} vs {:?}", a.name, b.name);
                }
            }
        }
        // and whole sorts, both ways, against a stable sort on one core
        let sizes: Vec<Entry> = names
            .iter()
            .enumerate()
            .map(|(i, n)| e(n, if i % 7 == 0 { EntryKind::Dir } else { EntryKind::File }, (i % 50) as u64, (i % 90) as i64))
            .collect();
        let ranks: Vec<u32> = (0..sizes.len() as u32).map(|i| i % 40).collect();
        for key in [SortKey::Name, SortKey::Type, SortKey::Size, SortKey::Modified, SortKey::Path] {
            for dir in [SortDir::Asc, SortDir::Desc] {
                let spec = SortSpec { key, dir, ..SortSpec::default() };
                let mut fast = all.clone();
                spec.sort_indices_ranked(&sizes, &ranks, &mut fast);
                let mut plain = all.clone();
                plain.sort_by(|&x, &y| {
                    let (a, b) = (x as usize, y as usize);
                    spec.compare_ranked(&sizes[a], ranks[a], &sizes[b], ranks[b])
                });
                assert_eq!(fast, plain, "{key:?} {dir:?}");
            }
        }
    }

    /// A whole sort through the keys is the order of `compare`, folders first and a localized
    /// label included, for the keys that use them and the ones that do not.
    #[test]
    fn sort_indices_keeps_the_order_of_compare() {
        let names = mixed_names(3000, 0xf01d);
        let mut entries: Vec<Entry> = names
            .iter()
            .enumerate()
            .map(|(i, n)| e(n, if i % 9 == 0 { EntryKind::Dir } else { EntryKind::File }, (i % 5) as u64, (i % 3) as i64))
            .collect();
        entries[4].label = Some("İndirilenler".into());
        for key in [SortKey::Name, SortKey::Type, SortKey::Size, SortKey::Modified, SortKey::Sync] {
            for dir in [SortDir::Asc, SortDir::Desc] {
                let spec = SortSpec { key, dir, ..SortSpec::default() };
                let mut fast: Vec<u32> = (0..entries.len() as u32).collect();
                spec.sort_indices(&entries, &mut fast);
                let mut plain = fast.clone();
                plain.sort_by(|&x, &y| spec.compare(&entries[x as usize], &entries[y as usize]));
                assert!(fast.windows(2).all(|w| spec.compare(&entries[w[0] as usize], &entries[w[1] as usize]) != Ordering::Greater), "{key:?} {dir:?}");
                let shown = |v: &[u32]| v.iter().map(|&i| entries[i as usize].shown().to_string()).collect::<Vec<_>>();
                assert_eq!(shown(&fast), shown(&plain), "{key:?} {dir:?}");
            }
        }
    }

    #[test]
    fn large_name_sorts_keep_the_requested_order() {
        let entries: Vec<Entry> = (0..25_000)
            .map(|i| e(&format!("item {i}"), if i < 100 { EntryKind::Dir } else { EntryKind::File }, 0, 0))
            .collect();
        for dir in [SortDir::Asc, SortDir::Desc] {
            let spec = SortSpec { dir, ..SortSpec::default() };
            let mut indices: Vec<u32> = (0..entries.len() as u32).collect();
            spec.sort_indices(&entries, &mut indices);
            let sorted = indices.clone();
            spec.sort_indices(&entries, &mut indices);
            assert_eq!(indices, sorted);
            indices.reverse();
            spec.sort_indices(&entries, &mut indices);
            assert!(indices.windows(2).all(|w| spec.compare(&entries[w[0] as usize], &entries[w[1] as usize]) != Ordering::Greater));
            assert_eq!(indices, sorted);
        }
    }

    #[test]
    fn the_ascii_weights_are_the_weights_rank_gives() {
        for b in 0..128u8 {
            // the Turkish capital I is the one weight that depends on the setting
            if b != b'I' || !turkish() {
                assert_eq!(RANK_ASCII[b as usize], rank(b as char), "{b}");
            }
        }
        assert_eq!(RANK_TURKISH_I, rank('ı'));
        // and a key made the fast way orders a mixed list as `natural_cmp` does
        let names = ["_x9.txt", "I2.txt", "i10.txt", "file02", "File2", "~a", "9a", "[a]", "Z.txt", "a-1.txt", "a.txt"];
        let entries: Vec<Entry> = names.iter().map(|n| e(n, EntryKind::File, 0, 0)).collect();
        let all: Vec<u32> = (0..entries.len() as u32).collect();
        let keys = NameKeys::new(&entries, &all, None);
        for &x in &all {
            for &y in &all {
                let (a, b) = (&entries[x as usize], &entries[y as usize]);
                assert_eq!(keys.compare(x, y, a, b), natural_cmp(a.shown(), b.shown()), "{} {}", a.name, b.name);
            }
        }
    }

    #[test]
    fn a_listing_already_in_name_order_is_left_as_it_is() {
        // folders first, then files, each in name order, with one name twice
        let mut entries: Vec<Entry> = (0..600).map(|i| e(&format!("folder {i:04}"), EntryKind::Dir, 0, 0)).collect();
        entries.extend((0..900).map(|i| e(&format!("file {i:04}.txt"), EntryKind::File, 0, 0)));
        entries.push(e("file 0899.txt", EntryKind::File, 0, 0));
        let spec = SortSpec::default();
        let mut idx: Vec<u32> = (0..entries.len() as u32).collect();
        spec.sort_indices(&entries, &mut idx);
        assert_eq!(idx, (0..entries.len() as u32).collect::<Vec<_>>());
        // the same name twice, the later entry first: the sort puts them by entry, so the
        // check that leaves a listing alone must not leave this one
        idx.swap(1499, 1500);
        spec.sort_indices(&entries, &mut idx);
        assert_eq!(idx, (0..entries.len() as u32).collect::<Vec<_>>());
        // one pair out of order in the middle is still sorted
        idx.swap(700, 701);
        spec.sort_indices(&entries, &mut idx);
        assert_eq!(idx, (0..entries.len() as u32).collect::<Vec<_>>());
        // and in the other direction
        let desc = SortSpec { dir: SortDir::Desc, ..SortSpec::default() };
        let mut idx: Vec<u32> = (0..entries.len() as u32).collect();
        desc.sort_indices(&entries, &mut idx);
        let sorted = idx.clone();
        desc.sort_indices(&entries, &mut idx);
        assert_eq!(idx, sorted);
    }

    #[test]
    fn a_parent_document_stands_before_the_documents_named_after_it() {
        // issue 5526: the stem decides before the extension so the parent document
        // stands first as it does in Explorer
        let mut v = vec!["CO-001-P-01.docx", "CO-001-D-02.docx", "CO-001.docx", "CO-001-D-01.docx"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, vec!["CO-001.docx", "CO-001-D-01.docx", "CO-001-D-02.docx", "CO-001-P-01.docx"]);
        assert_eq!(natural_cmp("a", "a.txt"), Ordering::Less);
        assert_eq!(natural_cmp("a.txt", "a-1.txt"), Ordering::Less);
        assert_eq!(natural_cmp("archive.txt", "archive.tar.gz"), Ordering::Less);
        assert_eq!(natural_cmp("a.z", "a.a"), Ordering::Greater);
        // a leading dot belongs to the stem
        assert_eq!(natural_cmp(".gitignore", ".gitattributes"), Ordering::Greater);
    }

    #[test]
    fn version_numbers_keep_their_order_beside_extensions() {
        let sorted = |names: &[&'static str]| {
            let mut v = names.to_vec();
            v.sort_by(|a, b| natural_cmp(a, b));
            // the prepared keys of a whole listing say the same as the comparison of two names
            let entries: Vec<Entry> = v.iter().map(|n| Entry::new(n, EntryKind::File, 0, 0, 0, 0)).collect();
            let all: Vec<u32> = (0..v.len() as u32).collect();
            let keys = NameKeys::new(&entries, &all, None);
            for i in 1..v.len() {
                assert_eq!(keys.compare(i as u32 - 1, i as u32, &entries[i - 1], &entries[i]), Ordering::Less, "{} {}", v[i - 1], v[i]);
            }
            v
        };
        assert_eq!(sorted(&["1.10", "1.9.1", "1.9", "1.2"]), ["1.2", "1.9", "1.9.1", "1.10"]);
        assert_eq!(sorted(&["1.10-beta", "1.9.1-beta"]), ["1.9.1-beta", "1.10-beta"]);
        assert_eq!(sorted(&["1.10b", "1.9.1b"]), ["1.9.1b", "1.10b"]);
        assert_eq!(sorted(&["app-1.10.exe", "app-1.9.1.exe", "app-1.9.exe"]), ["app-1.9.exe", "app-1.9.1.exe", "app-1.10.exe"]);
        assert_eq!(sorted(&["disk.010", "disk.002", "disk.001"]), ["disk.001", "disk.002", "disk.010"]);
        // the known extensions that begin with a digit are extensions
        assert_eq!(sorted(&["CO-001-old.7z", "CO-001.7z"]), ["CO-001.7z", "CO-001-old.7z"]);
    }

    #[test]
    fn signs_stand_before_digits_and_digits_before_letters() {
        let mut v = vec!["2_test.txt", "a.txt", "1_test.txt", "_test.txt", "~x", "[x]", "9"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, vec!["[x]", "_test.txt", "~x", "1_test.txt", "2_test.txt", "9", "a.txt"]);
        // the same with a letter that takes the other path
        let mut t = vec!["1_ç", "_ç", "ç"];
        t.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(t, vec!["_ç", "1_ç", "ç"]);
        // inside a name too: a sign against a digit
        assert_eq!(natural_cmp("a_1", "a1"), Ordering::Less);
    }

    fn e(name: &str, kind: EntryKind, size: u64, modified: i64) -> Entry {
        Entry::new(name, kind, size, modified, 0, 0)
    }

    fn order(spec: &SortSpec, then: &SortThen, es: &[Entry]) -> Vec<String> {
        let mut idx: Vec<u32> = (0..es.len() as u32).collect();
        spec.sort_indices_then(then, es, &mut idx);
        idx.iter().map(|&i| es[i as usize].name.to_string()).collect()
    }

    /// The chain after a sort by size (what most of these tests sort by).
    fn then_of(list: &[(SortKey, SortDir)]) -> SortThen {
        SortThen::from_list(SortKey::Size, list)
    }

    #[test]
    fn two_keys_the_second_breaks_a_tie_of_the_first() {
        let es = vec![
            e("c.txt", EntryKind::File, 5, 1),
            e("a.txt", EntryKind::File, 9, 1),
            e("b.txt", EntryKind::File, 5, 1),
            e("d.txt", EntryKind::File, 1, 1),
        ];
        // by size, then by name
        let spec = SortSpec { key: SortKey::Size, ..SortSpec::default() };
        assert_eq!(order(&spec, &then_of(&[(SortKey::Name, SortDir::Asc)]), &es), ["d.txt", "b.txt", "c.txt", "a.txt"]);
        // the second key has its own direction
        assert_eq!(order(&spec, &then_of(&[(SortKey::Name, SortDir::Desc)]), &es), ["d.txt", "c.txt", "b.txt", "a.txt"]);
        // the first key's direction does not touch the second
        let desc = SortSpec { dir: SortDir::Desc, ..spec };
        assert_eq!(order(&desc, &then_of(&[(SortKey::Name, SortDir::Asc)]), &es), ["a.txt", "b.txt", "c.txt", "d.txt"]);
    }

    #[test]
    fn three_keys_go_in_order() {
        // type, then size (biggest first), then modified (oldest first)
        let mut es = vec![
            e("a.png", EntryKind::File, 10, 5),
            e("b.png", EntryKind::File, 10, 2),
            e("c.png", EntryKind::File, 30, 9),
            e("d.doc", EntryKind::File, 1, 1),
        ];
        let spec = SortSpec { key: SortKey::Type, ..SortSpec::default() };
        let then = SortThen::from_list(SortKey::Type, &[(SortKey::Size, SortDir::Desc), (SortKey::Modified, SortDir::Asc)]);
        assert_eq!(then.len(), 2);
        assert_eq!(order(&spec, &then, &es), ["d.doc", "c.png", "b.png", "a.png"]);
        // flip the third key
        let then = SortThen::from_list(SortKey::Type, &[(SortKey::Size, SortDir::Desc), (SortKey::Modified, SortDir::Desc)]);
        assert_eq!(order(&spec, &then, &es), ["d.doc", "c.png", "a.png", "b.png"]);
        es.reverse();
        assert_eq!(order(&spec, &then, &es), ["d.doc", "c.png", "a.png", "b.png"], "the input order does not matter");
    }

    #[test]
    fn entries_equal_in_every_key_are_ordered_by_name_each_time() {
        let es = vec![e("b", EntryKind::File, 1, 1), e("a", EntryKind::File, 1, 1), e("c", EntryKind::File, 1, 1)];
        let spec = SortSpec { key: SortKey::Size, dir: SortDir::Desc, ..SortSpec::default() };
        let then = then_of(&[(SortKey::Modified, SortDir::Desc)]);
        assert_eq!(order(&spec, &then, &es), ["a", "b", "c"]);
        let mut rev = es.clone();
        rev.reverse();
        assert_eq!(order(&spec, &then, &rev), ["a", "b", "c"]);
    }

    #[test]
    fn folders_stay_above_every_key() {
        let es = vec![
            e("big.bin", EntryKind::File, 100, 1),
            e("zdir", EntryKind::Dir, 0, 1),
            e("adir", EntryKind::Dir, 0, 2),
            e("small.bin", EntryKind::File, 100, 1),
        ];
        let spec = SortSpec { key: SortKey::Size, dir: SortDir::Desc, ..SortSpec::default() };
        let then = then_of(&[(SortKey::Modified, SortDir::Desc), (SortKey::Name, SortDir::Desc)]);
        // folders by the keys (equal size, newer first), then the files (equal size and date: name, descending)
        assert_eq!(order(&spec, &then, &es), ["adir", "zdir", "small.bin", "big.bin"]);
        // files first puts them above, the keys still order each group
        let files = SortSpec { dirs_first: false, files_first: true, ..spec };
        assert_eq!(order(&files, &then, &es), ["small.bin", "big.bin", "adir", "zdir"]);
        // mixed: the keys alone (the files are bigger, so they lead)
        let mixed = SortSpec { dirs_first: false, ..spec };
        assert_eq!(order(&mixed, &then, &es), ["small.bin", "big.bin", "adir", "zdir"]);
    }

    #[test]
    fn an_empty_chain_sorts_as_the_single_key_does() {
        let es = vec![e("z", EntryKind::File, 3, 1), e("a", EntryKind::File, 3, 1), e("m", EntryKind::File, 1, 1)];
        let spec = SortSpec { key: SortKey::Size, dir: SortDir::Desc, ..SortSpec::default() };
        let mut one: Vec<u32> = (0..3).collect();
        spec.sort_indices(&es, &mut one);
        let mut chain: Vec<u32> = (0..3).collect();
        spec.sort_indices_then(&SortThen::NONE, &es, &mut chain);
        assert_eq!(one, chain);
    }

    /// A big folder sorted by several keys (where the keyed and spread-over-cores path is used)
    /// keeps exactly `compare_then`'s order: with Name first, in the middle and only as the last
    /// tie-break, folders first, localized names and entries alike in every key.
    #[test]
    fn a_big_folder_sorts_by_several_keys_in_the_same_order() {
        let names = mixed_names(PARALLEL_FROM + KEY_PIECE + 17, 0xc0ffee);
        let mut entries: Vec<Entry> = names
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let kind = if i % 11 == 0 { EntryKind::Dir } else { EntryKind::File };
                e(n, kind, (i % 7) as u64, (i % 13) as i64)
            })
            .collect();
        entries[4].label = Some("İndirilenler".into());
        let all: Vec<u32> = (0..entries.len() as u32).collect();
        for (key, dir, list) in [
            (SortKey::Size, SortDir::Desc, &[(SortKey::Name, SortDir::Asc)][..]),
            (SortKey::Size, SortDir::Desc, &[(SortKey::Name, SortDir::Desc)][..]),
            (SortKey::Type, SortDir::Asc, &[(SortKey::Modified, SortDir::Desc), (SortKey::Name, SortDir::Desc)][..]),
            (SortKey::Modified, SortDir::Desc, &[(SortKey::Name, SortDir::Asc), (SortKey::Size, SortDir::Desc)][..]),
            (SortKey::Name, SortDir::Asc, &[(SortKey::Type, SortDir::Asc), (SortKey::Size, SortDir::Desc)][..]),
            (SortKey::Created, SortDir::Asc, &[(SortKey::Size, SortDir::Desc), (SortKey::Modified, SortDir::Desc)][..]),
            (SortKey::Sync, SortDir::Asc, &[(SortKey::Name, SortDir::Desc)][..]),
        ] {
            let spec = SortSpec { key, dir, ..SortSpec::default() };
            let then = SortThen::from_list(key, list);
            assert_eq!(then.len(), list.len(), "{key:?} {list:?}");
            let mut fast = all.clone();
            spec.sort_indices_then(&then, &entries, &mut fast);
            let mut expected = all.clone();
            expected.sort_by(|&x, &y| {
                spec.compare_then(&then, &entries[x as usize], &entries[y as usize])
                    .then_with(|| x.cmp(&y))
            });
            assert_eq!(fast, expected, "{key:?} {dir:?} {list:?}");
            assert!(
                fast.windows(2).all(|w| spec.compare_then(
                    &then,
                    &entries[w[0] as usize],
                    &entries[w[1] as usize]
                ) != Ordering::Greater),
                "{key:?} {dir:?} {list:?}"
            );
        }
    }

    #[test]
    #[ignore]
    fn view_cost_multi_column_sort_of_100000_entries() {
        let names = mixed_names(100_000, 0x5eed);
        let entries: Vec<Entry> = names
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let kind = if i % 19 == 0 { EntryKind::Dir } else { EntryKind::File };
                e(n, kind, (i % 997) as u64, (i % 90_000) as i64)
            })
            .collect();
        let all: Vec<u32> = (0..entries.len() as u32).collect();
        for (label, key, dir, list) in [
            ("size then name asc", SortKey::Size, SortDir::Desc, &[(SortKey::Name, SortDir::Asc)][..]),
            ("size then name desc", SortKey::Size, SortDir::Desc, &[(SortKey::Name, SortDir::Desc)][..]),
            ("type then modified then name", SortKey::Type, SortDir::Asc, &[(SortKey::Modified, SortDir::Desc), (SortKey::Name, SortDir::Desc)][..]),
            ("modified then name then size", SortKey::Modified, SortDir::Desc, &[(SortKey::Name, SortDir::Asc), (SortKey::Size, SortDir::Desc)][..]),
        ] {
            let spec = SortSpec { key, dir, ..SortSpec::default() };
            let then = SortThen::from_list(key, list);
            let mut idx = all.clone();
            let t = std::time::Instant::now();
            spec.sort_indices_then(&then, &entries, &mut idx);
            println!("{label}: {:?}", t.elapsed());
        }
    }

    #[test]
    fn shift_click_adds_flips_and_a_plain_click_goes_back_to_one() {
        let spec = SortSpec::default(); // name, ascending
        // a new column becomes the next key, starting as a plain click would (size: biggest first)
        let (s, t) = spec.shift_toggled(SortThen::NONE, SortKey::Size);
        assert_eq!(s, spec);
        assert_eq!(t.to_list(), vec![(SortKey::Size, SortDir::Desc)]);
        assert_eq!(s.place_of(&t, SortKey::Name), Some((0, SortDir::Asc)));
        assert_eq!(s.place_of(&t, SortKey::Size), Some((1, SortDir::Desc)));
        assert_eq!(s.place_of(&t, SortKey::Type), None);
        let (s, t) = s.shift_toggled(t, SortKey::Type);
        assert_eq!(t.to_list(), vec![(SortKey::Size, SortDir::Desc), (SortKey::Type, SortDir::Asc)]);
        assert_eq!(s.place_of(&t, SortKey::Type), Some((2, SortDir::Asc)));
        // a key in the list flips; so does the first one, the others stay
        let (s, t) = s.shift_toggled(t, SortKey::Size);
        assert_eq!(t.to_list(), vec![(SortKey::Size, SortDir::Asc), (SortKey::Type, SortDir::Asc)]);
        let (s, t) = s.shift_toggled(t, SortKey::Name);
        assert_eq!(s.dir, SortDir::Desc);
        assert_eq!(t.len(), 2);
        // the list is full: the last extra key is replaced, never a fourth extra
        let (s, t) = s.shift_toggled(t, SortKey::Modified);
        assert_eq!(t.len(), 3);
        let (s, t) = s.shift_toggled(t, SortKey::Created);
        assert_eq!(t.len(), MAX_THEN);
        assert_eq!(t.to_list().last(), Some(&(SortKey::Created, SortDir::Desc)));
        // a plain click is `toggled` and the caller drops the chain
        assert_eq!(s.toggled(SortKey::Modified).key, SortKey::Modified);
        // a key that needs ranks cannot be a second key
        let (s, t) = SortSpec::default().shift_toggled(SortThen::NONE, SortKey::Tag);
        assert_eq!(s.key, SortKey::Tag);
        assert!(t.is_empty());
    }

    #[test]
    fn a_saved_chain_is_cleaned_when_read() {
        let list = [
            (SortKey::Name, SortDir::Desc),  // the first key itself
            (SortKey::Tag, SortDir::Asc),    // needs ranks
            (SortKey::Size, SortDir::Desc),
            (SortKey::Size, SortDir::Asc),   // a repeat
            (SortKey::Type, SortDir::Asc),
            (SortKey::Modified, SortDir::Asc),
            (SortKey::Created, SortDir::Asc), // past the limit
        ];
        let t = SortThen::from_list(SortKey::Name, &list);
        assert_eq!(t.to_list(), vec![(SortKey::Size, SortDir::Desc), (SortKey::Type, SortDir::Asc), (SortKey::Modified, SortDir::Asc)]);
        // an old file has no chain: it reads as none
        assert!(SortThen::default().is_empty());
    }

    /// Issue 5641. (The switch itself is process-wide and other tests sort in this process: it is handed in here.)
    #[test]
    fn folders_can_be_first_in_a_sort_by_name_only() {
        let (dir, file) = (Entry::new("d", EntryKind::Dir, 0, 1, 1, 0), Entry::new("f", EntryKind::File, 5, 2, 2, 0));
        for key in [SortKey::Name, SortKey::Path, SortKey::Modified, SortKey::Created, SortKey::Size, SortKey::Type, SortKey::Tag, SortKey::Sync] {
            let spec = SortSpec { key, ..SortSpec::default() };
            assert_eq!(spec.folder_order_when(false, &dir, &file), Some(Ordering::Less), "{key:?}: off, as before");
            let apart = matches!(key, SortKey::Name | SortKey::Path);
            assert_eq!(spec.folder_order_when(true, &dir, &file), apart.then_some(Ordering::Less), "{key:?}: on");
        }
    }

    #[test]
    fn dirs_first_and_toggle() {
        let es = vec![
            Entry::new("z.txt", EntryKind::File, 10, 5, 0, 0),
            Entry::new("adir", EntryKind::Dir, 0, 1, 0, 0),
            Entry::new("b.txt", EntryKind::File, 99, 9, 0, 0),
        ];
        let mut idx: Vec<u32> = (0..3).collect();
        SortSpec::default().sort_indices(&es, &mut idx);
        assert_eq!(idx, vec![1, 2, 0]);
        let s = SortSpec::default().toggled(SortKey::Size);
        assert_eq!(s.dir, SortDir::Desc);
        s.sort_indices(&es, &mut idx);
        assert_eq!(idx, vec![1, 2, 0]);
        let s = s.toggled(SortKey::Size);
        assert_eq!(s.dir, SortDir::Asc);
    }

    /// Issue 4521: the Sort menu starts a new key in its natural direction (dates and size newest or biggest first, as File
    /// Explorer does) and leaves the sort alone when the key it already has is chosen.
    #[test]
    fn the_sort_menu_starts_a_date_newest_first() {
        let by_name = SortSpec::default();
        assert_eq!(by_name.with_key(SortKey::Modified).dir, SortDir::Desc);
        assert_eq!(by_name.with_key(SortKey::Created).dir, SortDir::Desc);
        assert_eq!(by_name.with_key(SortKey::Size).dir, SortDir::Desc);
        let newest = by_name.with_key(SortKey::Modified);
        assert_eq!(newest.with_key(SortKey::Type).dir, SortDir::Asc);
        let oldest = SortSpec { dir: SortDir::Asc, ..newest };
        assert_eq!(oldest.with_key(SortKey::Modified), oldest, "the same key: as it is");
    }

    /// Issues 1919 and 1924: an apostrophe stays inside the word, so "Life's" is not "Life'S",
    /// while a name after it keeps its capital ("O'Brien", "D'Angelo").
    #[test]
    fn an_apostrophe_keeps_its_word_together_in_title_case() {
        assert_eq!(title_with("Life's", true), "Life's");
        assert_eq!(title_with("Life’s", true), "Life’s", "the curly apostrophe too");
        assert_eq!(title_with("don't we're I'll they've he'd I'm", true), "Don't We're I'll They've He'd I'm");
        assert_eq!(title_with("O'Brien D'Angelo", true), "O'Brien D'Angelo");
    }

    /// Issue 1919, the endings the list above does not name yet: "ma'am" is not "Ma'Am".
    #[test]
    fn a_short_ending_after_an_apostrophe_stays_lowercase() {
        assert_eq!(title_with("ma'am hawai'i rock'n'roll", true), "Ma'am Hawai'i Rock'n'Roll");
        assert_eq!(title_with("MA'AM HAWAI'I", true), "Ma'am Hawai'i", "any case of the source");
        // a name is still capitalized
        assert_eq!(title_with("d'angelo o'brien l'oreal", true), "D'Angelo O'Brien L'Oreal");
    }

    /// Names from a Mac have their accents as separate characters: "résumé" became "RéSumé".
    #[test]
    fn a_separate_accent_keeps_its_word_together_in_title_case() {
        assert_eq!(title_with("re\u{301}sume\u{301} CAFE\u{301}'S", false), "Re\u{301}sume\u{301} Cafe\u{301}'s");
        assert_eq!(title_with("a\u{308}pfel u\u{308}ber vie\u{323}\u{302}t", false), "A\u{308}pfel U\u{308}ber Vie\u{323}\u{302}t");
        assert_eq!(title_with("1\u{fe0f}\u{20e3}photo", false), "1\u{fe0f}\u{20e3}Photo", "a number in a box is not a part of the word");
    }

    #[test]
    fn a_turkish_ending_after_an_apostrophe_stays_lowercase_on_a_turkish_locale() {
        assert_eq!(title_with("ankara'dan izmir'e", true), "Ankara'dan Izmir'e");
        assert_eq!(title_with("ayşe'nin düğünü, atatürk’ün evi", true), "Ayşe'nin Düğünü, Atatürk’ün Evi", "the curly apostrophe too");
        assert_eq!(title_with("AYŞE'NİN IŞIK'IN", true), "Ayşe'nin Işık'ın", "any case of the source");
        assert_eq!(title_with("a'dan z'ye 2026'da", true), "A'dan Z'ye 2026'da");
        assert_eq!(title_with("o'brien'ın d'angelo'dan", true), "O'Brien'ın D'Angelo'dan", "a name inside keeps its capital");
        assert_eq!(title_with("ANKARA'NIN İZMİR'İ van gölü'ndeki türkler'in", true), "Ankara'nın İzmir'i Van Gölü'ndeki Türkler'in");
        assert_eq!(title_with("ANKARA'DAKI AYŞE'NIN AYDIN'IN paris'tekiler", true), "Ankara'daki Ayşe'nin Aydin'ın Paris'tekiler");
        assert_eq!(title_with("ankara'dan İZMİR'İ", false), "Ankara'Dan İzmir'İ", "other locales are as they were");
    }
}
