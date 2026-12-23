//! Duplicate files under a folder of a disk usage tree on Linux (the Duplicates tab, #1378): files with the same content,
//! found cheapest step first, each step only on what the one before left, as rf-win does it:
//!
//! 1. the same size (from the tree, no disk access): a size no other file has rules a file out, and most files go here;
//! 2. the same first 64 KB, by a SHA-256 hash (one short read each), and the same file: two hard links of one file are one
//!    file (the same device and inode);
//! 3. the same whole content, by a SHA-256 hash of the whole file.
//!
//! rf-win hashes with BLAKE3, which rf-linux does not depend on; SHA-256 is already here, and the disk is the slower part.
//!
//! Empty files and files under the minimum size are left out, and so is anything that is not a regular file (opening a named
//! pipe would wait for a writer forever). A file that cannot be read (permission denied) or that changed since the tree was
//! made is skipped and counted, never an error for the whole search. Blocking work: [`DupScan`] runs it on low-priority
//! threads, one reader on a spinning disk (where parallel reads only add seeks) and four on others.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use parking_lot::Mutex;
use sha2::{Digest, Sha256};

use crate::diskusage::DiskTree;

/// What the second step reads of each file.
pub const HEAD: u64 = 64 * 1024;
const BUF: usize = 1 << 20;

/// Which step the search is in, for its progress line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Phase {
    /// Comparing the sizes in the tree.
    Sizes = 0,
    /// Reading the first 64 KB of each file that shares its size.
    Starts = 1,
    /// Reading whole files whose starts are the same.
    Whole = 2,
    Done = 3,
}

/// Counters a search updates as it goes (atomics: reading them costs nothing). `files`/`bytes` count the current phase's work.
#[derive(Default)]
pub struct Progress {
    phase: AtomicU8,
    pub files_done: AtomicU64,
    pub files_total: AtomicU64,
    pub bytes_done: AtomicU64,
    pub bytes_total: AtomicU64,
}

impl Progress {
    pub fn phase(&self) -> Phase {
        match self.phase.load(Ordering::Relaxed) {
            0 => Phase::Sizes,
            1 => Phase::Starts,
            2 => Phase::Whole,
            _ => Phase::Done,
        }
    }

    fn start(&self, phase: Phase, files: u64, bytes: u64) {
        self.files_done.store(0, Ordering::Relaxed);
        self.bytes_done.store(0, Ordering::Relaxed);
        self.files_total.store(files, Ordering::Relaxed);
        self.bytes_total.store(bytes, Ordering::Relaxed);
        self.phase.store(phase as u8, Ordering::Relaxed);
    }
}

/// One file of a group of identical files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dup {
    pub path: PathBuf,
    /// Last write time when it was read, as a FILETIME (100 ns since 1601) like on Windows, which is what rf-app shows and
    /// compares: a file that no longer has it has changed since.
    pub modified: u64,
    /// Other names (hard links) of this very file found by the search; they are not copies and free nothing.
    pub links: Vec<PathBuf>,
    /// In a folder the system or a package manager keeps on purpose, or in a trash: never ticked for removal by itself
    /// (#3251). The person can still tick it by hand.
    pub protected: bool,
}

/// Files with the same content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub size: u64,
    pub files: Vec<Dup>,
}

impl Group {
    /// What removing all but one copy would free. A copy with other names (hard links) frees nothing when one name goes, as the
    /// others keep its content: such a copy is the one kept, and it is never counted.
    pub fn wasted(&self) -> u64 {
        let plain = self.files.iter().filter(|d| d.links.is_empty()).count() as u64;
        let keep = if plain as usize == self.files.len() { 1 } else { 0 };
        self.size * plain.saturating_sub(keep)
    }
}

/// What a search found.
#[derive(Debug, Default, Clone)]
pub struct Outcome {
    /// Biggest waste first.
    pub groups: Vec<Group>,
    /// Files that shared a size with another but could not be compared: unreadable, not a regular file, changed or gone.
    pub skipped: u32,
    pub cancelled: bool,
}

/// A file the tree lists, as the search starts with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub path: PathBuf,
    pub size: u64,
}

/// The files under `under` (a folder of `tree`, or the root) whose size another of them has too, grouped by size. Files of
/// `min` bytes or more count (and never empty ones). Paths are made only for those.
pub fn size_groups(tree: &DiskTree, under: u32, min: u64, cancel: &AtomicBool) -> Vec<Vec<Candidate>> {
    let min = min.max(1);
    let mut files = Vec::new();
    let mut stack = vec![under];
    while let Some(d) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return Vec::new();
        }
        if !tree.is_dir(d) {
            files.push(d);
            continue;
        }
        for c in tree.children(d) {
            if tree.is_dir(c) {
                stack.push(c);
            } else if tree.size(c) >= min {
                files.push(c);
            }
        }
    }
    files.retain(|&f| tree.size(f) >= min);
    group_sizes(files.into_iter().map(|f| (f, tree.size(f))))
        .into_iter()
        .map(|g| g.into_iter().map(|(f, size)| Candidate { path: tree.path(f), size }).collect())
        .collect()
}

/// Items grouped by size, sizes that only one item has dropped.
fn group_sizes<T>(items: impl Iterator<Item = (T, u64)>) -> Vec<Vec<(T, u64)>> {
    let mut by: HashMap<u64, Vec<(T, u64)>> = HashMap::new();
    for (t, s) in items {
        by.entry(s).or_default().push((t, s));
    }
    by.into_values().filter(|g| g.len() > 1).collect()
}

/// `group` split by `key`; keys that only one item has are dropped. The items keep their order within a key.
fn split_by<T, K: std::hash::Hash + Eq>(group: Vec<T>, key: impl Fn(&T) -> K) -> Vec<Vec<T>> {
    let mut at: HashMap<K, usize> = HashMap::new();
    let mut out: Vec<Vec<T>> = Vec::new();
    for t in group {
        let i = *at.entry(key(&t)).or_insert_with(|| {
            out.push(Vec::new());
            out.len() - 1
        });
        out[i].push(t);
    }
    out.retain(|g| g.len() > 1);
    out
}

/// A file after its first read: who it is, and the hash of its start.
#[derive(Debug, Clone)]
struct Read1 {
    path: PathBuf,
    size: u64,
    modified: u64,
    protected: bool,
    /// (device, inode): the same pair is the same file under another name (a hard link).
    id: (u64, u64),
    head: [u8; 32],
}

/// Hard links of one file made one entry: the first name met stays, the others become its `links`.
fn merge_links(group: Vec<Read1>) -> Vec<(Read1, Vec<PathBuf>)> {
    let mut out: Vec<(Read1, Vec<PathBuf>)> = Vec::new();
    let mut group = group.into_iter();
    // A linear scan is cheap when there are few distinct files, including groups of many links
    // to one file. For a large group of distinct files, index the identities once instead.
    while let Some(r) = group.next() {
        match out.iter_mut().find(|(o, _)| o.id == r.id) {
            Some((_, links)) => links.push(r.path),
            None => {
                out.push((r, Vec::new()));
                if out.len() == 128 && group.len() >= 128 {
                    break;
                }
            }
        }
    }
    if group.len() == 0 {
        return out;
    }
    let mut at: HashMap<_, usize> = out.iter().enumerate().map(|(i, (r, _))| (r.id, i)).collect();
    for r in group {
        let next = out.len();
        let i = *at.entry(r.id).or_insert(next);
        if i == next {
            out.push((r, Vec::new()));
        } else {
            out[i].1.push(r.path);
        }
    }
    out
}

/// Groups by waste, biggest first; then by size and the first path, so that the order is the same every time.
fn order(groups: &mut [Group]) {
    for g in groups.iter_mut() {
        g.files.sort_by(|a, b| a.path.cmp(&b.path));
    }
    groups.sort_by(|a, b| b.wasted().cmp(&a.wasted()).then(b.size.cmp(&a.size)).then_with(|| a.files[0].path.cmp(&b.files[0].path)));
}

/// Seconds from 1601 (FILETIME's start) to 1970.
const FILETIME_UNIX: i64 = 11_644_473_600;

/// A modification time as a FILETIME; 0 for one before 1601.
fn filetime(md: &std::fs::Metadata) -> u64 {
    let ticks = (md.mtime() as i128 + FILETIME_UNIX as i128) * 10_000_000 + md.mtime_nsec() as i128 / 100;
    ticks.clamp(0, u64::MAX as i128) as u64
}

/// Size and last write time of a regular file, without opening it and without following a symbolic link. `None` for anything
/// else: a named pipe, a socket, a device, a link, a file that is gone.
fn look(path: &Path) -> Option<(u64, u64)> {
    let md = std::fs::symlink_metadata(path).ok()?;
    md.file_type().is_file().then(|| (md.len(), filetime(&md)))
}

/// Whether `path` is still the file a search read: the same size and last write time, and still a regular file. Asked right
/// before the copies are put in the trash.
pub fn unchanged(path: &Path, size: u64, modified: u64) -> bool {
    look(path).is_some_and(|(s, m)| s == size && m == modified)
}

/// The folders the system and package managers keep copies in on purpose (the same license text in a hundred packages, a
/// library under two names): everything that is not the person's own data under `/`, and the flatpak installs and the trash
/// in their home (#3251).
pub fn protected_roots() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = ["/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32", "/etc", "/boot", "/opt", "/var", "/snap", "/nix", "/gnu"]
        .into_iter()
        .map(PathBuf::from)
        .collect();
    if let Some(home) = dirs::home_dir() {
        out.push(home.join(".local/share/flatpak"));
        out.push(home.join(".local/share/Trash"));
    }
    out
}

/// Whether a file must not be ticked for removal by itself (#3251): under one of `roots` ([`protected_roots`]), or in a trash
/// folder on another disk (`.Trash-1000`, `.Trash`, where the freedesktop trash keeps a mounted disk's deleted files). Pure;
/// whole folder names only, so `/usr-backup` is not `/usr`, and case counts as it does on Linux.
pub fn is_protected(path: &Path, roots: &[PathBuf]) -> bool {
    if roots.iter().any(|r| path.starts_with(r)) {
        return true;
    }
    path.components().any(|c| {
        let n = c.as_os_str().to_string_lossy();
        n == ".Trash" || n.strip_prefix(".Trash-").is_some_and(|uid| !uid.is_empty() && uid.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// Hashes up to `limit` bytes of `f` from where it stands. `None`: cancelled, a read failed, or the file ended early (it changed).
fn hash(f: &mut File, limit: u64, cancel: &AtomicBool, progress: &Progress) -> Option<[u8; 32]> {
    let mut h = Sha256::new();
    let mut buf = vec![0u8; BUF.min(limit as usize).max(1)];
    let mut left = limit;
    while left > 0 {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let want = buf.len().min(left as usize);
        let n = f.read(&mut buf[..want]).ok()?;
        if n == 0 {
            return None;
        }
        h.update(&buf[..n]);
        left -= n as u64;
        progress.bytes_done.fetch_add(n as u64, Ordering::Relaxed);
    }
    Some(h.finalize().into())
}

/// The first read of a candidate: rules out what must not be opened or changed, then who the file is and the hash of its start.
fn read_start(c: &Candidate, roots: &[PathBuf], cancel: &AtomicBool, progress: &Progress) -> Option<Read1> {
    let (size, modified) = look(&c.path)?;
    if size != c.size {
        return None;
    }
    let mut f = File::open(&c.path).ok()?;
    let md = f.metadata().ok()?;
    // (the name may have been given to another file between the look and the open)
    if !md.file_type().is_file() || md.len() != size {
        return None;
    }
    let head = hash(&mut f, size.min(HEAD), cancel, progress)?;
    Some(Read1 { path: c.path.clone(), size, modified, protected: is_protected(&c.path, roots), id: (md.dev(), md.ino()), head })
}

/// The whole-content hash of a file whose start was read. The file must still be the one read then.
fn read_whole(r: &Read1, cancel: &AtomicBool, progress: &Progress) -> Option<[u8; 32]> {
    let mut f = File::open(&r.path).ok()?;
    let md = f.metadata().ok()?;
    if (md.dev(), md.ino()) != r.id || md.len() != r.size {
        return None;
    }
    hash(&mut f, r.size, cancel, progress)
}

/// `work` on every item, by `threads` threads that each take the next item not yet taken; the results in the items' order.
/// The threads lower their own priority (on Linux the nice value belongs to the thread) and end with the call.
fn par_map<T: Sync, R: Send>(items: &[T], threads: usize, work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let done: Mutex<Vec<(usize, R)>> = Mutex::new(Vec::with_capacity(items.len()));
    std::thread::scope(|s| {
        for i in 0..threads.clamp(1, items.len().max(1)) {
            let (next, done, work) = (&next, &done, &work);
            let spawned = std::thread::Builder::new().name(format!("rf-duplicates-{i}")).spawn_scoped(s, move || {
                // SAFETY: plain system calls on the calling thread
                unsafe {
                    let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
                    libc::setpriority(libc::PRIO_PROCESS, tid, 10);
                }
                loop {
                    let k = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(k) else { break };
                    let r = work(item);
                    done.lock().push((k, r));
                }
            });
            if let Err(e) = spawned {
                log::warn!("duplicates: no reader thread: {e}");
            }
        }
    });
    let mut done = done.into_inner();
    if done.len() < items.len() {
        // not one thread could start: the caller's thread does it all
        let have: std::collections::HashSet<usize> = done.iter().map(|(k, _)| *k).collect();
        done.extend(items.iter().enumerate().filter(|(k, _)| !have.contains(k)).map(|(k, t)| (k, work(t))));
    }
    done.sort_unstable_by_key(|(k, _)| *k);
    done.into_iter().map(|(_, r)| r).collect()
}

/// Steps 2 and 3 over the size groups (see the module's comment). Blocking; `threads` readers.
pub fn find(groups: Vec<Vec<Candidate>>, threads: usize, cancel: &AtomicBool, progress: &Progress) -> Outcome {
    let skipped = AtomicU32::new(0);
    let roots = protected_roots();
    let all: Vec<Candidate> = groups.into_iter().flatten().collect();
    progress.start(Phase::Starts, all.len() as u64, all.iter().map(|c| c.size.min(HEAD)).sum());
    // step 2: the starts, every file once
    let read: Vec<Read1> = par_map(&all, threads, |c| {
        let r = read_start(c, &roots, cancel, progress);
        progress.files_done.fetch_add(1, Ordering::Relaxed);
        if r.is_none() && !cancel.load(Ordering::Relaxed) {
            skipped.fetch_add(1, Ordering::Relaxed);
        }
        r
    })
    .into_iter()
    .flatten()
    .collect();
    if cancel.load(Ordering::Relaxed) {
        return Outcome { cancelled: true, ..Outcome::default() };
    }
    // the same size and start, hard links of one file made one (a file whose start is unlike the others' is out)
    let mut pending: Vec<Vec<(Read1, Vec<PathBuf>)>> = Vec::new();
    for g in split_by(read, |r| (r.size, r.head)) {
        let g = merge_links(g);
        if g.len() > 1 {
            pending.push(g);
        }
    }
    let (done, whole): (Vec<_>, Vec<_>) = pending.into_iter().partition(|g| g[0].0.size <= HEAD);
    let mut out: Vec<Group> = done.into_iter().map(to_group).collect();
    // step 3: whole files, where the start was not all of them
    let todo: Vec<&Read1> = whole.iter().flatten().map(|(r, _)| r).collect();
    progress.start(Phase::Whole, todo.len() as u64, todo.iter().map(|r| r.size).sum());
    let hashes = par_map(&todo, threads, |r| {
        let h = read_whole(r, cancel, progress);
        progress.files_done.fetch_add(1, Ordering::Relaxed);
        if h.is_none() && !cancel.load(Ordering::Relaxed) {
            skipped.fetch_add(1, Ordering::Relaxed);
        }
        h
    });
    if cancel.load(Ordering::Relaxed) {
        return Outcome { cancelled: true, ..Outcome::default() };
    }
    let hashed: HashMap<PathBuf, [u8; 32]> = todo.iter().zip(hashes).filter_map(|(r, h)| Some((r.path.clone(), h?))).collect();
    for g in whole {
        let known: Vec<_> = g.into_iter().filter_map(|e| hashed.get(&e.0.path).map(|h| (*h, e))).collect();
        out.extend(split_by(known, |(h, _)| *h).into_iter().map(|g| to_group(g.into_iter().map(|(_, e)| e).collect())));
    }
    order(&mut out);
    progress.phase.store(Phase::Done as u8, Ordering::Relaxed);
    Outcome { groups: out, skipped: skipped.into_inner(), cancelled: false }
}

fn to_group(g: Vec<(Read1, Vec<PathBuf>)>) -> Group {
    Group {
        size: g[0].0.size,
        files: g.into_iter().map(|(r, links)| Dup { path: r.path, modified: r.modified, links, protected: r.protected }).collect(),
    }
}

/// How many files a search reads at once on the disk of `root`: one on a spinning disk, four elsewhere (and when it cannot be
/// told, a network mount included).
pub fn readers_for(root: &Path) -> usize {
    if crate::drives::seek_penalty(root) == Some(true) { 1 } else { 4 }
}

/// A search running in the background. Dropping it (closing the tab, a new search) stops it.
pub struct DupScan {
    cancel: Arc<AtomicBool>,
    progress: Arc<Progress>,
    result: Arc<Mutex<Option<Outcome>>>,
}

impl DupScan {
    /// Searches the files under `under` in `tree` of at least `min` bytes.
    pub fn start(tree: Arc<DiskTree>, under: u32, min: u64) -> DupScan {
        let scan = DupScan { cancel: Arc::default(), progress: Arc::default(), result: Arc::default() };
        let (cancel, progress, result) = (scan.cancel.clone(), scan.progress.clone(), scan.result.clone());
        let _ = std::thread::Builder::new().name("rf-duplicates".into()).spawn(move || {
            let groups = size_groups(&tree, under, min, &cancel);
            let threads = readers_for(tree.root_path());
            drop(tree);
            let out = if cancel.load(Ordering::Relaxed) { Outcome { cancelled: true, ..Outcome::default() } } else { find(groups, threads, &cancel, &progress) };
            *result.lock() = Some(out);
        });
        scan
    }

    pub fn progress(&self) -> &Progress {
        &self.progress
    }

    /// The outcome once the search has finished (taken: later calls return `None`).
    pub fn take(&self) -> Option<Outcome> {
        self.result.lock().take()
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for DupScan {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rf-linux-dups-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn tree(dir: &Path) -> DiskTree {
        DiskTree::build(dir, &AtomicBool::new(false), &crate::diskusage::Progress::default())
    }

    fn search(dir: &Path, min: u64) -> Outcome {
        let groups = size_groups(&tree(dir), 0, min, &AtomicBool::new(false));
        find(groups, 2, &AtomicBool::new(false), &Progress::default())
    }

    fn names(g: &Group) -> Vec<String> {
        g.files.iter().map(|d| d.path.file_name().unwrap().to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn hard_link_merging_keeps_the_first_file_and_link_order() {
        for distinct in [1usize, 8, 127, 128, 129, 300, 1000] {
            let make = |i: usize, round: usize| Read1 {
                path: PathBuf::from(format!("file-{i}-{round}")),
                size: 8192,
                modified: round as u64,
                protected: round == 0,
                id: ((i % 2) as _, (i / 2) as u64),
                head: [round as u8; 32],
            };
            let group = (0..3).flat_map(|round| (0..distinct).map(move |i| make(i, round))).collect();
            let merged = merge_links(group);
            assert_eq!(merged.len(), distinct);
            for (i, (first, links)) in merged.iter().enumerate() {
                let expected = make(i, 0);
                assert_eq!(first.id, expected.id);
                assert_eq!(first.path, expected.path);
                assert_eq!(first.size, expected.size);
                assert_eq!(first.modified, expected.modified);
                assert_eq!(first.protected, expected.protected);
                assert_eq!(first.head, expected.head);
                assert_eq!(links, &vec![make(i, 1).path, make(i, 2).path]);
            }
        }
    }

    #[test]
    fn sizes_only_one_file_has_are_dropped() {
        let g = group_sizes([("a", 5), ("b", 7), ("c", 5), ("d", 9), ("e", 9), ("f", 9)].into_iter());
        let mut lens: Vec<usize> = g.iter().map(Vec::len).collect();
        lens.sort();
        assert_eq!(lens, vec![2, 3]);
    }

    #[test]
    fn a_split_keeps_order_and_drops_lone_keys() {
        // keys 1 2 3 0 1 2: 3 and 4 are alone
        assert_eq!(split_by(vec![1, 2, 3, 4, 5, 6], |n| n % 4), vec![vec![1, 5], vec![2, 6]]);
    }

    #[test]
    fn the_biggest_waste_comes_first() {
        let d = |p: &str| Dup { path: p.into(), modified: 0, links: Vec::new(), protected: false };
        let mut g = vec![
            Group { size: 10, files: vec![d("b"), d("a")] },
            Group { size: 4, files: vec![d("x"), d("y"), d("z"), d("w")] },
            Group { size: 100, files: vec![d("m"), d("n")] },
        ];
        order(&mut g);
        assert_eq!(g.iter().map(Group::wasted).collect::<Vec<_>>(), vec![100, 12, 10]);
        assert_eq!(g[2].files[0].path, PathBuf::from("a"));
    }

    #[test]
    fn identical_files_are_found_and_lookalikes_are_not() {
        let dir = temp("find");
        let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        fs::write(dir.join("a.bin"), &big).unwrap();
        fs::create_dir(dir.join("sub")).unwrap();
        fs::write(dir.join("sub").join("a copy.bin"), &big).unwrap();
        // the same size and the same first 64 KB, but its last byte differs: only the whole-file step tells it apart
        let mut tail = big.clone();
        *tail.last_mut().unwrap() ^= 1;
        fs::write(dir.join("tail.bin"), &tail).unwrap();
        // the same size, a different start
        let mut head = big.clone();
        head[0] ^= 1;
        fs::write(dir.join("head.bin"), &head).unwrap();
        // small identical files, all read in the second step
        fs::write(dir.join("s1.txt"), b"same small text").unwrap();
        fs::write(dir.join("s2.txt"), b"same small text").unwrap();
        // empty files are never duplicates
        fs::write(dir.join("e1"), b"").unwrap();
        fs::write(dir.join("e2"), b"").unwrap();

        let progress = Progress::default();
        let out = find(size_groups(&tree(&dir), 0, 1, &AtomicBool::new(false)), 2, &AtomicBool::new(false), &progress);
        assert!(!out.cancelled);
        assert_eq!(out.skipped, 0);
        assert_eq!(out.groups.len(), 2, "{:?}", out.groups);
        assert_eq!(out.groups[0].size, 200_000);
        assert_eq!(names(&out.groups[0]), vec!["a.bin", "a copy.bin"]);
        assert_eq!(names(&out.groups[1]), vec!["s1.txt", "s2.txt"]);
        assert_eq!(progress.phase(), Phase::Done);
        // the whole step read the three 200,000-byte files whose starts match, nothing else
        assert_eq!(progress.files_total.load(Ordering::Relaxed), 3);
        assert_eq!(progress.bytes_done.load(Ordering::Relaxed), 600_000);

        // the minimum leaves the small ones out
        let out = search(&dir, 1000);
        assert_eq!(out.groups.len(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_modified_time_is_a_filetime() {
        let dir = temp("filetime");
        let p = dir.join("f");
        fs::write(&p, b"x").unwrap();
        let (_, modified) = look(&p).unwrap();
        let ms = rf_core::format::filetime_to_unix_ms(modified);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        assert!((now - ms).abs() < 60_000, "{ms} against {now}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn hard_links_of_one_file_are_one_file() {
        let dir = temp("links");
        let body = vec![7u8; 100_000];
        fs::write(dir.join("one.bin"), &body).unwrap();
        fs::hard_link(dir.join("one.bin"), dir.join("one link.bin")).unwrap();
        // a link alone is not a duplicate
        assert!(search(&dir, 1).groups.is_empty());
        // a real copy beside them: two files, the link noted on the file it names
        fs::write(dir.join("two.bin"), &body).unwrap();
        let out = search(&dir, 1);
        assert_eq!(out.groups.len(), 1);
        let g = &out.groups[0];
        assert_eq!(g.files.len(), 2);
        assert_eq!(g.wasted(), 100_000);
        assert_eq!(g.files.iter().map(|d| d.links.len()).sum::<usize>(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_copy_with_other_names_frees_nothing() {
        let d = |p: &str, links: usize| Dup { path: p.into(), modified: 0, links: vec![PathBuf::from("other"); links], protected: false };
        // three plain copies: two can go
        let g = Group { size: 10, files: vec![d("a", 0), d("b", 0), d("c", 0)] };
        assert_eq!(g.wasted(), 20);
        // one of them has another name: it is the one kept, the two plain ones free their size
        let g = Group { size: 10, files: vec![d("a", 1), d("b", 0), d("c", 0)] };
        assert_eq!(g.wasted(), 20);
        // every copy has other names: putting a name away frees nothing
        let g = Group { size: 10, files: vec![d("a", 1), d("b", 2)] };
        assert_eq!(g.wasted(), 0);
    }

    #[test]
    fn a_file_gone_since_the_tree_was_made_is_skipped() {
        let dir = temp("gone");
        for n in ["x", "y", "z"] {
            fs::write(dir.join(n), b"twelve bytes").unwrap();
        }
        let t = tree(&dir);
        fs::remove_file(dir.join("z")).unwrap();
        let groups = size_groups(&t, 0, 1, &AtomicBool::new(false));
        let out = find(groups, 1, &AtomicBool::new(false), &Progress::default());
        assert_eq!(out.skipped, 1);
        assert_eq!(out.groups.len(), 1);
        assert_eq!(out.groups[0].files.len(), 2);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_named_pipe_is_never_opened() {
        let dir = temp("fifo");
        fs::write(dir.join("a"), b"0123456789").unwrap();
        fs::write(dir.join("b"), b"0123456789").unwrap();
        let t = tree(&dir);
        // the tree saw a regular file; by the search it is a pipe, which an open would wait on forever
        fs::remove_file(dir.join("b")).unwrap();
        let fifo = std::ffi::CString::new(dir.join("b").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let out = find(size_groups(&t, 0, 1, &AtomicBool::new(false)), 1, &AtomicBool::new(false), &Progress::default());
        assert_eq!((out.skipped, out.groups.len()), (1, 0));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_cancelled_search_finds_nothing() {
        let dir = temp("cancel");
        fs::write(dir.join("a"), b"0123456789").unwrap();
        fs::write(dir.join("b"), b"0123456789").unwrap();
        let groups = size_groups(&tree(&dir), 0, 1, &AtomicBool::new(false));
        let out = find(groups, 1, &AtomicBool::new(true), &Progress::default());
        assert!(out.cancelled);
        assert!(out.groups.is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_changed_file_is_told() {
        let dir = temp("changed");
        let p = dir.join("f");
        fs::write(&p, b"abc").unwrap();
        let (size, modified) = look(&p).unwrap();
        assert!(unchanged(&p, size, modified));
        fs::write(&p, b"abcd").unwrap();
        assert!(!unchanged(&p, size, modified));
        assert!(!unchanged(&dir.join("nothing"), size, modified));
        // a link to a file with the same size and time is not that file
        fs::write(&p, b"abc").unwrap();
        let (size, modified) = look(&p).unwrap();
        std::os::unix::fs::symlink(&p, dir.join("link")).unwrap();
        assert!(!unchanged(&dir.join("link"), size, modified));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_search_under_a_folder_stays_in_it() {
        let dir = temp("under");
        fs::create_dir(dir.join("in")).unwrap();
        fs::write(dir.join("in").join("a"), b"same").unwrap();
        fs::write(dir.join("in").join("b"), b"same").unwrap();
        fs::write(dir.join("c"), b"same").unwrap();
        let t = tree(&dir);
        let under = t.find(&dir.join("in")).unwrap();
        let groups = size_groups(&t, under, 1, &AtomicBool::new(false));
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].len(), 2);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn what_the_system_keeps_is_protected() {
        let roots = vec![PathBuf::from("/usr"), PathBuf::from("/etc"), PathBuf::from("/home/me/.local/share/Trash")];
        let p = |path: &str| is_protected(Path::new(path), &roots);
        assert!(p("/usr/share/doc/libfoo/copyright"));
        assert!(p("/etc/alternatives/x"));
        assert!(p("/home/me/.local/share/Trash/files/a.txt"));
        // a name that only starts the same is not the folder, and case counts
        assert!(!p("/usr-backup/a"));
        assert!(!p("/home/me/USR/a"));
        assert!(!p("/home/me/Documents/a.pdf"));
        // the trash a mounted disk keeps at its root
        assert!(p("/media/me/stick/.Trash-1000/files/a.jpg"));
        assert!(p("/mnt/data/.Trash/1000/files/a.jpg"));
        assert!(!p("/mnt/data/.Trash-me/a.jpg"));
        assert!(!p("/mnt/data/.Trashcan/a.jpg"));
    }

    #[test]
    fn the_real_system_folders_are_listed() {
        let roots = protected_roots();
        assert!(is_protected(Path::new("/usr/lib/os-release"), &roots));
        assert!(!is_protected(&std::env::temp_dir().join("x"), &roots));
    }

    #[test]
    fn par_map_keeps_the_order_and_does_every_item() {
        let items: Vec<u32> = (0..1000).collect();
        assert_eq!(par_map(&items, 4, |n| n * 2), items.iter().map(|n| n * 2).collect::<Vec<_>>());
        assert!(par_map(&[] as &[u32], 4, |n| *n).is_empty());
    }
}
