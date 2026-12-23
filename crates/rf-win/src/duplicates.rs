//! Duplicate files under a folder of a disk usage tree (#1378): files with the same content, found cheapest step first, each
//! step only on what the one before left:
//!
//! 1. the same size (from the tree, no disk access): a size no other file has rules a file out, and most files go here;
//! 2. the same first 64 KB, by a BLAKE3 hash (one short read each), and the same file: two hard links of one file are one file;
//! 3. the same whole content, by a BLAKE3 hash of the whole file.
//!
//! Empty files and files under the minimum size are left out. A cloud placeholder whose content is not on the disk is skipped
//! before it is opened, so that the search never downloads it; so is any reparse point (the tree has none either). A file that
//! cannot be read (in use, access denied) or that changed since the tree was made is skipped and counted, never an error for the
//! whole search. Blocking work: [`DupScan`] runs it on below-normal priority threads, one reader on a disk with a seek penalty
//! (a spinning one, where parallel reads only add seeks) and four on others.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};

use parking_lot::Mutex;
use rayon::prelude::*;
use rf_core::attrs;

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
    /// Last write time (FILETIME, 100 ns since 1601) when it was read: a file that no longer has it has changed since.
    pub modified: u64,
    /// Other names (hard links) of this very file found by the search; they are not copies and free nothing.
    pub links: Vec<PathBuf>,
    /// In a place Windows or a program keeps on purpose, or marked System: never ticked for removal by itself (#3251). The
    /// person can still tick it by hand.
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
    /// Files that shared a size with another but could not be compared: unreadable, a cloud placeholder, changed or gone.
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
/// `min` bytes or more count (and never empty ones). Paths are made only for those: a drive's million files cost one pass and a
/// map of sizes.
pub fn size_groups(tree: &DiskTree, under: u32, min: u64, cancel: &AtomicBool) -> Vec<Vec<Candidate>> {
    let min = min.max(1);
    let mut files = Vec::new();
    let mut stack = vec![under];
    // a further name of a hard link reads 0 in the tree (its file is counted at another name, issue 1155), but it is still a
    // name of that file: its size is asked for here, so that the link is found and noted on the file and not taken for a copy
    let size_of = |f: u32| if tree.is_extra_link(f) { std::fs::metadata(tree.path(f)).map_or(0, |m| m.len()) } else { tree.size(f) };
    while let Some(d) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return Vec::new();
        }
        if !tree.is_dir(d) {
            files.push((d, size_of(d)));
            continue;
        }
        for c in tree.children(d) {
            if tree.is_dir(c) {
                stack.push(c);
            } else {
                let size = size_of(c);
                if size >= min {
                    files.push((c, size));
                }
            }
        }
    }
    files.retain(|&(_, size)| size >= min);
    group_sizes(files.into_iter())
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

/// A file after its first read: who it is on its volume, and the hash of its start.
#[derive(Debug, Clone)]
struct Read1 {
    path: PathBuf,
    size: u64,
    modified: u64,
    protected: bool,
    /// (volume serial number, file index): the same pair is the same file under another name (a hard link).
    id: (u32, u64),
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

/// Attributes that rule a file out before it is opened: a placeholder whose content is elsewhere (opening or reading it
/// would download it), and any reparse point.
const SKIP_ATTRS: u32 = attrs::OFFLINE | attrs::RECALL_ON_OPEN | attrs::RECALL_ON_DATA_ACCESS | attrs::REPARSE_POINT | attrs::DIRECTORY;

/// Size, last write time and attributes, without opening the file (no recall of a placeholder).
fn look(path: &Path) -> Option<(u64, u64, u32)> {
    use windows::Win32::Storage::FileSystem::{GetFileAttributesExW, GetFileExInfoStandard, WIN32_FILE_ATTRIBUTE_DATA};
    let w = crate::wide::wide(path.as_os_str());
    let mut d = WIN32_FILE_ATTRIBUTE_DATA::default();
    // SAFETY: `w` is NUL-terminated and outlives the call; `d` is the struct GetFileExInfoStandard fills.
    unsafe { GetFileAttributesExW(windows::core::PCWSTR(w.as_ptr()), GetFileExInfoStandard, (&mut d as *mut WIN32_FILE_ATTRIBUTE_DATA).cast()) }.ok()?;
    let size = ((d.nFileSizeHigh as u64) << 32) | d.nFileSizeLow as u64;
    let modified = ((d.ftLastWriteTime.dwHighDateTime as u64) << 32) | d.ftLastWriteTime.dwLowDateTime as u64;
    Some((size, modified, d.dwFileAttributes))
}

/// Whether `path` is still the file a search read: the same size and last write time, and nothing that rules it out. Asked
/// right before the copies are put in the Recycle Bin.
pub fn unchanged(path: &Path, size: u64, modified: u64) -> bool {
    look(path).is_some_and(|(s, m, a)| s == size && m == modified && a & SKIP_ATTRS == 0)
}

/// The folders Windows and programs keep copies in on purpose: Windows, Program Files (both), ProgramData, as the shell says
/// where they are now (`SHGetKnownFolderPath`) plus the environment's names for them; lower case, trailing backslash (#3251).
pub fn protected_roots() -> Vec<String> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86, FOLDERID_Windows, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    let mut out: Vec<String> = Vec::new();
    for id in [&FOLDERID_Windows, &FOLDERID_ProgramFiles, &FOLDERID_ProgramFilesX86, &FOLDERID_ProgramData] {
        // SAFETY: the returned string is freed with CoTaskMemFree after it is copied.
        if let Ok(p) = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) } {
            let s = unsafe { p.to_string() }.ok();
            unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
            out.extend(s);
        }
    }
    for v in ["windir", "SystemRoot", "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "ProgramData"] {
        out.extend(std::env::var(v).ok());
    }
    let mut out: Vec<String> = out.into_iter().filter(|r| !r.is_empty()).map(|r| format!("{}\\", r.trim_end_matches('\\').to_lowercase())).collect();
    out.sort();
    out.dedup();
    out
}

/// Whether a file must not be ticked for removal by itself (#3251): under one of `roots` ([`protected_roots`]); or directly under
/// the root of any drive in a folder named like one of them (Windows on another drive, an old install's `\Windows`: wrongly
/// sparing a folder only costs one click, wrongly ticking one can break a driver or Windows); in the Recycle Bin or `System Volume
/// Information`; or marked System. Pure; case does not matter, and `C:\WindowsApps-mine` is not `C:\Windows`.
pub fn is_protected(path: &Path, attributes: u32, roots: &[String]) -> bool {
    if attributes & attrs::SYSTEM != 0 {
        return true;
    }
    let p = format!("{}\\", path.to_string_lossy().to_lowercase());
    if roots.iter().any(|r| p.starts_with(r.as_str())) {
        return true;
    }
    // below a drive's root (`c:\`): the first folder's name
    let bytes = p.as_bytes();
    if bytes.len() > 3 && bytes[1] == b':' && bytes[2] == b'\\' {
        let first = p[3..].split('\\').next().unwrap_or("");
        return matches!(first, "windows" | "program files" | "program files (x86)" | "programdata" | "$recycle.bin" | "system volume information");
    }
    false
}

/// Opens a file for reading, letting others read, write and delete it meanwhile (a search must not lock anyone out).
fn open(path: &Path) -> Option<File> {
    use windows::Win32::Storage::FileSystem::{FILE_FLAG_SEQUENTIAL_SCAN, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE};
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
        .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN.0)
        .open(path)
        .ok()
}

fn file_id(f: &File) -> Option<(u32, u64)> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is the open file's own and stays open for the call.
    unsafe { GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut info) }.ok()?;
    Some((info.dwVolumeSerialNumber, ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64))
}

/// Hashes up to `limit` bytes of `f` from where it stands. `None`: cancelled, a read failed, or the file ended early (it changed).
fn hash(f: &mut File, limit: u64, cancel: &AtomicBool, progress: &Progress) -> Option<[u8; 32]> {
    let mut h = blake3::Hasher::new();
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
    Some(*h.finalize().as_bytes())
}

/// The first read of a candidate: rules out what must not be opened or changed, then who the file is and the hash of its start.
fn read_start(c: &Candidate, roots: &[String], cancel: &AtomicBool, progress: &Progress) -> Option<Read1> {
    let (size, modified, a) = look(&c.path)?;
    if a & SKIP_ATTRS != 0 || size != c.size {
        return None;
    }
    let mut f = open(&c.path)?;
    let id = file_id(&f)?;
    let head = hash(&mut f, size.min(HEAD), cancel, progress)?;
    Some(Read1 { path: c.path.clone(), size, modified, protected: is_protected(&c.path, a, roots), id, head })
}

/// The whole-content hash of a file whose start was read. The file must still be the one read then.
fn read_whole(r: &Read1, cancel: &AtomicBool, progress: &Progress) -> Option<[u8; 32]> {
    let mut f = open(&r.path)?;
    if file_id(&f)? != r.id || f.metadata().ok()?.len() != r.size {
        return None;
    }
    hash(&mut f, r.size, cancel, progress)
}

/// Steps 2 and 3 over the size groups (see the module's comment). Blocking; `threads` readers.
pub fn find(groups: Vec<Vec<Candidate>>, threads: usize, cancel: &AtomicBool, progress: &Progress) -> Outcome {
    let pool = match rayon::ThreadPoolBuilder::new()
        .num_threads(threads.max(1))
        .thread_name(|i| format!("rf-duplicates-{i}"))
        .start_handler(|_| unsafe {
            use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        })
        .build()
    {
        Ok(p) => p,
        Err(e) => {
            log::warn!("duplicates: no thread pool: {e}");
            return Outcome::default();
        }
    };
    pool.install(|| find_in(groups, cancel, progress))
}

fn find_in(groups: Vec<Vec<Candidate>>, cancel: &AtomicBool, progress: &Progress) -> Outcome {
    let skipped = AtomicU32::new(0);
    let roots = protected_roots();
    let all: Vec<Candidate> = groups.into_iter().flatten().collect();
    progress.start(Phase::Starts, all.len() as u64, all.iter().map(|c| c.size.min(HEAD)).sum());
    // step 2: the starts, every file once
    let read: Vec<Read1> = all
        .par_iter()
        .filter_map(|c| {
            let r = read_start(c, &roots, cancel, progress);
            progress.files_done.fetch_add(1, Ordering::Relaxed);
            if r.is_none() && !cancel.load(Ordering::Relaxed) {
                skipped.fetch_add(1, Ordering::Relaxed);
            }
            r
        })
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
    let todo: Vec<&(Read1, Vec<PathBuf>)> = whole.iter().flatten().collect();
    progress.start(Phase::Whole, todo.len() as u64, todo.iter().map(|(r, _)| r.size).sum());
    let hashed: Mutex<HashMap<PathBuf, [u8; 32]>> = Mutex::default();
    todo.par_iter().for_each(|(r, _)| {
        let h = read_whole(r, cancel, progress);
        progress.files_done.fetch_add(1, Ordering::Relaxed);
        match h {
            Some(h) => {
                hashed.lock().insert(r.path.clone(), h);
            }
            None if !cancel.load(Ordering::Relaxed) => {
                skipped.fetch_add(1, Ordering::Relaxed);
            }
            None => {}
        }
    });
    if cancel.load(Ordering::Relaxed) {
        return Outcome { cancelled: true, ..Outcome::default() };
    }
    let hashed = hashed.into_inner();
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

/// How many files a search reads at once on the drive of `root`: one on a disk with a seek penalty, four elsewhere (and when it
/// cannot be told).
pub fn readers_for(root: &Path) -> usize {
    let letter = crate::diskusage::drive_letter(root);
    let penalty = letter.and_then(|l| crate::drives::seek_penalty(Path::new(&format!("{l}:\\"))));
    if penalty == Some(true) { 1 } else { 4 }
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
    use std::sync::atomic::AtomicBool;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rf-dups-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn search(dir: &Path, min: u64) -> Outcome {
        let tree = DiskTree::build(dir, &AtomicBool::new(false), &crate::diskusage::Progress::default());
        let groups = size_groups(&tree, 0, min, &AtomicBool::new(false));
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

        let out = search(&dir, 1);
        assert!(!out.cancelled);
        assert_eq!(out.skipped, 0);
        assert_eq!(out.groups.len(), 2, "{:?}", out.groups);
        assert_eq!(out.groups[0].size, 200_000);
        assert_eq!(names(&out.groups[0]), vec!["a.bin", "a copy.bin"]);
        assert_eq!(names(&out.groups[1]), vec!["s1.txt", "s2.txt"]);

        // the minimum leaves the small ones out
        let out = search(&dir, 1000);
        assert_eq!(out.groups.len(), 1);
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
        let tree = DiskTree::build(&dir, &AtomicBool::new(false), &crate::diskusage::Progress::default());
        fs::remove_file(dir.join("z")).unwrap();
        let groups = size_groups(&tree, 0, 1, &AtomicBool::new(false));
        let out = find(groups, 1, &AtomicBool::new(false), &Progress::default());
        assert_eq!(out.skipped, 1);
        assert_eq!(out.groups.len(), 1);
        assert_eq!(out.groups[0].files.len(), 2);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_cancelled_search_finds_nothing() {
        let dir = temp("cancel");
        fs::write(dir.join("a"), b"0123456789").unwrap();
        fs::write(dir.join("b"), b"0123456789").unwrap();
        let tree = DiskTree::build(&dir, &AtomicBool::new(false), &crate::diskusage::Progress::default());
        let groups = size_groups(&tree, 0, 1, &AtomicBool::new(false));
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
        let (size, modified, _) = look(&p).unwrap();
        assert!(unchanged(&p, size, modified));
        fs::write(&p, b"abcd").unwrap();
        assert!(!unchanged(&p, size, modified));
        assert!(!unchanged(&dir.join("nothing"), size, modified));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_search_under_a_folder_stays_in_it() {
        let dir = temp("under");
        fs::create_dir(dir.join("in")).unwrap();
        fs::write(dir.join("in").join("a"), b"same").unwrap();
        fs::write(dir.join("in").join("b"), b"same").unwrap();
        fs::write(dir.join("c"), b"same").unwrap();
        let tree = DiskTree::build(&dir, &AtomicBool::new(false), &crate::diskusage::Progress::default());
        let under = tree.find(&dir.join("in")).unwrap();
        let groups = size_groups(&tree, under, 1, &AtomicBool::new(false));
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].len(), 2);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn what_windows_and_programs_keep_is_protected() {
        let roots = vec![r"c:\windows\".to_string(), r"c:\program files\".to_string(), r"c:\programdata\".to_string()];
        let p = |path: &str, a: u32| is_protected(Path::new(path), a, &roots);
        assert!(p(r"C:\Windows\System32\DriverStore\FileRepository\nv\a.sys", 0));
        assert!(p(r"c:\WINDOWS\WinSxS\Backup\a.dll", 0));
        assert!(p(r"C:\Program Files\App\b.dll", 0));
        assert!(p(r"C:\ProgramData\NVIDIA Corporation\x.bin", 0));
        // a name that only starts the same is not the folder
        assert!(!p(r"C:\WindowsApps-mine\a.dll", 0));
        assert!(!p(r"C:\Program Files Old\b.dll", 0));
        assert!(!p(r"C:\Users\me\Documents\a.dll", 0));
        // marked System anywhere
        assert!(p(r"C:\Users\me\pagefile.sys", attrs::SYSTEM));
        assert!(!p(r"C:\Users\me\a.txt", attrs::HIDDEN));
        // the same folders at the root of another drive (a Windows installed there), the bin, System Volume Information
        assert!(p(r"D:\Windows\System32\a.dll", 0));
        assert!(p(r"D:\Program Files (x86)\App\a.dll", 0));
        assert!(p(r"E:\$Recycle.Bin\S-1-5-21\$R123.txt", 0));
        assert!(p(r"E:\System Volume Information\x", 0));
        // below the root only: D:\data\Windows is the person's own folder
        assert!(!p(r"D:\data\Windows\a.dll", 0));
        assert!(!p(r"D:\WindowsBackup\a.dll", 0));
    }

    #[test]
    fn the_real_system_folders_are_listed() {
        let roots = protected_roots();
        assert!(!roots.is_empty());
        assert!(roots.iter().all(|r| r.ends_with('\\') && *r == r.to_lowercase()));
        let windir = std::env::var("windir").unwrap();
        assert!(is_protected(&Path::new(&windir).join("System32").join("kernel32.dll"), 0, &roots));
    }
}
