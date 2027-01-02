//! Our own copy / move engine: many files at once with `CopyFile2` (attributes, times and
//! alternate data streams come along), instead of the shell engine's one-file-at-a-time
//! pipeline. Names that already exist at the destination are ours to handle too (like Files):
//! folders merge, and every clashing file is put to the user once, in one list (replace, skip
//! or keep both).
//!
//! * Moves on one volume are renames (instant); onto another volume a copy, after which each
//!   source file is deleted only once its copy checks out.
//! * "Replace" copies to a temporary name first and swaps it in at the end, so a failed or
//!   cancelled copy never costs the file that was there.
//! * Small files are spread over folders: threads writing into the same folder wait on its
//!   lock (20 000 files: ~3 400/s in folder order, ~6 500/s spread).
//! * Pause, a speed limit and byte-accurate progress run in CopyFile2's progress callback.
//! * Crash-safe: the planned job list goes to a journal (synced to disk) before the first byte
//!   is copied, and finished files are recorded as they complete. If the app dies mid-copy,
//!   [`interrupted`] finds the job on the next start and [`resume`] carries it on with the same
//!   decisions (conflicts aren't asked again); every file the journal or the destination says
//!   is done is re-checked against its source before it's skipped.
//!
//! Left to the shell engine, so behavior stays Explorer's where it matters: items containing
//! links / junctions, a folder into itself, paths that aren't plain file system paths, and
//! files that fail here (access denied, in use, …) — retried through the shell at the end,
//! which can ask for elevation.
//!
//! Blocking: call from a worker thread.

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::Storage::FileSystem::{
    COPY_FILE_FAIL_IF_EXISTS, COPY_FILE_NO_BUFFERING, COPY_FILE_RESTARTABLE, COPYFILE2_CALLBACK_CHUNK_FINISHED, COPYFILE2_EXTENDED_PARAMETERS, COPYFILE2_EXTENDED_PARAMETERS_V2, COPYFILE2_MESSAGE,
    COPYFILE2_MESSAGE_ACTION, COPYFILE2_PROGRESS_CANCEL, COPYFILE2_PROGRESS_CONTINUE, CopyFile2, FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAGS_AND_ATTRIBUTES, GetFileAttributesW, MOVE_FILE_FLAGS, MOVEFILE_REPLACE_EXISTING, MoveFileExW, SetFileAttributesW,
};
use windows::core::PCWSTR;

use crate::fileops::{Names, NoRoom, Tracker, Transfer};
use crate::wide::{exact, long_path};

/// Files above this size are copied unbuffered (no point filling the cache with them).
/// Files above this size are started first (they set the pace; small ones fill the gaps).
const BIG: u64 = 8 << 20;
/// With a journal, files above this size are copied restartably (Windows keeps the progress in
/// the target), so a copy cut off by a crash carries on mid-file instead of starting over. The
/// bookkeeping costs about 30 % (1 GB: 364 ms against 285 ms), and a file under 2 GB copies
/// again in about a second, so only the files where carrying on saves real time use it.
const RESTARTABLE_MIN: u64 = 2 << 30;
/// A rename counts like this many bytes of progress.
const RENAME_WEIGHT: u64 = 64 << 10;

/// How copies are checked after writing.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u8)]
pub enum Verify {
    #[default]
    Off,
    /// Same size and modification time.
    Quick,
    /// Same bytes, read back from the disk (not from the cache).
    Full,
}

/// A name that already exists at the destination.
#[derive(Clone, Debug)]
pub struct Conflict {
    pub src: PathBuf,
    pub dst: PathBuf,
    pub src_dir: bool,
    pub dst_dir: bool,
    pub src_size: u64,
    pub dst_size: u64,
    pub src_time: Option<SystemTime>,
    pub dst_time: Option<SystemTime>,
}

impl Conflict {
    /// A file against a folder (or the other way round): it can't replace, only skip or keep both.
    pub fn mismatched(&self) -> bool {
        self.src_dir != self.dst_dir
    }

    /// The answer for an engine that asks about one file at a time: [`Resolve::Newer`] by the two dates of this question.
    pub fn settled(&self, answer: Resolve) -> Resolve {
        match answer {
            Resolve::Newer if self.src_time.zip(self.dst_time).is_some_and(|(from, to)| from > to) => Resolve::Replace,
            Resolve::Newer => Resolve::Skip,
            other => other,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Resolve {
    Replace,
    Skip,
    KeepBoth,
    /// Kept beside the one there under this name ("Copy as…", discussion 1194). A name that is taken as well, or that is not a
    /// plain name, is numbered from there as KeepBoth numbers: never a replace.
    As(String),
    /// A folder over a folder: replace only the files in it that are newer here (issue 8997).
    Newer,
}

/// A name that stays in the folder it is given for: not empty, no separator, no drive or stream colon, not "." or "..".
fn plain_name(name: &str) -> bool {
    let n = name.trim();
    !n.is_empty() && n != "." && n != ".." && !n.contains(['\\', '/', ':']) && n == name
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Op {
    Copy,
    Rename,
}

/// One file to copy, or one item to rename into place.
#[derive(Clone, Debug)]
struct Job {
    src: PathBuf,
    dst: PathBuf,
    size: u64,
    op: Op,
    /// The destination exists and is to be replaced.
    replace: bool,
    /// A restartable copy cut off earlier: carry it on where it stopped.
    resume: bool,
}

/// What a transfer will do, worked out before anything is written.
#[derive(Default)]
struct Plan {
    /// Folders to create (copies), parents first.
    dirs: Vec<PathBuf>,
    jobs: Vec<Job>,
    conflicts: Vec<(Conflict, Job)>,
    /// (source, destination) of every item this transfer creates, for undo.
    undo: Vec<(PathBuf, PathBuf)>,
    /// (source folder, its new copy): attributes are copied once the contents are in.
    new_dirs: Vec<(PathBuf, PathBuf)>,
    /// Source folders whose contents are taken file by file (moves remove them when empty).
    src_dirs: Vec<PathBuf>,
    /// Top-level sources for the shell engine.
    whole: Vec<PathBuf>,
    /// "Keep both" folders that could not be planned, for the shell engine too: each into its own parent, under its new name.
    apart: Vec<DirFallback>,
    /// Destination paths this plan writes (lowercase), so "keep both" picks a free name.
    taken: HashSet<String>,
    /// A file and a folder named "a.b" take their numbers on different sides of the dot.
    next_number: HashMap<(PathBuf, bool), usize>,
    /// Bytes of the files that are replaced.
    replaced: u64,
    /// What was asked for (the sources and the destination), to find out after an error whether one of them went away.
    ends: Option<(Vec<PathBuf>, PathBuf)>,
    replacements: Replacements,
    /// Junctions inside the folders of a move to another drive (`keep_links`): the junction and its new place.
    links: Vec<(PathBuf, PathBuf)>,
    /// A junction inside a folder is made again at the destination, instead of leaving the whole folder to the shell.
    keep_links: bool,
    /// Only for a copy from the command line that asks about junctions.
    junctions: Option<CopyLinks>,
    /// The transfer's cancel button: a folder with very many files is not listed to its end for nothing (issue 9435). The walk then ends
    /// as it does on a link, and [`execute`] throws the plan away.
    cancel: Arc<AtomicBool>,
}

/// Windows can retry a failed copy long after the user chose Replace. Keep that answer for the two files it was about.
#[derive(Default)]
struct Replacements(HashMap<(PathBuf, PathBuf), (u64, SystemTime)>);

impl Replacements {
    fn remember(&mut self, c: Conflict) {
        if !c.src_dir && !c.dst_dir && let Some(time) = c.dst_time {
            self.0.insert((c.src, c.dst), (c.dst_size, time));
        }
    }

    fn still_confirmed(&self, pair: &(PathBuf, PathBuf)) -> bool {
        let Some(&(size, time)) = self.0.get(pair) else { return false };
        let file = |p: &Path| std::fs::symlink_metadata(exact(p)).ok().filter(|m| m.is_file() && !is_reparse(m));
        file(&pair.0).is_some() && file(&pair.1).is_some_and(|m| m.len() == size && m.modified().ok() == Some(time))
    }

    /// The file at the destination is not the one the user agreed to replace any more: it was saved again while the copy ran, which
    /// for a large file or a long list is minutes. (A file that is gone is in nobody's way.)
    fn changed_since(&self, src: &Path, dst: &Path) -> bool {
        let Some(&(size, time)) = self.0.get(&(src.to_path_buf(), dst.to_path_buf())) else { return false };
        std::fs::symlink_metadata(exact(dst)).is_ok_and(|m| m.len() != size || m.modified().ok() != Some(time))
    }
}

/// Whether two paths are the same file or folder (volume serial and file index).
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
    // (std opens long paths and resolves `..`; no access rights needed, folders too)
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let id = |p: &Path| -> Option<(u32, u32, u32)> {
        let f = std::fs::OpenOptions::new()
            .access_mode(0)
            .share_mode(7)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(exact(p))
            .ok()?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        unsafe { GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut info) }.ok()?;
        Some((info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow))
    };
    matches!((id(a), id(b)), (Some(x), Some(y)) if x == y)
}

#[cfg(test)]
thread_local! { static ID_LISTINGS: Cell<usize> = const { Cell::new(0) }; }

/// A folder's volume serial and, where the file system lists them, its items' file ids by name.
fn listed_ids(dir: &Path, cancel: &AtomicBool) -> Option<(u32, Option<HashMap<OsString, u128>>)> {
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{ERROR_NO_MORE_FILES, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ID_EXTD_DIR_INFO, FileIdExtdDirectoryInfo, FileIdExtdDirectoryRestartInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
    };
    #[cfg(test)]
    ID_LISTINGS.set(ID_LISTINGS.get() + 1);
    const FILE_LIST_DIRECTORY: u32 = 1;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let f = std::fs::OpenOptions::new().access_mode(FILE_LIST_DIRECTORY).share_mode(7).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(exact(dir)).ok()?;
    let h = HANDLE(f.as_raw_handle());
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(h, &mut info) }.ok()?;
    let mut ids = HashMap::new();
    // u64 elements: the records hold 8-byte fields
    let mut buf = vec![0u64; 8 * 1024];
    let mut class = FileIdExtdDirectoryRestartInfo;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        if let Err(e) = unsafe { GetFileInformationByHandleEx(h, class, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32) } {
            let done = class == FileIdExtdDirectoryInfo && e.code() == ERROR_NO_MORE_FILES.to_hresult();
            return Some((info.dwVolumeSerialNumber, done.then_some(ids)));
        }
        class = FileIdExtdDirectoryInfo;
        let base = buf.as_ptr().cast::<u8>();
        let mut off = 0;
        loop {
            let e = unsafe { &*base.add(off).cast::<FILE_ID_EXTD_DIR_INFO>() };
            let name = unsafe { std::slice::from_raw_parts(e.FileName.as_ptr(), e.FileNameLength as usize / 2) };
            ids.insert(OsString::from_wide(name), u128::from_le_bytes(e.FileId.Identifier));
            if e.NextEntryOffset == 0 {
                break;
            }
            off += e.NextEntryOffset as usize;
        }
    }
}

fn key(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
}

pub(crate) fn is_reparse(m: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
}

/// A link or junction somewhere in the tree, or a folder that could not be listed to its end (what was not listed would be left out
/// without a word): the shell copes with those.
struct HasLink;

fn go_on(cancel: &AtomicBool) -> Result<(), HasLink> {
    if cancel.load(Ordering::Relaxed) { Err(HasLink) } else { Ok(()) }
}

/// How the copy command treats directory junctions when the caller chooses to handle them without the shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Junctions {
    Skip,
    Fail,
    /// Keep the original targets, even for links that lead back into the source folder.
    Keep,
}

#[derive(Default)]
struct CopyLinks {
    keep: bool,
    skipped: BTreeSet<PathBuf>,
    /// New name and original target. A copy must never remove the original junction as a move does.
    make: Vec<(PathBuf, PathBuf)>,
}

/// Only directory junctions. A mounted drive or a cloud file also has a reparse tag.
fn record_junction(links: &mut Option<CopyLinks>, src: &Path, dst: Option<&Path>) -> bool {
    let Some(links) = links else { return false };
    let Some(target) = crate::junction::target(&exact(src)) else { return false };
    if links.keep {
        let Some(dst) = dst else { return false };
        links.make.push((dst.to_path_buf(), target));
    } else {
        links.skipped.insert(src.to_path_buf());
    }
    true
}

impl Plan {
    /// Plans one top-level source; on a link inside it, nothing of it is kept and it goes to
    /// the shell whole. `name`: the one it arrives under, when that is not its own.
    fn top(&mut self, src: &Path, dest_dir: &Path, rename: bool, name: Option<&std::ffi::OsStr>) {
        let Some(name) = name.or(src.file_name()) else {
            self.whole.push(src.to_path_buf());
            return;
        };
        let dst = dest_dir.join(name);
        let meta = match std::fs::symlink_metadata(exact(src)) {
            Ok(m) if !is_reparse(&m) => m,
            Ok(_) if record_junction(&mut self.junctions, src, Some(&dst)) => return,
            _ => {
                self.whole.push(src.to_path_buf());
                return;
            }
        };
        // a folder into itself or below itself: the shell refuses it with its own message
        if meta.is_dir() && inside(dest_dir, src) {
            self.whole.push(src.to_path_buf());
            return;
        }
        let mut sub = Plan {
            taken: std::mem::take(&mut self.taken),
            next_number: std::mem::take(&mut self.next_number),
            keep_links: self.keep_links,
            junctions: self.junctions.take(),
            cancel: self.cancel.clone(),
            ..Default::default()
        };
        let result = sub.visit(src, &dst, &meta, rename);
        self.junctions = sub.junctions.take();
        match result {
            Ok(()) => {
                self.taken = std::mem::take(&mut sub.taken);
                self.next_number = sub.next_number;
                self.dirs.extend(sub.dirs);
                self.jobs.extend(sub.jobs);
                self.conflicts.extend(sub.conflicts);
                self.undo.extend(sub.undo);
                self.new_dirs.extend(sub.new_dirs);
                self.src_dirs.extend(sub.src_dirs);
                self.links.extend(sub.links);
            }
            Err(HasLink) => {
                // drop what it reserved
                let mut taken = std::mem::take(&mut sub.taken);
                for j in sub.jobs.iter().chain(sub.conflicts.iter().map(|c| &c.1)) {
                    taken.remove(&key(&j.dst));
                }
                for d in sub.dirs.iter().chain(sub.links.iter().map(|l| &l.1)) {
                    taken.remove(&key(d));
                }
                self.taken = taken;
                self.whole.push(src.to_path_buf());
            }
        }
    }

    fn visit(&mut self, src: &Path, dst: &Path, meta: &std::fs::Metadata, rename: bool) -> Result<(), HasLink> {
        self.visit_known(src, dst, meta, rename, None)
    }

    /// [`Plan::visit`] with what a merge's listings said of `dst`: its metadata, and whether it is `src` itself.
    fn visit_known(&mut self, src: &Path, dst: &Path, meta: &std::fs::Metadata, rename: bool, known: Option<(std::fs::Metadata, bool)>) -> Result<(), HasLink> {
        // already planned by another source of this transfer (same name from two folders)
        if self.taken.contains(&key(dst)) {
            let free = self.free_name(dst, meta.is_dir());
            return self.visit(src, &free, meta, rename);
        }
        let (there, same) = match known {
            Some((d, same)) => (Some(d), same),
            None => {
                let there = std::fs::symlink_metadata(exact(dst)).ok();
                let same = there.is_some() && same_file(src, dst);
                (there, same)
            }
        };
        if self.junctions.is_some() && there.as_ref().is_some_and(is_reparse) {
            return Err(HasLink);
        }
        // the destination IS the source, reached by another path (Z: and \\nas\share, a
        // junction, subst): nothing to do. As a conflict, "Replace" wrote the file over itself
        // and a move then deleted the "source", the only copy.
        if same {
            return Ok(());
        }
        match there {
            None if rename => {
                self.taken.insert(key(dst));
                self.jobs.push(Job { src: src.into(), dst: dst.into(), size: RENAME_WEIGHT, op: Op::Rename, replace: false, resume: false });
                self.undo.push((src.into(), dst.into()));
            }
            None if meta.is_dir() => {
                self.new_tree(src, dst)?;
                self.undo.push((src.into(), dst.into()));
            }
            None => {
                self.taken.insert(key(dst));
                self.jobs.push(Job { src: src.into(), dst: dst.into(), size: meta.len(), op: Op::Copy, replace: false, resume: false });
                self.undo.push((src.into(), dst.into()));
            }
            // folder onto folder: merge, item by item
            Some(d) if meta.is_dir() && d.is_dir() && !is_reparse(&d) => {
                self.src_dirs.push(src.into());
                let cancel = self.cancel.clone();
                let going = || !cancel.load(Ordering::Relaxed);
                let items: Vec<(OsString, std::io::Result<std::fs::Metadata>)> =
                    std::fs::read_dir(exact(src)).and_then(|rd| rd.take_while(|_| going()).map(|e| e.map(|e| (e.file_name(), e.metadata()))).collect()).map_err(|_| HasLink)?;
                go_on(&cancel)?;
                // each folder listed once instead of up to four opens per item, unless the destination
                // holds far more than comes in; an item the listings can't answer for is looked at on its own
                let most = items.len().saturating_mul(64);
                let listed: HashMap<OsString, std::fs::Metadata> = std::fs::read_dir(exact(dst))
                    .map(|r| r.take(most + 1).take_while(|_| going()).flatten().filter_map(|e| Some((e.file_name(), e.metadata().ok()?))).collect())
                    .unwrap_or_default();
                // When no names match, reading both folders again for file IDs only delays the copy.
                let ids = std::cell::LazyCell::new(|| (listed.len() <= most).then(|| listed_ids(src, &cancel).zip(listed_ids(dst, &cancel))).flatten());
                let one_file = |name: &OsString| -> Option<bool> {
                    let ((sv, s), (dv, d)) = ids.as_ref()?;
                    if sv != dv {
                        return Some(false);
                    }
                    let (a, b) = (*s.as_ref()?.get(name)?, *d.as_ref()?.get(name)?);
                    // (0 and all ones: no id from this file system)
                    let real = |x: u128| x != 0 && x != u128::MAX && x != u64::MAX as u128;
                    (real(a) && real(b)).then_some(a == b)
                };
                for (name, m) in items {
                    go_on(&self.cancel)?;
                    let m = m.map_err(|_| HasLink)?;
                    if is_reparse(&m) {
                        self.link(src.join(&name), dst.join(&name))?;
                        continue;
                    }
                    let known = listed.get(&name).and_then(|d| Some((d.clone(), one_file(&name)?)));
                    self.visit_known(&src.join(&name), &dst.join(&name), &m, rename, known)?;
                }
            }
            Some(d) => {
                use std::os::windows::fs::MetadataExt;
                let c = Conflict {
                    src: src.into(),
                    dst: dst.into(),
                    src_dir: meta.is_dir(),
                    dst_dir: d.is_dir(),
                    src_size: if meta.is_dir() { 0 } else { meta.len() },
                    dst_size: if d.is_dir() { 0 } else { d.file_size() },
                    src_time: meta.modified().ok(),
                    dst_time: d.modified().ok(),
                };
                if meta.is_dir() {
                    // walked now, so a link inside is found before anything is asked
                    check_tree(src, &mut self.junctions, &self.cancel)?;
                }
                let size = if rename { RENAME_WEIGHT } else { meta.len() };
                self.conflicts.push((c, Job { src: src.into(), dst: dst.into(), size, op: if rename { Op::Rename } else { Op::Copy }, replace: false, resume: false }));
            }
        }
        Ok(())
    }

    /// A link found inside a folder. A junction of a move to another drive is kept for the end ([`move_links`]) when nothing has its
    /// name there yet; any other link leaves the folder to the shell.
    ///
    /// WHY (issue 8423): the shell's engine moved the folder the junction leads to first, and then never came back from the junction,
    /// which led nowhere by then: the move stood near its end, one core busy, and the originals of everything else stayed too.
    fn link(&mut self, src: PathBuf, dst: PathBuf) -> Result<(), HasLink> {
        if record_junction(&mut self.junctions, &src, Some(&dst)) {
            return Ok(());
        }
        if !self.keep_links || crate::junction::target(&exact(&src)).is_none() || self.taken.contains(&key(&dst)) || std::fs::symlink_metadata(exact(&dst)).is_ok() {
            return Err(HasLink);
        }
        self.taken.insert(key(&dst));
        self.links.push((src, dst));
        Ok(())
    }

    /// A whole new folder: its folders and files (copies).
    fn new_tree(&mut self, src: &Path, dst: &Path) -> Result<(), HasLink> {
        self.taken.insert(key(dst));
        self.dirs.push(dst.into());
        self.new_dirs.push((src.into(), dst.into()));
        let mut stack = vec![(src.to_path_buf(), dst.to_path_buf())];
        while let Some((from, to)) = stack.pop() {
            let rd = std::fs::read_dir(exact(&from)).map_err(|_| HasLink)?;
            for e in rd {
                go_on(&self.cancel)?;
                let e = e.map_err(|_| HasLink)?;
                let m = e.metadata().map_err(|_| HasLink)?;
                if is_reparse(&m) {
                    self.link(from.join(e.file_name()), to.join(e.file_name()))?;
                    continue;
                }
                let (a, b) = (from.join(e.file_name()), to.join(e.file_name()));
                if m.is_dir() {
                    self.dirs.push(b.clone());
                    self.new_dirs.push((a.clone(), b.clone()));
                    stack.push((a, b));
                } else {
                    self.jobs.push(Job { src: a, dst: b, size: m.len(), op: Op::Copy, replace: false, resume: false });
                }
            }
        }
        Ok(())
    }

    /// Applies the user's answers to the conflicts.
    fn resolve(&mut self, answers: &[Resolve]) {
        let conflicts = std::mem::take(&mut self.conflicts);
        for ((c, mut job), r) in conflicts.into_iter().zip(answers.iter().cloned()) {
            let r = c.settled(r);
            let mut r = if r == Resolve::Replace && c.mismatched() { Resolve::KeepBoth } else { r };
            // Two sources of one name into one destination (issue 2190): the first "replace"
            // takes the name; a second would write over it, and a move would then delete both
            // sources leaving one file. It is kept beside it, as "keep both" does.
            if r == Resolve::Replace && self.taken.contains(&key(&job.dst)) {
                r = Resolve::KeepBoth;
            }
            match r {
                Resolve::Skip | Resolve::Newer => {}
                Resolve::Replace => {
                    job.replace = true;
                    self.replaced += c.dst_size;
                    self.replacements.remember(c);
                    self.taken.insert(key(&job.dst));
                    self.undo.push((job.src.clone(), job.dst.clone()));
                    self.jobs.push(job);
                }
                Resolve::KeepBoth | Resolve::As(_) => {
                    let wanted = match &r {
                        Resolve::As(name) if plain_name(name) => Some(c.dst.with_file_name(name)),
                        _ => None,
                    };
                    let dst = match wanted {
                        Some(w) if !self.taken.contains(&key(&w)) && std::fs::symlink_metadata(exact(&w)).is_err() => w,
                        Some(w) => self.free_name(&w, c.src_dir),
                        None => self.free_name(&c.dst, c.src_dir),
                    };
                    if job.op == Op::Rename || !c.src_dir {
                        self.taken.insert(key(&dst));
                        self.undo.push((job.src.clone(), dst.clone()));
                        self.jobs.push(Job { dst, ..job });
                    } else {
                        let planned = (self.dirs.len(), self.new_dirs.len(), self.jobs.len(), self.links.len());
                        if self.new_tree(&c.src, &dst).is_ok() {
                            self.undo.push((c.src.clone(), dst));
                        } else {
                            // half a folder is not copied: the shell gets it whole
                            self.dirs.truncate(planned.0);
                            self.new_dirs.truncate(planned.1);
                            self.jobs.truncate(planned.2);
                            self.links.truncate(planned.3);
                            self.taken.insert(key(&dst));
                            self.apart.push(DirFallback { src: c.src.clone(), parent: dst.parent().unwrap_or(Path::new("")).to_path_buf(), dst });
                        }
                    }
                }
            }
        }
    }

    /// "name (2).ext", "name (3).ext", … : keep counting within this transfer, as on Linux (#9171).
    fn free_name(&mut self, dst: &Path, is_dir: bool) -> PathBuf {
        let dir = dst.parent().unwrap_or(Path::new(""));
        let name = dst.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let (stem, ext) = match name.rfind('.') {
            Some(i) if i > 0 && !is_dir => (name[..i].to_string(), name[i..].to_string()),
            _ => (name.clone(), String::new()),
        };
        let group = (dst.to_path_buf(), is_dir);
        let start = self.next_number.get(&group).copied().unwrap_or(2);
        let (n, path) = (start..)
            .map(|n| (n, dir.join(format!("{stem} ({n}){ext}"))))
            .find(|(_, p)| !self.taken.contains(&key(p)) && std::fs::symlink_metadata(exact(p)).is_err())
            .expect("a free name");
        // Most names clash only once. Keep a number only when we had to look past (2).
        if n > 2 {
            self.next_number.insert(group, n + 1);
        }
        path
    }
}

/// Check for links even when a name conflict might keep this folder out of the copy.
fn check_tree(dir: &Path, links: &mut Option<CopyLinks>, cancel: &AtomicBool) -> Result<(), HasLink> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(exact(&d)).map_err(|_| HasLink)? {
            go_on(cancel)?;
            let e = e.map_err(|_| HasLink)?;
            let m = e.metadata().map_err(|_| HasLink)?;
            if is_reparse(&m) {
                if record_junction(links, &d.join(e.file_name()), None) {
                    continue;
                }
                return Err(HasLink);
            }
            if m.is_dir() {
                stack.push(d.join(e.file_name()));
            }
        }
    }
    Ok(())
}

/// Plans `sources` into `dest_dir`: what goes where, and what clashes.
#[cfg(test)]
fn plan(sources: &[PathBuf], dest_dir: &Path, rename: bool, names: &Names) -> Plan {
    plan_with(sources, dest_dir, rename, names, false, &Default::default())
}

/// [`plan`], and whether junctions inside the folders are kept (`Plan::keep_links`).
fn plan_with(sources: &[PathBuf], dest_dir: &Path, rename: bool, names: &Names, keep_links: bool, cancel: &Arc<AtomicBool>) -> Plan {
    let mut p = Plan { keep_links, cancel: cancel.clone(), ..Default::default() };
    for s in sources {
        if go_on(cancel).is_err() {
            break;
        }
        p.top(s, dest_dir, rename, names.get(s).map(|n| n.as_os_str()));
    }
    p
}

/// Big files first, then the rest taken from each folder in turn.
fn order(jobs: Vec<Job>) -> Vec<Job> {
    let (mut big, small): (Vec<Job>, Vec<Job>) = jobs.into_iter().partition(|j| j.size >= BIG);
    big.sort_by_key(|j| std::cmp::Reverse(j.size));
    let mut folders: Vec<std::collections::VecDeque<Job>> = Vec::new();
    let mut at: std::collections::HashMap<PathBuf, usize> = Default::default();
    for j in small {
        let parent = j.dst.parent().unwrap_or(Path::new(""));
        let ix = match at.get(parent) {
            Some(&ix) => ix,
            None => {
                let ix = folders.len();
                folders.push(Default::default());
                at.insert(parent.to_path_buf(), ix);
                ix
            }
        };
        folders[ix].push_back(j);
    }
    let mut out = big;
    // Only folders that still hold files take a turn. Checking every folder on every round
    // costs rounds times folders when one folder holds most of the files.
    let mut live: std::collections::VecDeque<usize> = (0..folders.len()).collect();
    while let Some(ix) = live.pop_front() {
        if let Some(j) = folders[ix].pop_front() {
            out.push(j);
        }
        if !folders[ix].is_empty() {
            live.push_back(ix);
        }
    }
    out
}

/// Progress, pause, speed limit and cancel, shared by the copy threads.
struct Run<'a> {
    tracker: &'a Tracker,
    /// In temporary names (".name.<tag>.rfpart"): the journal's id (the same when the job is
    /// resumed, so a restartable copy finds its partial file again), else the process id.
    tag: String,
    /// Journaled: big copies between local paths can be restarted mid-file.
    restartable: bool,
    total: u64,
    done: AtomicU64,
    /// Turned non-zero to stop CopyFile2 (it removes the partial file).
    cancel: AtomicI32,
    /// Speed limit clock: (since, bytes counted since then).
    clock: Mutex<(Instant, u64)>,
    last_report: Mutex<Instant>,
    /// The files the user agreed to replace, as they were then.
    replacements: &'a Replacements,
}

impl Run<'_> {
    /// Asked right before the new file takes the old one's place. Refused, the item goes to Windows' copy without the answer, which
    /// asks about the file that is there now.
    fn may_replace(&self, j: &Job) -> windows::core::Result<()> {
        if j.replace && self.replacements.changed_since(&j.src, &j.dst) {
            log::info!("fastcopy: {} was changed since the replace was agreed to", j.dst.display());
            return Err(windows::Win32::Foundation::ERROR_FILE_EXISTS.to_hresult().into());
        }
        Ok(())
    }

    fn cancelled(&self) -> bool {
        if self.tracker.cancel.load(Ordering::Relaxed) {
            self.cancel.store(1, Ordering::Relaxed);
        }
        self.cancel.load(Ordering::Relaxed) != 0
    }

    /// Blocks while paused; the paused time doesn't count against the speed limit.
    fn wait_if_paused(&self) {
        if !self.tracker.paused.load(Ordering::Relaxed) {
            return;
        }
        let from = Instant::now();
        while self.tracker.paused.load(Ordering::Relaxed) && !self.cancelled() {
            std::thread::sleep(Duration::from_millis(100));
        }
        let mut c = self.clock.lock().unwrap();
        c.0 += from.elapsed();
    }

    fn add(&self, bytes: u64, name: Option<&Path>) {
        self.done.fetch_add(bytes, Ordering::Relaxed);
        let limit = self.tracker.limit.load(Ordering::Relaxed);
        if limit > 0 {
            let wait = {
                let mut c = self.clock.lock().unwrap();
                c.1 += bytes;
                let due = Duration::from_secs_f64(c.1 as f64 / limit as f64);
                due.saturating_sub(c.0.elapsed())
            };
            if !wait.is_zero() {
                std::thread::sleep(wait.min(Duration::from_millis(500)));
            }
        }
        let mut last = self.last_report.lock().unwrap();
        if last.elapsed() >= Duration::from_millis(50) {
            *last = Instant::now();
            drop(last);
            self.report(name);
        }
    }

    fn report(&self, name: Option<&Path>) {
        let d = self.done.load(Ordering::Relaxed).min(self.total);
        let permille = (d as u128 * 1000 / self.total.max(1) as u128) as u32;
        // the bytes first: the interface reads them when the report below reaches it
        self.tracker.bytes.set(d, self.total);
        (self.tracker.on_progress)(1000, permille, name.and_then(|n| n.file_name()).map(|n| n.to_string_lossy().into_owned()));
    }
}

/// CopyFile2's per-file callback context.
struct FileCtx<'a> {
    run: &'a Run<'a>,
    name: &'a Path,
    sent: Cell<u64>,
}

unsafe extern "system" fn on_chunk(msg: *const COPYFILE2_MESSAGE, ctx: *const core::ffi::c_void) -> COPYFILE2_MESSAGE_ACTION {
    // SAFETY: CopyFile2 calls back on the copying thread while `ctx` (a FileCtx on that
    // thread's stack) is alive.
    let (msg, ctx) = unsafe { (&*msg, &*(ctx as *const FileCtx)) };
    if msg.Type == COPYFILE2_CALLBACK_CHUNK_FINISHED {
        let total = unsafe { msg.Info.ChunkFinished.uliTotalBytesTransferred };
        let delta = total.saturating_sub(ctx.sent.replace(total));
        ctx.run.add(delta, Some(ctx.name));
    }
    ctx.run.wait_if_paused();
    if ctx.run.cancelled() { COPYFILE2_PROGRESS_CANCEL } else { COPYFILE2_PROGRESS_CONTINUE }
}

/// A handle on `src` held while it is copied, that lets it be read and written but not deleted, moved or renamed: issue 608, a
/// source deleted mid-copy (CopyFile2 lets it go) was copied on to the end and only then reported missing. Now deleting it says it is
/// in use, as Explorer does while it copies a file. It has read access, never used: a handle with attributes access alone keeps no
/// sharing, so it would hold nothing. `None` when it can't be had, and the copy goes on without it.
fn hold_source(src: &Path) -> Option<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ_WRITE: u32 = 1 | 2;
    std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ_WRITE).open(exact(src)).ok()
}

/// Sources at least this big are held while they are copied ([`hold_source`]).
const HOLD_MIN: u64 = 1 << 20;

/// Restartable copies use smaller chunks and are much slower with an SMB source or destination (issue 938).
/// A network copy cut off by a crash starts that file over; the journal still skips completed files. So does one that goes past the
/// cache ([`past_cache`]): a restartable copy writes through the cache whatever else it is asked (measured: as long to write back with
/// both flags as through the cache alone), and starting over costs an NVMe drive about a second for every 2 GB. The resume asks this
/// same question, so it never takes such a file's partial copy for one that can be carried on.
fn copies_restartably(journal: bool, size: u64, src: &Path, dst: &Path) -> bool {
    journal && size >= RESTARTABLE_MIN && !crate::drives::is_network_path(src) && !crate::drives::is_network_path(dst) && !past_cache(size, src, dst)
}

/// `restart`: carry on a restartable copy into an existing partial `dst`.
fn copy_file(src: &Path, dst: &Path, size: u64, run: &Run, restart: bool) -> windows::core::Result<()> {
    // (let go when this returns: a move deletes the source after it). Only a file big enough to take a while is held: the second
    // handle more than doubled the time of each small file (10,000 files of 4 KB to another NVMe: 2.46 s held, 1.03 s not),
    // most likely because CopyFile2 then can't take its oplock on the source, and a file copied in well
    // under a millisecond has no time to be deleted halfway (issue 608 was about big files).
    let _held = (size >= HOLD_MIN).then(|| hold_source(src)).flatten();
    let (s, d) = (long_path(src), long_path(dst));
    let mut flags = if restart { 0 } else { COPY_FILE_FAIL_IF_EXISTS.0 };
    if past_cache(size, src, dst) {
        flags |= COPY_FILE_NO_BUFFERING.0;
    }
    let restartable = copies_restartably(run.restartable, size, src, dst);
    if restartable {
        flags |= COPY_FILE_RESTARTABLE.0;
    }
    let ctx = FileCtx { run, name: src, sent: Cell::new(0) };
    let params = COPYFILE2_EXTENDED_PARAMETERS {
        dwSize: std::mem::size_of::<COPYFILE2_EXTENDED_PARAMETERS>() as u32,
        dwCopyFlags: windows::Win32::Storage::FileSystem::COPYFILE_FLAGS(flags),
        pfCancel: run.cancel.as_ptr() as *mut windows_core::BOOL,
        pProgressRoutine: Some(on_chunk),
        pvCallbackContext: &ctx as *const FileCtx as *mut core::ffi::c_void,
    };
    let mut r = Err(windows::core::Error::from(E_INVALIDARG));
    if !restartable && big_blocks(size, src, dst) {
        let big = COPYFILE2_EXTENDED_PARAMETERS_V2 {
            dwSize: std::mem::size_of::<COPYFILE2_EXTENDED_PARAMETERS_V2>() as u32,
            dwCopyFlags: params.dwCopyFlags,
            pfCancel: params.pfCancel,
            pProgressRoutine: params.pProgressRoutine,
            pvCallbackContext: params.pvCallbackContext,
            ioDesiredSize: BIG_BLOCK,
            ..Default::default()
        };
        // (the first fields are the older structure's: `dwSize` tells Windows which of the two it was given)
        r = unsafe { CopyFile2(PCWSTR(s.as_ptr()), PCWSTR(d.as_ptr()), Some((&raw const big).cast())) };
    }
    // small files, and Windows 10, which does not know the newer structure and refuses it before it touches a file
    if r.as_ref().is_err_and(|e| e.code() == E_INVALIDARG) {
        r = unsafe { CopyFile2(PCWSTR(s.as_ptr()), PCWSTR(d.as_ptr()), Some(&params)) };
    }
    // whatever the callback didn't count (an empty file reports no chunk)
    run.add(size.max(1).saturating_sub(ctx.sent.get()), None);
    r
}

/// How much Windows is asked to read and write at a time for a file that is worth it ([`big_blocks`]).
const BIG_BLOCK: u32 = 16 << 20;

/// Whether a copy is asked for in blocks of [`BIG_BLOCK`] and not in Windows' own, smaller ones: a file of 64 MB or more between
/// internal NVMe drives, or inside one. Measured 2026-12-26 from one NVMe drive to another, the source in the file cache already, own
/// blocks / 16 MB: 4.3 GB past the cache 2.3 s / 1.0 s, 1 GB through it 0.24 s / 0.21 s; 8, 32 and 64 MB were no better. On a slow disk
/// or a network a block that size would take long, and the progress and Cancel wait for it, so there it stays Windows' choice.
fn big_blocks(size: u64, src: &Path, dst: &Path) -> bool {
    size >= 64 << 20 && [src, dst].iter().all(|p| is_nvme(crate::drives::disk_kind(p)) && is_nvme(kind_for(p)))
}

/// A file of at least this size is written past the file cache where the disks allow it ([`past_cache`]).
const PAST_CACHE_MIN: u64 = 2 << 30;

/// Whether a file of `size` bytes skips the file cache (`COPY_FILE_NO_BUFFERING`): the very big ones, from one internal NVMe drive to
/// another.
///
/// Through the cache such a copy is reported done long before it is on the disk: Windows writes the cache back for up to a minute
/// afterwards, while the disk stays busy and the cache has pushed out what other programs had in it. Measured 2026-12-26, NVMe to
/// NVMe, done / on the disk: a 4.3 GB file 1.7 s / 28 s through the cache and 1.7 to 1.8 s / the same past it; four files of 2 GB at
/// once 1.6 s / 23 to 28 s and 1.5 to 1.7 s / the same.
///
/// Everything else keeps the cache. A 1 GB file is done in 0.3 s there and takes 0.5 s past it. Inside one drive it made no
/// difference for the big files (3 to 10 s either way), and 120 files of about 27 MB copied at once took 0.75 s through the cache and
/// 1.4 s past it. A disk that is not known to be an internal NVMe drive may be slower than the memory and would hold the copy up.
fn past_cache(size: u64, src: &Path, dst: &Path) -> bool {
    // (asked of Windows, not of the kind chosen by hand in Settings › Advanced, except that a drive marked as anything else there
    // is taken at that word)
    size >= PAST_CACHE_MIN
        && volume_key(src) != volume_key(dst)
        && [src, dst].iter().all(|p| is_nvme(crate::drives::disk_kind(p)) && is_nvme(kind_for(p)))
}

fn is_nvme(kind: crate::drives::DiskKind) -> bool {
    matches!(kind, crate::drives::DiskKind::NvmeSsd | crate::drives::DiskKind::DramlessSsd)
}

/// Moves `from` over `to` (replacing it when asked), clearing a read-only flag in the way.
fn move_into_place(from: &Path, to: &Path, replace: bool) -> windows::core::Result<()> {
    let (f, t) = (long_path(from), long_path(to));
    let flags = if replace { MOVEFILE_REPLACE_EXISTING } else { MOVE_FILE_FLAGS(0) };
    let r = unsafe { MoveFileExW(PCWSTR(f.as_ptr()), PCWSTR(t.as_ptr()), flags) };
    if r.is_err() && replace {
        unsafe {
            let a = GetFileAttributesW(PCWSTR(t.as_ptr()));
            if a != u32::MAX && a & FILE_ATTRIBUTE_READONLY.0 != 0 {
                let _ = SetFileAttributesW(PCWSTR(t.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(a & !FILE_ATTRIBUTE_READONLY.0));
                return MoveFileExW(PCWSTR(f.as_ptr()), PCWSTR(t.as_ptr()), flags);
            }
        }
    }
    r
}

/// A temporary name next to `dst` for a copy that replaces it.
fn part_name(dst: &Path, tag: &str) -> PathBuf {
    crate::wide::replacement_part(dst, ".", tag)
}

/// A copy into `to`; a resumed one carries on, and starts over if Windows can't (the partial
/// file is removed first).
fn copy_or_resume(j: &Job, to: &Path, run: &Run) -> windows::core::Result<()> {
    if j.resume && std::fs::symlink_metadata(exact(to)).is_ok() {
        match copy_file(&j.src, to, j.size, run, true) {
            Ok(()) => {
                log::info!("fastcopy: carried on {} where it stopped", j.dst.display());
                return Ok(());
            }
            Err(e) if run.cancelled() => return Err(e),
            Err(e) => {
                log::info!("fastcopy: resume of {} failed ({e}), copying it again", j.dst.display());
                let _ = std::fs::remove_file(exact(to));
            }
        }
    }
    copy_file(&j.src, to, j.size, run, false)
}

/// Whether a copy into a WSL distribution drops the download mark Windows writes beside it (Settings > Files & folders). Set by
/// the app before each transfer.
pub static DROP_WSL_ZONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether `p` is inside a WSL distribution (`\\wsl.localhost\<distro>` or `\\wsl$\<distro>`, also in the `\\?\UNC\` spelling).
pub fn on_wsl(p: &Path) -> bool {
    let s = p.to_string_lossy().to_lowercase();
    let s = s.strip_prefix(r"\\?\unc\").or_else(|| s.strip_prefix(r"\\")).unwrap_or("");
    s.starts_with(r"wsl.localhost\") || s.starts_with(r"wsl$\")
}

/// The files the download mark becomes beside `file` on a WSL drive, in both spellings.
///
/// WHY (a user on Discord, 2026-11-20: "Automatically delete Zone.Identifier files that Windows creates after every new file is
/// copied into a WSL drive"): CopyFile2 brings a downloaded file's `Zone.Identifier` stream along. A WSL distribution's file system
/// has no streams, so its file server stores the stream as a file of its own named "file:Zone.Identifier", which Windows lists with
/// the colon as U+F03A (the private-use stand-in WSL gives characters Windows names can't have). Both spellings are tried: the
/// stream's own (the file server maps it to that file) and the listed one.
fn wsl_zone_files(file: &Path) -> [PathBuf; 2] {
    let mut a = file.as_os_str().to_owned();
    a.push(":Zone.Identifier");
    let mut b = file.as_os_str().to_owned();
    b.push("\u{F03A}Zone.Identifier");
    [PathBuf::from(a), PathBuf::from(b)]
}

/// Removes the download mark's file beside a copy that landed on a WSL drive, when the setting asks for it.
fn drop_wsl_zone(dst: &Path) {
    if !DROP_WSL_ZONE.load(Ordering::Relaxed) || !on_wsl(dst) {
        return;
    }
    for f in wsl_zone_files(dst) {
        if std::fs::remove_file(&f).is_ok() {
            log::info!("fastcopy: dropped the download mark beside {}", dst.display());
            break;
        }
    }
}

/// One job; `Err` = leave it to the shell.
fn run_job(j: &Job, run: &Run) -> windows::core::Result<()> {
    let r = run_job_inner(j, run);
    if r.is_ok() && j.op == Op::Copy {
        drop_wsl_zone(&j.dst);
    }
    r
}

fn run_job_inner(j: &Job, run: &Run) -> windows::core::Result<()> {
    match j.op {
        Op::Rename => {
            run.may_replace(j)?;
            let r = move_into_place(&j.src, &j.dst, j.replace);
            if r.is_ok() && j.src.parent() != j.dst.parent() {
                encrypt_moved(&j.dst);
            }
            run.add(j.size, Some(&j.src));
            r
        }
        Op::Copy if j.replace => {
            let tmp = part_name(&j.dst, &run.tag);
            if !j.resume {
                let _ = std::fs::remove_file(exact(&tmp));
            }
            copy_or_resume(j, &tmp, run)?;
            drop_wsl_zone(&tmp);
            run.may_replace(j).and_then(|()| move_into_place(&tmp, &j.dst, true)).inspect_err(|_| {
                let _ = std::fs::remove_file(exact(&tmp));
            })
        }
        Op::Copy => copy_or_resume(j, &j.dst, run),
    }
}

/// Does an item moved on one drive have to be encrypted now? `dir`, `item`: the attributes of the folder it is in now and its own.
fn wants_encryption(dir: u32, item: u32) -> bool {
    use crate::fileinfo::ENCRYPTED;
    // (Windows refuses to encrypt system files, and a link is not the file it leads to)
    dir != u32::MAX && item != u32::MAX && dir & ENCRYPTED != 0 && item & (ENCRYPTED | 0x4 | FILE_ATTRIBUTE_REPARSE_POINT.0) == 0
}

/// A file moved into an encrypted folder is encrypted, as File Explorer does it (issue 8796): a move on one drive only renames, and
/// NTFS encrypts nothing but files made in the folder. A moved folder is encrypted with what is in it. The policy "Do not
/// automatically encrypt files moved to encrypted folders" counts here too. One that can't be encrypted stays as it is, moved.
fn encrypt_moved(dst: &Path) {
    let attrs = |p: &Path| unsafe { GetFileAttributesW(PCWSTR(long_path(p).as_ptr())) };
    let Some(dir) = dst.parent() else { return };
    let dir = attrs(dir);
    // (nearly every move ends here)
    if !wants_encryption(dir, 0) || no_encrypt_on_move() {
        return;
    }
    let mut left = vec![dst.to_path_buf()];
    while let Some(p) = left.pop() {
        let a = attrs(&p);
        if !wants_encryption(dir, a) {
            continue;
        }
        if let Err(e) = crate::fileinfo::set_encrypted(&p, true) {
            // (no name in the log: people post it)
            log::warn!("a moved item could not be encrypted: {e}");
        }
        if a & 0x10 != 0 {
            left.extend(std::fs::read_dir(exact(&p)).into_iter().flatten().flatten().map(|e| p.join(e.file_name())));
        }
    }
}

fn no_encrypt_on_move() -> bool {
    use rf_core::desktop::registry::{Hive, RegRead as _};
    let reg = crate::desktop::registry::SystemRegistry;
    [Hive::CurrentUser, Hive::LocalMachine].into_iter().any(|h| reg.dword(h, r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer", "NoEncryptOnMove") == Some(1))
}

/// A folder whose destination `mkdir` failed, handed to the shell in its existing parent.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DirFallback {
    src: PathBuf,
    parent: PathBuf,
    dst: PathBuf,
}

/// What a transfer did here: undo pairs, files copied (source, copy), and what is left for
/// the shell.
#[derive(Default)]
pub struct Outcome {
    pub undo: Vec<(PathBuf, PathBuf)>,
    /// Single files that failed here: (source, the destination the plan gave it, its new name included).
    pub failed: Vec<(PathBuf, PathBuf)>,
    replacements: Replacements,
    /// Outermost folders whose destination `mkdir` failed (issue 3637).
    failed_dirs: Vec<DirFallback>,
    /// Top-level sources the shell should transfer whole.
    pub whole: Vec<PathBuf>,
    copied: Vec<(PathBuf, PathBuf)>,
    /// Number of pairs at the start of `copied` that finished before the interruption.
    before_resume: usize,
    src_dirs: Vec<PathBuf>,
    /// (source folder, the folder made for it).
    new_dirs: Vec<(PathBuf, PathBuf)>,
    /// (junction, its new place): made there once everything else is.
    links: Vec<(PathBuf, PathBuf)>,
    cancelled: bool,
    /// Windows' ransomware protection kept a new folder from being made (`protected`).
    blocked: bool,
    /// The drive that went away while the jobs ran; they were stopped then.
    gone: Option<(Side, PathBuf)>,
    /// Jobs done (before a resume too), and jobs not done.
    counts: (usize, usize),
}

/// Plans, asks about conflicts, journals the plan and runs a transfer with our engine (`rename`
/// = a move on one volume). Everything it can't do is in the returned leftovers. The journal is
/// returned open: the caller closes it once `finish` is done (a crash before that leaves it).
fn execute(kind: Transfer, sources: &[PathBuf], dest_dir: &Path, tracker: &Tracker, threads: usize, rename: bool) -> (Outcome, Option<Jr>) {
    let mut p = plan_with(sources, dest_dir, rename, &tracker.names.lock().unwrap(), kind == Transfer::Move && !rename, &tracker.cancel);
    // (a plan that was cut short is no plan: nothing is asked about it and nothing of it is done)
    if tracker.cancel.load(Ordering::Relaxed) || !ready(&mut p, sources, dest_dir, tracker) {
        return (Outcome { cancelled: true, ..Default::default() }, None);
    }
    let jr = journal_start(kind, rename, tracker.verify_mode(), sources, dest_dir, &p);
    let n = p.jobs.len();
    let out = run_jobs(p, tracker, threads, jr.as_ref().map(|j| (j, (0..n).collect::<Vec<_>>())), Vec::new());
    (out, jr)
}

fn ready(p: &mut Plan, sources: &[PathBuf], dest_dir: &Path, tracker: &Tracker) -> bool {
    if !p.conflicts.is_empty() {
        let list: Vec<Conflict> = p.conflicts.iter().map(|c| c.0.clone()).collect();
        let answers = match &tracker.ask {
            Some(ask) => ask(&list),
            None => Some(vec![Resolve::KeepBoth; list.len()]),
        };
        match answers {
            Some(a) => p.resolve(&a),
            None => return false,
        }
    }
    // (Cancel while the question stood open, or while a folder that is kept beside the other was listed: nothing is made)
    let stopped = || tracker.cancel.load(Ordering::Relaxed);
    if stopped() {
        return false;
    }
    let need = p.jobs.iter().filter(|j| j.op == Op::Copy).map(|j| j.size).sum::<u64>().saturating_sub(p.replaced);
    let ask = |free| if stopped() { NoRoom::Cancel } else { tracker.no_room.as_ref().map_or(NoRoom::Anyway, |ask| ask(dest_dir, need, free)) };
    if !settle_room(|| short_of_room(need, sources, dest_dir), ask) || stopped() {
        return false;
    }
    p.jobs = order(std::mem::take(&mut p.jobs));
    p.ends = Some((sources.to_vec(), dest_dir.to_path_buf()));
    true
}

/// Asks until the copies fit (`short` gives the bytes free while they do not), or the user goes on anyway. `false` = cancelled.
fn settle_room(short: impl Fn() -> Option<u64>, ask: impl Fn(u64) -> NoRoom) -> bool {
    while let Some(free) = short() {
        match ask(free) {
            NoRoom::Retry => {}
            NoRoom::Anyway => return true,
            NoRoom::Cancel => return false,
        }
    }
    true
}

/// The bytes free on `dir`'s disk when copies of `need` bytes do not fit there. None too when they may take less room than that: into a
/// compressed folder, and within one ReFS disk (a copy shares its blocks with the original).
fn short_of_room(need: u64, sources: &[PathBuf], dir: &Path) -> Option<u64> {
    use std::os::windows::fs::MetadataExt;
    let (free, total) = crate::drives::space_of(dir)?;
    if free >= need || total == 0 {
        return None;
    }
    let compressed = std::fs::metadata(exact(dir)).is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_COMPRESSED.0 != 0);
    let root = format!("{}\\", volume_key(dir));
    let shared = by_volume(sources, dir).1.is_empty() && crate::drives::label_and_fs_of(Path::new(&root)).is_some_and(|(_, fs)| fs == "ReFS");
    (!compressed && !shared).then_some(free)
}

/// Creates the plan's folders parent-first and returns the outermost destination paths that could
/// not be created, and whether Windows' ransomware protection refused one (`protected`).
fn make_dirs(dirs: &[PathBuf], threads: usize, mkdir: impl Fn(&Path) -> std::io::Result<()> + Sync) -> (Vec<PathBuf>, bool) {
    let mut order: Vec<_> = dirs.iter().map(|d| (d.components().count(), d.as_path(), None)).collect();
    order.sort_by_key(|d| d.0);
    let mut failed: Vec<PathBuf> = Vec::new();
    let mut blocked = false;
    // Finish each level before starting its children. A folder Windows refused goes to the shell with all its children (issue 3637).
    for level in order.chunk_by_mut(|a, b| a.0 == b.0) {
        let create = |batch: &mut [(usize, &Path, Option<std::io::Error>)]| {
            for (_, d, error) in batch {
                if !failed.iter().any(|f| d.starts_with(f)) {
                    *error = mkdir(d).err();
                }
            }
        };
        // Threads creating folders under the same parent can slow each other down. Keep siblings together and only split large levels on fast drives.
        if threads >= 4 && level.len() >= 64 && level[0].1.parent() != level[level.len() - 1].1.parent() {
            let mut groups: Vec<_> = level.chunk_by_mut(|a, b| a.1.parent() == b.1.parent()).collect();
            let width = groups.len().div_ceil(4);
            let mut started = 0;
            std::thread::scope(|s| {
                let create = &create;
                for batch in groups.chunks_mut(width) {
                    let count = batch.len();
                    let work = move || {
                        for siblings in batch {
                            create(siblings);
                        }
                    };
                    if std::thread::Builder::new().spawn_scoped(s, work).is_err() {
                        break;
                    }
                    started += count;
                }
            });
            // If Windows couldn't start a worker, finish the rest here.
            for siblings in &mut groups[started..] {
                create(siblings);
            }
        } else {
            create(level);
        }
        // Keep the shell handoffs in the same order whatever finished first.
        for (_, d, error) in level {
            let Some(e) = error else { continue };
            if e.kind() == std::io::ErrorKind::AlreadyExists && std::fs::symlink_metadata(exact(d)).is_ok_and(|m| m.is_dir()) {
                continue;
            }
            log::warn!("fastcopy: mkdir {}: {e}", d.display());
            blocked = blocked || d.parent().is_some_and(|parent| crate::protected::refused(parent, e));
            failed.push(d.to_path_buf());
        }
    }
    (failed, blocked)
}

/// Turns outermost failed destination folders into shell fallbacks and prunes their child jobs,
/// folder metadata and undo records while keeping journal job indices aligned.
fn prune_failed_dirs(p: &mut Plan, failed_dirs: &[PathBuf], journal: &mut Option<(&Jr, Vec<usize>)>) -> Vec<DirFallback> {
    if failed_dirs.is_empty() {
        return Vec::new();
    }
    let mut fallbacks = Vec::new();
    let mut handed: Vec<PathBuf> = Vec::new();
    for d in failed_dirs {
        let Some((src, _)) = p.new_dirs.iter().find(|(_, dst)| dst == d) else {
            continue;
        };
        let Some(parent) = d.parent().filter(|p| !p.as_os_str().is_empty()) else {
            continue;
        };
        fallbacks.push(DirFallback { src: src.clone(), parent: parent.to_path_buf(), dst: d.clone() });
        handed.push(d.clone());
    }
    if handed.is_empty() {
        return fallbacks;
    }
    let under = |path: &Path| handed.iter().any(|d| path.starts_with(d));
    if let Some((_, ix)) = journal.as_mut() {
        let mut kept_jobs = Vec::with_capacity(p.jobs.len());
        let mut kept_ix = Vec::with_capacity(ix.len());
        for (j, i) in std::mem::take(&mut p.jobs).into_iter().zip(std::mem::take(ix)) {
            if !under(&j.dst) {
                kept_jobs.push(j);
                kept_ix.push(i);
            }
        }
        p.jobs = kept_jobs;
        *ix = kept_ix;
    } else {
        p.jobs.retain(|j| !under(&j.dst));
    }
    p.new_dirs.retain(|(_, dst)| !under(dst));
    p.undo.retain(|(_, dst)| !under(dst));
    // (the shell moves the folder with its junctions: one left here was moved a second time, issue 8614)
    p.links.retain(|(_, dst)| !under(dst));
    fallbacks
}

/// Creates the plan's folders and runs its jobs (already ordered) on `threads` threads.
/// `journal`: where finished jobs are recorded, with each job's index in the journal.
/// `already`: (source, copy) pairs done before (a resumed job), checked and finished like the
/// rest.
fn run_jobs(p: Plan, tracker: &Tracker, threads: usize, journal: Option<(&Jr, Vec<usize>)>, already: Vec<(PathBuf, PathBuf)>) -> Outcome {
    run_jobs_with_mkdir(p, tracker, threads, journal, already, |d| std::fs::create_dir(exact(d)))
}

fn run_jobs_with_mkdir(
    mut p: Plan,
    tracker: &Tracker,
    threads: usize,
    mut journal: Option<(&Jr, Vec<usize>)>,
    already: Vec<(PathBuf, PathBuf)>,
    mkdir: impl Fn(&Path) -> std::io::Result<()> + Sync,
) -> Outcome {
    let (failed_dir_paths, blocked) = make_dirs(&p.dirs, threads, mkdir);
    let mut failed_dirs = prune_failed_dirs(&mut p, &failed_dir_paths, &mut journal);
    failed_dirs.append(&mut p.apart);
    if let Some((jr, _)) = journal.as_ref().filter(|_| !p.dirs.is_empty()) {
        jr.begin();
    }
    let jobs = std::mem::take(&mut p.jobs);
    let tag = journal.as_ref().and_then(|(jr, _)| jr.path.file_stem()).map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| std::process::id().to_string());
    let run = Run {
        tracker,
        tag,
        restartable: journal.is_some(),
        total: jobs.iter().map(|j| j.size.max(1)).sum::<u64>().max(1),
        done: AtomicU64::new(0),
        cancel: AtomicI32::new(0),
        clock: Mutex::new((Instant::now(), 0)),
        last_report: Mutex::new(Instant::now() - Duration::from_secs(1)),
        replacements: &p.replacements,
    };
    let next = AtomicUsize::new(0);
    let failed = Mutex::new(Vec::new());
    let done = Mutex::new(Vec::new());
    let ends = p.ends.take();
    let gone = Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..threads.clamp(1, jobs.len().max(1)) {
            s.spawn(|| {
                loop {
                    run.wait_if_paused();
                    if run.cancelled() || gone.lock().unwrap().is_some() {
                        return;
                    }
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(j) = jobs.get(i) else { return };
                    match run_job(j, &run) {
                        Ok(()) => {
                            done.lock().unwrap().push(i);
                            if let Some((jr, ix)) = &journal {
                                jr.done(ix[i]);
                            }
                        }
                        Err(e) => {
                            if !run.cancelled() {
                                log::info!("fastcopy: {} → shell ({e})", j.src.display());
                                failed.lock().unwrap().push(i);
                                // asked after an error only, never for a file that went well; one thread asks, the others wait for it
                                if let Some((sources, dest)) = &ends {
                                    let mut gone = gone.lock().unwrap();
                                    if gone.is_none() {
                                        let source = sources.iter().find(|s| j.src.starts_with(s)).unwrap_or(&j.src);
                                        *gone = went_away(std::slice::from_ref(source), dest);
                                    }
                                }
                            }
                        }
                    }
                }
            });
        }
    });
    run.report(None);
    if let Some((jr, _)) = &journal {
        jr.sync();
    }
    let cancelled = run.cancelled();
    let gone = gone.into_inner().unwrap();
    if gone.is_some() {
        // (the ones not begun any more are not done either)
        failed.lock().unwrap().extend(next.load(Ordering::Relaxed).min(jobs.len())..jobs.len());
    }
    // folder attributes (hidden, read-only, …) once their contents are in (with a drive gone every look at it could take long, and the
    // resumed job does this)
    for (src, dst) in p.new_dirs.iter().filter(|_| gone.is_none()) {
        if let Ok(m) = std::fs::metadata(exact(src)) {
            use std::os::windows::fs::MetadataExt;
            let w = long_path(dst);
            unsafe {
                let _ = SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(m.file_attributes()));
            }
        }
    }
    let failed: Vec<(PathBuf, PathBuf)> = failed
        .into_inner()
        .unwrap()
        .into_iter()
        .map(|i| (jobs[i].src.clone(), jobs[i].dst.clone()))
        .collect();
    let done_indices = done.into_inner().unwrap();
    let done_pairs: HashSet<(&Path, &Path)> = done_indices.iter().map(|&i| (jobs[i].src.as_path(), jobs[i].dst.as_path())).collect();
    let job_pairs: HashSet<(&Path, &Path)> = jobs.iter().map(|j| (j.src.as_path(), j.dst.as_path())).collect();
    let undo: Vec<(PathBuf, PathBuf)> = p
        .undo
        .into_iter()
        .filter(|(s, d)| {
            if job_pairs.contains(&(s.as_path(), d.as_path())) {
                done_pairs.contains(&(s.as_path(), d.as_path()))
            } else {
                (!cancelled && gone.is_none()) || done_indices.iter().any(|&i| jobs[i].dst.starts_with(d))
            }
        })
        .collect();
    let before_resume = already.len();
    let counts = (before_resume + done_indices.len(), jobs.len() - done_indices.len());
    let mut copied = already;
    copied.extend(done_indices.into_iter().filter(|&i| jobs[i].op == Op::Copy).map(|i| (jobs[i].src.clone(), jobs[i].dst.clone())));
    Outcome { undo, failed, replacements: p.replacements, failed_dirs, whole: p.whole, copied, before_resume, src_dirs: p.src_dirs, new_dirs: p.new_dirs, links: p.links, cancelled, blocked, gone, counts }
}

/// Tells the shell once about each folder a transfer changed: the sources' folders, then the destination. Once per folder, not per
/// item: every call costs the shell a look at the folder, about 9 ms in one of 50,000 files, which made the notes of a 2,000-file move
/// take 18 s.
fn notify_folders<'a>(parents: impl Iterator<Item = &'a Path>, dest_dir: &Path) {
    let mut seen: HashSet<&Path> = HashSet::new();
    for p in parents {
        if p != dest_dir && seen.insert(p) {
            crate::shell::notify_updated(p);
        }
    }
    crate::shell::notify_updated(dest_dir);
}

/// Copies `sources` into `dest_dir` in parallel (conflicts as `tracker.ask` says; without it
/// both are kept). Returns the undo pairs and the leftovers for the shell.
pub fn copy(sources: &[PathBuf], dest_dir: &Path, tracker: &Tracker, threads: usize) -> Outcome {
    let (out, jr) = execute(Transfer::Copy, sources, dest_dir, tracker, threads, false);
    if let Some(j) = jr {
        j.close();
    }
    out
}

/// `paths` with each item's own name written out where it is given in its short form; the folder part stays as it was given.
fn own_names(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .zip(crate::wide::long_names(paths))
        .map(|(s, long)| match long.file_name() {
            Some(name) if s.file_name() != Some(name) => s.with_file_name(name),
            _ => s.clone(),
        })
        .collect()
}

/// A destination that is gone is made again: Undo of a move that merged folders moves files back into the source folder the
/// merge removed once it was empty (issue 1632: "Undo fails after a folder-merge Move"). Nothing else asks for a folder that
/// does not exist; one the user cannot write to still fails afterwards, as before.
pub(crate) fn make_again(dest_dir: &Path) {
    if on_a_drive(dest_dir) && !exact(dest_dir).exists() {
        let _ = std::fs::create_dir_all(exact(dest_dir));
    }
}

/// Whether `p` is a whole path on a drive or a network share. (A phone's or a server's folder has a name of the shell's, `::{…}\…`,
/// whose second letter is a colon too.)
fn on_a_drive(p: &Path) -> bool {
    use std::path::{Component, Prefix};
    p.is_absolute() && matches!(p.components().next(), Some(Component::Prefix(d)) if matches!(d.kind(), Prefix::Disk(_) | Prefix::UNC(..)))
}

/// Check from the root down. Looking only at the last folder would allow a copy through a junction above it.
fn plain_folders(path: &Path) -> anyhow::Result<()> {
    anyhow::ensure!(on_a_drive(path), "{} needs a full path on a drive or share", path.display());
    for dir in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        match std::fs::symlink_metadata(exact(dir)) {
            Ok(m) => anyhow::ensure!(m.is_dir() && !is_reparse(&m), "{} must be a folder without a link", dir.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => anyhow::bail!("{}: {e}", dir.display()),
        }
    }
    Ok(())
}

/// The command line can ask for the paths left out. Never retry with the shell here. It can follow a junction
/// the caller asked us to skip, even on a retry of just one folder inside the copy.
pub fn copy_with_junctions(sources: &[PathBuf], dest: &Path, tracker: Arc<Tracker>, how: Junctions) -> anyhow::Result<BTreeSet<PathBuf>> {
    plain_folders(dest)?;
    let keep = how == Junctions::Keep;
    if keep && exact(dest).exists() {
        anyhow::ensure!(std::fs::read_dir(exact(dest))?.next().is_none(), "--junctions keep needs a new or empty folder: {}", dest.display());
    }
    let sources = &own_names(sources);
    let mut p = Plan { junctions: Some(CopyLinks { keep, ..Default::default() }), ..Default::default() };
    let mut names = HashSet::new();
    for src in sources {
        let parent = src.parent().ok_or_else(|| anyhow::anyhow!("cannot copy a whole drive"))?;
        plain_folders(parent)?;
        anyhow::ensure!(!same_file(parent, dest), "choose another destination for {}", src.display());
        // The report and link targets must refer to the same top-level names that were planned.
        anyhow::ensure!(names.insert(key(&dest.join(src.file_name().unwrap_or_default()))), "two items have the same name: {}", src.display());
        p.top(src, dest, false, None);
    }
    crate::fileops::refuse_into_own_folder(sources, dest)?;
    if let Some(src) = p.whole.first() {
        anyhow::bail!("could not plan a copy of {} without Windows. Check for other links or unreadable folders", src.display());
    }
    if how == Junctions::Fail && let Some(path) = p.junctions.as_ref().and_then(|l| l.skipped.first()) {
        anyhow::bail!("found a junction at {}. Nothing was copied", path.display());
    }
    if p.junctions.as_ref().is_some_and(|l| sources.iter().all(|s| l.skipped.contains(s))) {
        return Ok(p.junctions.unwrap().skipped);
    }
    std::fs::create_dir_all(exact(dest))?;
    anyhow::ensure!(ready(&mut p, sources, dest, &tracker), "the copy was cancelled");
    if let Some(dir) = p.apart.first() {
        anyhow::bail!("could not copy {} under a new name", dir.src.display());
    }
    let links = p.junctions.take().unwrap();
    let out = run_jobs(p, &tracker, threads_for(sources, dest), None, Vec::new());
    if let Some(path) = out.failed_dirs.first().map(|d| &d.dst).or_else(|| out.failed.first().map(|f| &f.1)) {
        anyhow::bail!("could not write {}", path.display());
    }
    anyhow::ensure!(end(Transfer::Copy, sources, dest, &tracker, out, None)?, "the copy was cut short");
    // Make the links last so no other item can be written through one.
    for (dst, target) in links.make {
        crate::junction::point_new(&exact(&dst), &target).map_err(|e| anyhow::anyhow!("could not make the junction at {}: {e}", dst.display()))?;
    }
    notify_folders(sources.iter().filter_map(|s| s.parent()), dest);
    Ok(links.skipped)
}

/// Copy or move with our engine where it can, the shell engine for the rest. Returns like
/// `fileops::transfer_tracked`; undo pairs land in `tracker.results`. A verification failure
/// is an `Err` (the copies stay).
pub fn transfer(kind: Transfer, sources: &[PathBuf], dest_dir: &Path, tracker: Arc<Tracker>) -> anyhow::Result<bool> {
    // an item arrives under the last part of its path: that has to be its own name, not its short one (issue 4924). Its folder stays
    // as the caller wrote it: it is compared with the destination, and the names asked for are found by the path
    let sources: &[PathBuf] = &own_names(sources);
    // the names a conflict answer gave are keyed by the items as the caller named them: their keys get the same own names, or
    // "Keep both" and "Rename" lost their new names where an item was given in its short form (CI's run of #5683)
    {
        let mut names = tracker.names.lock().unwrap();
        if !names.is_empty() {
            let (keys, values): (Vec<_>, Vec<_>) = names.drain().unzip();
            names.extend(own_names(&keys).into_iter().zip(values));
        }
    }
    // A folder into itself or one of its own subfolders is refused here, before the destination is made or a byte is read (issue 3283):
    // the plan below only compared names, and what it let through reached an engine that walks what it has just written.
    crate::fileops::refuse_into_own_folder(sources, dest_dir)?;
    make_again(dest_dir);
    // pasting where the items already are ("x - Copy"), and anything not on a plain file
    // system path: the shell's way
    let same_dir = sources.iter().all(|s| s.parent() == Some(dest_dir));
    if same_dir || !local_fs(dest_dir) || !sources.iter().all(|s| local_fs(s)) {
        return crate::fileops::transfer_tracked(kind, sources, dest_dir, tracker);
    }
    let (here, there) = if kind == Transfer::Move { by_volume(sources, dest_dir) } else { (Vec::new(), sources.to_vec()) };
    let mut ok = true;
    // Cancel at a question (a taken name, no room) is an answer to one part only; it is meant for the whole move
    let mut cancelled = false;
    if !here.is_empty() {
        // one thread: renames into one folder from several threads at once wait on each other in NTFS (2,000 files from a folder
        // of 50,000 into its subfolder: 42.7 s on 4 threads, 0.59 s on 1, where a plain loop of renames takes 0.61 s)
        let (out, jr) = execute(Transfer::Move, &here, dest_dir, &tracker, 1, true);
        cancelled = out.cancelled;
        if there.is_empty() {
            ok &= end(Transfer::Move, &here, dest_dir, &tracker, out, jr)?;
        } else {
            // (never kept for later: its journal does not know the items below, and a job carried on would leave them out unsaid)
            let r = finish(Transfer::Move, &here, dest_dir, &tracker, out);
            if let Some(j) = jr {
                j.close();
            }
            ok &= r?;
        }
    }
    if !there.is_empty() && !cancelled && !tracker.cancel.load(Ordering::Relaxed) {
        let threads = threads_for(&there, dest_dir);
        let (out, jr) = execute(kind, &there, dest_dir, &tracker, threads, false);
        ok &= end(kind, &there, dest_dir, &tracker, out, jr)?;
    }
    notify_folders(sources.iter().filter_map(|s| s.parent()), dest_dir);
    Ok(ok && !tracker.cancel.load(Ordering::Relaxed))
}

/// Which end of a transfer a drive belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Source,
    Destination,
}

/// The drive (or the folder) a copy or a move came from or went to was disconnected while it ran. What was copied stays, a move
/// has removed no original whose copy was not checked, and the job is kept to be carried on ([`resume`]).
#[derive(Debug, Clone)]
pub struct Disconnected {
    pub side: Side,
    /// The outermost folder (or the drive) that is missing.
    pub at: PathBuf,
    /// Files copied, and files still to do.
    pub done: usize,
    pub left: usize,
    /// The job to carry on; `None` when it has no journal.
    pub job: Option<Interrupted>,
}

impl std::fmt::Display for Disconnected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} was disconnected; {} files done, {} left", self.at.display(), self.done, self.left)
    }
}

impl std::error::Error for Disconnected {}

/// How long a drive or a share may take to say that it is there. One that is dead can keep a call waiting for minutes.
const ANSWER: Duration = Duration::from_secs(10);

/// `dir` when it cannot be reached: the outermost folder above it, or the drive, that cannot either.
fn lost(dir: &Path) -> Option<PathBuf> {
    // (follows a link or a drive mounted in a folder. No right to read a folder still means that it is there)
    let there = |p: &Path| std::fs::metadata(exact(p)).map_or_else(|e| e.kind() == std::io::ErrorKind::PermissionDenied, |_| true);
    let (tx, rx) = std::sync::mpsc::channel();
    let d = dir.to_path_buf();
    std::thread::spawn(move || {
        let at = (!there(&d)).then(|| d.ancestors().take_while(|a| !a.as_os_str().is_empty() && !there(a)).last().unwrap_or(&d).to_path_buf());
        let _ = tx.send(at);
    });
    rx.recv_timeout(ANSWER).unwrap_or_else(|_| dir.ancestors().filter(|a| !a.as_os_str().is_empty()).last().map(Path::to_path_buf))
}

/// Whether what `sources` lie in, or `dest`, is no longer there. A source missing from a folder that is there was removed or renamed
/// by someone, which is no reason to stop the rest. Asked after an error only.
fn went_away(sources: &[PathBuf], dest: &Path) -> Option<(Side, PathBuf)> {
    let mut seen = HashSet::new();
    let from = sources.iter().map(|s| s.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(s)).filter(|d| seen.insert(*d)).find_map(lost);
    from.map(|at| (Side::Source, at)).or_else(|| lost(dest).map(|at| (Side::Destination, at)))
}

/// [`finish`], and the journal closed. But when a drive went away the job is over for now: nothing is handed to the shell, and the
/// journal stays, for the job to be carried on when the drive is back.
///
/// WHY: with a camera card pulled out in the middle of a copy, every file left went to the shell's engine, which did not find the first
/// one. Its "The system cannot find the path specified" was all the user was told, and the journal was removed.
fn end(kind: Transfer, sources: &[PathBuf], dest_dir: &Path, tracker: &Arc<Tracker>, mut out: Outcome, jr: Option<Jr>) -> anyhow::Result<bool> {
    let (done, left) = out.counts;
    let away = |(side, at): (Side, PathBuf), jr: Option<Jr>| {
        log::warn!("fastcopy: {} is gone, {done} files done, {left} left", at.display());
        let job = jr.and_then(|Jr { w, path }| {
            drop(w);
            load(&path).map(|l| l.info)
        });
        // The job can still be carried on, and its originals go then. Noted as plain copies until now, they would be the only ones left,
        // and Undo would delete them.
        if job.is_some() {
            tracker.copies.lock().unwrap().clear();
        }
        Err(Disconnected { side, at, done, left, job }.into())
    };
    if !out.cancelled && !out.blocked {
        // (a new folder that could not be made, or an item only the shell can take: no job of ours failed, so nobody asked yet)
        let ask = out.gone.is_none() && !(out.failed_dirs.is_empty() && out.whole.is_empty());
        if let Some(gone) = out.gone.take().or_else(|| ask.then(|| went_away(sources, dest_dir)).flatten()) {
            tracker.results.lock().unwrap().append(&mut out.undo);
            return away(gone, jr);
        }
    }
    let r = finish(kind, sources, dest_dir, tracker, out);
    // gone between the last file and the check of the copies: "failed verification" would blame the copy
    if let Err(e) = &r
        && !e.is::<crate::protected::Blocked>()
        && !tracker.cancel.load(Ordering::Relaxed)
        && let Some(gone) = went_away(sources, dest_dir)
    {
        return away(gone, jr);
    }
    if let Some(j) = jr {
        j.close();
    }
    r
}

/// After our engine: the shell for the leftovers, verification, and for moves the removal of
/// what was moved.
fn finish(kind: Transfer, sources: &[PathBuf], dest_dir: &Path, tracker: &Arc<Tracker>, out: Outcome) -> anyhow::Result<bool> {
    // A move between drives has only copied so far: the originals go at the end, below. Whatever ends it before that (Cancel, a drive
    // that went away) leaves copies, and Undo has to know: taken for moved items, they were moved back onto their own originals, with
    // a question about each or a "(2)" beside it.
    if kind == Transfer::Move {
        let copied: HashSet<&Path> = out.copied.iter().flat_map(|(_, to)| to.ancestors().take_while(|a| *a != dest_dir)).collect();
        // (a folder with something in it that the shell is about to move is no plain copy)
        let left = out.failed.iter().map(|(_, to)| to).chain(out.failed_dirs.iter().map(|f| &f.dst));
        let left: HashSet<&Path> = if out.cancelled { HashSet::new() } else { left.flat_map(|to| to.ancestors()).collect() };
        let made = out.undo.iter().map(|(_, to)| to).filter(|to| copied.contains(to.as_path()) && !left.contains(to.as_path()));
        tracker.copies.lock().unwrap().extend(made.cloned());
    }
    // Kept out by Windows' ransomware protection: said here, before the leftovers go to the shell's engine. That one runs in this
    // program too, so it is refused as well, and its window blames another program for it ("Folder In Use", issue 5494). An empty
    // folder left nothing over at all, and the card said that it was copied. The sources stay as they are.
    if !out.cancelled && (out.blocked || ((!out.failed.is_empty() || !out.failed_dirs.is_empty() || !out.whole.is_empty()) && crate::protected::refuses(dest_dir))) {
        tracker.results.lock().unwrap().extend(out.undo.iter().filter(|(_, to)| exact(to).exists()).cloned());
        return Err(crate::protected::Blocked.into());
    }
    tracker.results.lock().unwrap().extend(out.undo.iter().cloned());
    if out.cancelled || tracker.cancel.load(Ordering::Relaxed) {
        return Ok(false);
    }
    // our byte counting is over: what follows (the shell's leftovers, the check, the removal of
    // a move's sources) reports other units on this tracker, and a byte count left standing at
    // its last value would read as a speed of 0 with no time left while the percentage moves
    tracker.bytes.set(0, 0);
    let mut ok = true;
    // Leftovers go to the shell's engine. With no shell it refuses them, and our engine has ALREADY copied the rest: the refusal is
    // counted and the verification and (for a move) the removal of the verified sources still happen, then the user is told how many
    // items are left (`PartlyDone`), instead of being told nothing changed while the copies sit at the destination.
    let mut left = 0usize;
    if !out.whole.is_empty() {
        ok &= absorb_no_shell(crate::fileops::transfer_tracked(kind, &out.whole, dest_dir, tracker.clone()), out.whole.len(), &mut left)?;
    }
    // failed folders (mkdir refused): one shell call per existing destination parent (issue 3637)
    let mut dirs_by_parent: Vec<(PathBuf, Vec<&DirFallback>)> = Vec::new();
    for f in &out.failed_dirs {
        match dirs_by_parent.iter_mut().find(|(p, _)| p == &f.parent) {
            Some((_, v)) => v.push(f),
            None => dirs_by_parent.push((f.parent.clone(), vec![f])),
        }
    }
    let mut files = out.failed;
    for (parent, group) in dirs_by_parent {
        let t = leftover_tracker(tracker);
        let mut srcs = Vec::with_capacity(group.len());
        for f in &group {
            srcs.push(f.src.clone());
            leftover_name(&t, &f.src, &f.dst);
        }
        // Files go with their folders to avoid asking for administrator rights twice (issue 5899).
        // A confirmed replacement needs a separate call so its answer cannot apply to the folder.
        files.retain(|pair| {
            let (f, to) = pair;
            let beside = to.parent() == Some(parent.as_path()) && !out.replacements.still_confirmed(pair);
            if beside {
                srcs.push(f.clone());
                leftover_name(&t, f, to);
            }
            !beside
        });
        ok &= absorb_no_shell(crate::fileops::transfer_tracked(kind, &srcs, &parent, t.clone()), srcs.len(), &mut left)?;
        // a new folder's own undo covers what lands inside it. Asked of the planned parent, not of the paths the shell reports: those
        // are long names, and a destination given in its short form would never match
        if !out.undo.iter().any(|(_, made)| crate::fileops::name_inside(&parent, made)) {
            tracker.results.lock().unwrap().append(&mut t.results.lock().unwrap());
        }
    }
    // Windows applies an answer to the whole call. Keep confirmed files apart from folders and new conflicts.
    let mut by_dir: Vec<(PathBuf, Vec<(PathBuf, PathBuf)>)> = Vec::new();
    for (f, to) in files {
        let Some(d) = to.parent() else { continue };
        match by_dir.iter_mut().find(|(x, _)| x == d) {
            Some((_, v)) => v.push((f, to)),
            None => by_dir.push((d.to_path_buf(), vec![(f, to)])),
        }
    }
    for (d, files) in by_dir {
        if tracker.stopped() {
            break;
        }
        let (confirmed, others): (Vec<_>, Vec<_>) = files.into_iter().partition(|pair| out.replacements.still_confirmed(pair));
        for (replace, group) in [(true, confirmed), (false, others)] {
            // Stop after Cancel. Without a shell, keep counting the files Windows could not copy.
            if group.is_empty() || (!ok && left == 0) {
                continue;
            }
            let t = leftover_tracker(tracker);
            // Keep the free name chosen by "Keep both" even when Windows does the copy.
            let sources: Vec<_> = group.into_iter().map(|(f, to)| {
                leftover_name(&t, &f, &to);
                f
            }).collect();
            let result = crate::fileops::transfer_with_answer(kind, &sources, &d, t, replace);
            ok &= absorb_no_shell(result, sources.len(), &mut left)?;
        }
    }
    // checks: asked for, or a move about to delete its sources
    let mode = match (tracker.verify_mode(), kind) {
        (Verify::Off, Transfer::Move) => Verify::Quick,
        (m, _) => m,
    };
    // The journal says a copy finished (#864), but either file could have changed while
    // the app was closed. Size and date alone cannot justify removing that original.
    let mut checked = Checked::new();
    let bad = if kind == Transfer::Move && mode == Verify::Quick && out.before_resume != 0 {
        let (earlier, now) = out.copied.split_at(out.before_resume);
        let mut bad = check(kind, earlier, Verify::Full, tracker, &mut checked);
        bad.extend(check(kind, now, mode, tracker, &mut checked));
        bad
    } else {
        check(kind, &out.copied, mode, tracker, &mut checked)
    };
    // Pause on the last verification update must still hold the removal of the originals (#322).
    if tracker.stopped() {
        return Ok(false);
    }
    if kind == Transfer::Move {
        // only sources whose copy checked out go; skipped and failed ones stay
        let bad_set: HashSet<&PathBuf> = bad.iter().collect();
        let moved: Vec<&(PathBuf, PathBuf)> = out.copied.iter().filter(|(s, _)| !bad_set.contains(s)).collect();
        // (the last moment for it: the date goes with the originals)
        keep_created_dates(&moved.iter().copied().chain(&out.new_dirs).collect::<Vec<_>>(), tracker);
        let files: Vec<PathBuf> = moved.iter().map(|(s, _)| s.clone()).collect();
        // folders emptied by the move: merged ones, and whole ones copied across volumes
        let mut dirs: Vec<PathBuf> = out.src_dirs.clone();
        for (s, _) in &out.undo {
            if exact(s).is_dir() && sources.iter().any(|t| s.starts_with(t)) {
                walk_dirs(s, &mut dirs);
            }
        }
        dirs.retain(|d| !out.failed_dirs.iter().any(|f| d.starts_with(&f.src)));
        dirs.sort_by_key(|d| d.components().count());
        dirs.dedup();
        // from here on originals go: what did not check out keeps its own
        let kept: HashSet<&PathBuf> = out.copied.iter().filter(|(s, _)| bad_set.contains(s)).map(|(_, to)| to).collect();
        tracker.copies.lock().unwrap().retain(|to| kept.contains(to));
        // (before the folders go: a folder with a junction still in it is not empty)
        left += move_links(&out.links, sources, &out.new_dirs, tracker);
        // (thousands of other files can be checked between a file's own check and here: one that was saved again meanwhile, or put in
        // its place, is not the one that was copied)
        let changed = |p: &Path| checked.get(p).is_some_and(|was| size_and_time(p).is_some_and(|now| now != *was));
        if !crate::fastdelete::remove_verified_until(&files, &dirs, changed, || tracker.stopped()) {
            if tracker.cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }
            log::info!("fastcopy: some sources stay (skipped, failed or changed meanwhile)");
        }
    }
    if !bad.is_empty() {
        let names: Vec<String> = bad.iter().take(5).filter_map(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).collect();
        anyhow::bail!("{}: {} ({})", NOT_VERIFIED, bad.len(), names.join(", "));
    }
    if left > 0 {
        let op = if kind == Transfer::Copy { crate::engine_guard::Op::Copy } else { crate::engine_guard::Op::Move };
        return Err(crate::engine_guard::PartlyDone { op, left: Some(left) }.into());
    }
    Ok(ok)
}

/// The tracker for the single files our engine could not write, handed to the shell's engine. Its results stay its own (the shell
/// reports them; those files' undo is covered by their folder), but its progress goes to the operation's card and the card's Pause and
/// Stop hold it. WHY (issue 1498): a file pasted into the root of C: is refused to our engine (administrators only) and copied by the
/// shell's engine after Windows' prompt; with a tracker of its own the card stood at 0 % until the end and Pause did nothing.
fn leftover_tracker(main: &Arc<Tracker>) -> Arc<Tracker> {
    let to = main.clone();
    let mut t = Tracker::new(Box::new(move |total, done, name| (to.on_progress)(total, done, name)), main.cancel.clone());
    t.paused = main.paused.clone();
    *t.names.get_mut().unwrap() = main.names.lock().unwrap().clone();
    Arc::new(t)
}

/// The name the plan gave `src`'s copy at `dst`, for the shell's engine: its own name needs none.
fn leftover_name(t: &Tracker, src: &Path, dst: &Path) {
    let mut names = t.names.lock().unwrap();
    match (dst.file_name(), src.file_name()) {
        (Some(new), Some(own)) if new != own => {
            names.insert(src.to_path_buf(), new.to_os_string());
        }
        _ => {
            names.remove(src);
        }
    }
}

/// The answer of a leftover hand-over to the shell's engine, with "no shell is running" turned into a count of items left (`false`: not
/// everything is done) and every other error passed on as it was.
fn absorb_no_shell(r: anyhow::Result<bool>, items: usize, left: &mut usize) -> anyhow::Result<bool> {
    match r {
        Err(e) if e.downcast_ref::<crate::engine_guard::NoShellEngine>().is_some() => {
            *left += items;
            Ok(false)
        }
        other => other,
    }
}

// ---------------------------------------------------------------- crash-safe job journal
//
// One file per running plan in the journal folder, records (see `journal`):
//   B kind(c|m) rename(0|1) verify(0|1|2) dest sources…   the job
//   D dir · N src dst · S src_dir · W whole                 the plan's folders and shell items
//   L src dst                                               a junction to make again at its new place
//   J op(c|r) replace(0|1) size src dst                    one per job, in run order
//   P                                                       the plan is complete (synced)
//   F index                                                 job `index` finished (batched)
// A journal without P never started copying. Closing a journal deletes it, so what's left in the
// folder is exactly the jobs that were cut off.

static JOURNAL_DIR: OnceLock<PathBuf> = OnceLock::new();
/// Finished-file records are flushed to disk at most this often (a lost one only means that
/// file is checked again on resume).
const JOURNAL_SYNC: Duration = Duration::from_millis(250);

/// Where journals live; set once at startup. Without it nothing is journaled.
pub fn set_journal_dir(dir: PathBuf) {
    let _ = std::fs::create_dir_all(&dir);
    let _ = JOURNAL_DIR.set(dir);
}

struct Jr {
    w: Mutex<(crate::journal::Writer, Instant)>,
    path: PathBuf,
}

impl Jr {
    fn done(&self, index: usize) {
        let mut g = self.w.lock().unwrap();
        let _ = g.0.record(&["F", &index.to_string()]);
        if g.1.elapsed() >= JOURNAL_SYNC {
            let _ = g.0.sync();
            g.1 = Instant::now();
        }
    }
    fn sync(&self) {
        let _ = self.w.lock().unwrap().0.sync();
    }
    /// The first file is about to be copied: making many folders can take a while, and the journal's date tells when it was at work
    /// ([`Written`]).
    fn begin(&self) {
        let _ = self.w.lock().unwrap().0.record(&["T"]);
        self.sync();
    }
    /// The job ended (done, failed or cancelled by the user): nothing to resume.
    fn close(self) {
        let Jr { w, path } = self;
        drop(w);
        let _ = std::fs::remove_file(&path);
    }
}

fn ps(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn journal_start(kind: Transfer, rename: bool, verify: Verify, sources: &[PathBuf], dest: &Path, p: &Plan) -> Option<Jr> {
    let dir = JOURNAL_DIR.get()?;
    static N: AtomicUsize = AtomicUsize::new(0);
    let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let path = dir.join(format!("{}-{stamp}-{}.jrn", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let mut w = crate::journal::Writer::create(&path).map_err(|e| log::warn!("journal: {}: {e}", path.display())).ok()?;
    let b = |x: bool| if x { "1" } else { "0" };
    let written = (|| -> std::io::Result<()> {
        let mut head = vec!["B".to_string(), (if kind == Transfer::Move { "m" } else { "c" }).into(), b(rename).into(), (verify as u8).to_string(), ps(dest)];
        head.extend(sources.iter().map(|x| ps(x)));
        w.record(&head.iter().map(String::as_str).collect::<Vec<_>>())?;
        for d in &p.dirs {
            w.record(&["D", &ps(d)])?;
        }
        for (a, c) in &p.new_dirs {
            w.record(&["N", &ps(a), &ps(c)])?;
        }
        for d in &p.src_dirs {
            w.record(&["S", &ps(d)])?;
        }
        for x in &p.whole {
            w.record(&["W", &ps(x)])?;
        }
        for (a, c) in &p.links {
            w.record(&["L", &ps(a), &ps(c)])?;
        }
        for f in &p.apart {
            w.record(&["A", &ps(&f.src), &ps(&f.dst)])?;
        }
        for j in &p.jobs {
            w.record(&["J", if j.op == Op::Copy { "c" } else { "r" }, b(j.replace), &j.size.to_string(), &ps(&j.src), &ps(&j.dst)])?;
        }
        let mut seen = HashSet::new();
        let from = sources.iter().map(|s| ("s", s.parent().unwrap_or(s))).filter(|(_, d)| seen.insert(*d));
        for (side, dir) in from.chain([("d", dest)]) {
            w.record(&["V", side, &ps(dir), &volume_number(dir).to_string()])?;
        }
        for i in samples(p.jobs.iter().enumerate().filter(|(_, j)| j.op == Op::Copy).map(|(i, _)| i).collect()) {
            if let Some((size, date)) = size_and_date(&p.jobs[i].src) {
                w.record(&["K", &i.to_string(), &size.to_string(), &date.to_string()])?;
            }
        }
        w.record(&["P"])?;
        w.sync()
    })();
    if let Err(e) = written {
        log::warn!("journal: {}: {e}", path.display());
        drop(w);
        let _ = std::fs::remove_file(&path);
        return None;
    }
    Some(Jr { w: Mutex::new((w, Instant::now())), path })
}

/// A job that was cut off (the app closed or crashed while it ran).
#[derive(Clone, Debug)]
pub struct Interrupted {
    pub journal: PathBuf,
    pub kind: Transfer,
    pub verify: Verify,
    pub sources: Vec<PathBuf>,
    pub dest: PathBuf,
    /// Jobs in the plan, and how many were recorded as finished.
    pub files: usize,
    pub done: usize,
}

struct Loaded {
    info: Interrupted,
    rename: bool,
    records: Vec<Vec<String>>,
}

fn load(path: &Path) -> Option<Loaded> {
    let records = crate::journal::read(path).ok()?;
    let head = records.first().filter(|r| r.len() >= 5 && r[0] == "B")?;
    if !records.iter().any(|r| r[0] == "P") {
        return None;
    }
    let kind = if head[1] == "m" { Transfer::Move } else { Transfer::Copy };
    let verify = match head[3].as_str() {
        "1" => Verify::Quick,
        "2" => Verify::Full,
        _ => Verify::Off,
    };
    let files = records.iter().filter(|r| r[0] == "J").count();
    let done = records.iter().filter(|r| r[0] == "F").filter_map(|r| r.get(1)?.parse::<usize>().ok()).collect::<HashSet<_>>().len();
    Some(Loaded {
        rename: head[2] == "1",
        info: Interrupted { journal: path.to_path_buf(), kind, verify, sources: head[5..].iter().map(PathBuf::from).collect(), dest: PathBuf::from(&head[4]), files, done },
        records,
    })
}

/// Jobs left unfinished by an earlier run. Journals that never got past planning (nothing was
/// copied) are removed; journals still open (a running job, maybe in another window's process)
/// are left alone.
pub fn interrupted() -> Vec<Interrupted> {
    let Some(dir) = JOURNAL_DIR.get() else { return Vec::new() };
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let path = e.path();
        if path.extension().and_then(|x| x.to_str()) != Some("jrn") || crate::journal::in_use(&path) {
            continue;
        }
        match load(&path) {
            Some(l) => out.push(l.info),
            None => {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    out.sort_by(|a, b| a.journal.cmp(&b.journal));
    out
}

/// Forget an interrupted job (what it copied stays).
pub fn discard(journal: &Path) {
    let _ = std::fs::remove_file(journal);
}

/// An interrupted job whose source or destination is not there now (a camera card or a stick that is not plugged in, a share that is
/// away). Nothing was changed and the job is kept, so that it can be carried on once it is back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceAway {
    /// The outermost folder (or the drive) that is missing.
    pub at: PathBuf,
}

impl std::fmt::Display for SourceAway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} is not there; the job is kept", self.at.display())
    }
}

impl std::error::Error for SourceAway {}

/// An interrupted job finds another drive, or other files, where its source or its destination was: a second camera card in the same
/// reader has the same letter, and often the same names. Nothing was changed and the job is kept for the right one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherDrive {
    pub side: Side,
    /// The folder (or the drive) that is not the same any more.
    pub at: PathBuf,
}

impl std::fmt::Display for OtherDrive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} is not what the job started with; the job is kept", self.at.display())
    }
}

impl std::error::Error for OtherDrive {}

/// The number of the volume `dir` is on, for telling a drive from another one at the same letter. 0: unknown, or a share, whose
/// server may give it another number.
fn volume_number(dir: &Path) -> u32 {
    if crate::drives::is_network_path(dir) { 0 } else { volume_serial(dir).unwrap_or(0) }
}

/// Up to eight of `all`, spread over the whole list.
fn samples<T: Clone>(all: Vec<T>) -> Vec<T> {
    let n = all.len().min(8);
    (0..n).map(|k| all[k * all.len() / n].clone()).collect()
}

/// A file's size and its date in seconds.
fn size_and_date(p: &Path) -> Option<(u64, i64)> {
    let m = std::fs::metadata(exact(p)).ok()?;
    let date = m.modified().ok()?.duration_since(SystemTime::UNIX_EPOCH).map_or_else(|e| -(e.duration().as_secs() as i64), |d| d.as_secs() as i64);
    Some((m.len(), date))
}

/// The one of `folders` (each with its volume's number when the job began) that is another drive now. `files`: some files of the job
/// with the size, and for a source the date, each had. Mostly the same files are the same drive, whatever its number: some virtual
/// drives get a new one each time they are mounted. Mostly other files are another drive, though a cloned card has the same number. A
/// single changed file says nothing: the user may have worked on it.
fn swapped(folders: &[(PathBuf, u32)], files: &[(PathBuf, u64, Option<i64>)]) -> Option<PathBuf> {
    let same: Vec<Option<bool>> = files
        .iter()
        .map(|(p, size, date)| match (size_and_date(p), date) {
            // (2 s of slack for FAT)
            (Some((s, d)), Some(date)) => Some(s == *size && d.abs_diff(*date) <= 2),
            (Some((s, _)), None) => Some(s == *size),
            // a file removed from the source is not another file; a finished copy that is not there is
            (None, date) => date.is_none().then_some(false),
        })
        .collect();
    let other = |(dir, number): &&(PathBuf, u32)| {
        let count = |want: bool| files.iter().zip(&same).filter(|((p, ..), s)| **s == Some(want) && p.starts_with(dir)).count();
        let (same, changed) = (count(true), count(false));
        if changed > same && changed > 1 {
            return true;
        }
        let now = volume_number(dir);
        changed >= same && *number != 0 && now != 0 && now != *number
    };
    folders.iter().find(other).map(|(dir, _)| dir.clone())
}

/// Stops the job in `l` when its source or its destination is another drive now ([`swapped`]). A journal of an older version has no
/// numbers and is carried on as before.
///
/// WHY: with another card in the reader, "Try again" took the rest of the files from it and said that the copy was complete. A move
/// also removed them from that card.
fn right_drives(l: &Loaded, jobs: &[Job], finished: &HashSet<usize>) -> anyhow::Result<()> {
    let number = |s: &String| s.parse::<i64>().unwrap_or(0);
    let known: Vec<_> = l.records.iter().filter(|r| r[0] == "K" && r.len() == 4).collect();
    let from = known.iter().filter_map(|r| Some((jobs.get(r[1].parse::<usize>().ok()?)?.src.clone(), number(&r[2]) as u64, Some(number(&r[3]))))).collect();
    let done = samples((0..jobs.len()).filter(|i| finished.contains(i) && jobs[*i].op == Op::Copy).collect());
    let to = done.into_iter().map(|i| (jobs[i].dst.clone(), jobs[i].size, None)).collect();
    for (side, mark, files) in [(Side::Source, "s", from), (Side::Destination, "d", to)] {
        let folders: Vec<_> = l.records.iter().filter(|r| r[0] == "V" && r.len() == 4 && r[1] == mark).map(|r| (PathBuf::from(&r[2]), number(&r[3]) as u32)).collect();
        let Some(first) = folders.first().map(|f| f.0.clone()) else { continue };
        let files: Vec<(PathBuf, u64, Option<i64>)> = files;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(swapped(&folders, &files)));
        match rx.recv_timeout(ANSWER) {
            Ok(None) => {}
            Ok(Some(at)) => return Err(OtherDrive { side, at }.into()),
            Err(_) => return Err(SourceAway { at: first }.into()),
        }
    }
    Ok(())
}

/// An interrupted job was carried on, but some of its items had been removed from the source in the meantime. The rest was done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemsGone {
    pub kind: Transfer,
    /// What could not be copied or moved: files, or a whole source when all of it is gone.
    pub items: Vec<PathBuf>,
    /// Of those files, the ones with something at the destination under their name. It may be the copy the cut left behind: Windows
    /// reserves the full size before it copies, so a partial file looks complete.
    pub maybe_cut: Vec<PathBuf>,
}

impl std::fmt::Display for ItemsGone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} items are no longer at the source, the rest was done", self.items.len())
    }
}

impl std::error::Error for ItemsGone {}

/// Whether something is at `p` (a link counts, wherever it leads).
fn there(p: &Path) -> bool {
    std::fs::symlink_metadata(exact(p)).is_ok()
}

/// What an interrupted job still needs and does not find. `Err`: the source as a whole is away, so nothing should be touched.
/// `finished`: the jobs the journal says were done. Shell items that a move already took are dropped from `p`.
///
/// WHY: every job without a source counted as "a move that already deleted it". Resumed with the camera card unplugged, a copy
/// did nothing, said nothing and removed its journal, and the file it was cut off in stayed behind at its full size.
fn items_gone(info: &Interrupted, p: &mut Plan, jobs: &[Job], finished: &HashSet<usize>) -> Result<ItemsGone, SourceAway> {
    let gone_sources: HashSet<&Path> = info.sources.iter().map(PathBuf::as_path).filter(|s| !there(s)).collect();
    // the source `p` belongs to, when all of it is gone: its files need no look of their own (each can take seconds on a dead share)
    let gone_source = |p: &Path| p.ancestors().find(|a| gone_sources.contains(a)).map(Path::to_path_buf);
    let mut out = ItemsGone { kind: info.kind, items: Vec::new(), maybe_cut: Vec::new() };
    let mut any_there = false;
    let mut first = None;
    // `true`: `src` is needed and not there
    let mut look = |src: &Path, done: &dyn Fn() -> bool| {
        let whole = gone_source(src);
        if whole.is_none() && there(src) {
            any_there = true;
            return false;
        }
        if done() {
            return false;
        }
        first.get_or_insert_with(|| src.to_path_buf());
        let item = whole.unwrap_or_else(|| src.to_path_buf());
        if out.items.last() != Some(&item) {
            out.items.push(item);
        }
        true
    };
    let mut cut = Vec::new();
    for (i, j) in jobs.iter().enumerate() {
        let missing = look(&j.src, &|| match j.op {
            // a rename is done in one step: what is at the destination is the whole item
            Op::Rename => finished.contains(&i) || there(&j.dst),
            // A move deletes its sources only after every copy was recorded and checked, so without the record nobody knows
            // whether the copy is whole.
            Op::Copy => finished.contains(&i) && (info.kind == Transfer::Move || there(&j.dst)),
        });
        // (a replaced file is written under a temporary name, so the one at the destination is whole)
        if missing && j.op == Op::Copy && !j.replace && there(&j.dst) {
            cut.push(j.dst.clone());
        }
    }
    // The shell's part is not in the journal item by item. It moves an item away only once it is all at the destination.
    let mut shell = |src: &Path, dst: &Path| {
        let missing = look(src, &|| info.kind == Transfer::Move && there(dst));
        if missing && there(dst) {
            cut.push(dst.to_path_buf());
        }
    };
    for s in &p.whole {
        shell(s, &info.dest.join(s.file_name().unwrap_or_default()));
    }
    for f in &p.apart {
        shell(&f.src, &f.dst);
    }
    p.whole.retain(|s| !gone_sources.contains(s.as_path()));
    p.apart.retain(|f| there(&f.src));
    out.maybe_cut = cut;
    let mut seen = HashSet::new();
    out.items.retain(|i| seen.insert(i.clone()));
    // Away, not removed: not even the folder a source was in is there, or nothing of the job is.
    let away = out.items.iter().find(|i| gone_sources.contains(i.as_path()) && !i.parent().is_some_and(there)).cloned();
    if let Some(away) = away.or(first.filter(|_| !any_there)) {
        let at = away.ancestors().take_while(|a| !a.as_os_str().is_empty() && !there(a)).last().unwrap_or(&away).to_path_buf();
        return Err(SourceAway { at });
    }
    Ok(out)
}

/// How much of a cut-off copy is compared with its source: all of most files, the beginning of a big one.
const COMPARED: u64 = 8 << 20;

/// Whether `dst` can be a copy of `src` cut off on its way: no longer than it, and each block the source's up to where it is still
/// empty (CopyFile2 gives the file its size first and fills it afterwards). False too when one of them cannot be read: the user is asked.
fn written_from(src: &Path, dst: &Path) -> bool {
    use std::io::Read;
    const STEP: usize = 4096;
    let (Ok(s), Ok(d)) = (std::fs::File::open(exact(src)), std::fs::File::open(exact(dst))) else { return false };
    let (Ok(sl), Ok(dl)) = (s.metadata().map(|m| m.len()), d.metadata().map(|m| m.len())) else { return false };
    if dl > sl {
        return false;
    }
    let n = dl.min(COMPARED);
    let (mut a, mut b) = (Vec::new(), Vec::new());
    if s.take(n).read_to_end(&mut a).is_err() || d.take(n).read_to_end(&mut b).is_err() || a.len() != b.len() {
        return false;
    }
    a.chunks(STEP).zip(b.chunks(STEP)).all(|(x, y)| {
        let filled = y.iter().rposition(|&v| v != 0).map_or(0, |i| i + 1);
        x[..filled] == y[..filled]
    })
}

/// When an interrupted job wrote its files: from its start, which its journal's name tells, to the last record in it. A file is
/// begun right after the record of the one before it, so what the cut left half done was made in this time too.
struct Written {
    from: SystemTime,
    to: SystemTime,
}

impl Written {
    fn of(journal: &Path, dest: &Path) -> Option<Written> {
        // (a server's clock can be off by more; here the last records may have been lost with the program, a quarter of a second's worth)
        let slack = Duration::from_secs(if crate::drives::is_network_path(dest) { 120 } else { 10 });
        let started: u64 = journal.file_stem()?.to_str()?.split('-').nth(1)?.parse().ok()?;
        let to = std::fs::metadata(journal).and_then(|m| m.modified()).ok()?;
        Some(Written { from: SystemTime::UNIX_EPOCH + Duration::from_millis(started) - slack, to: to + slack })
    }

    /// The question about what is at `j`'s destination when this job did not put it there: a file made there by hand before the job
    /// was carried on, or one on another stick that has the same letter now. It was taken for a partial copy and written over.
    /// `None`: nothing there, a partial copy of this job, or the file the user already chose to replace, as it was then.
    fn stranger(&self, kind: Transfer, j: &Job) -> Option<Conflict> {
        let dst = std::fs::symlink_metadata(exact(&j.dst)).ok()?;
        let src = std::fs::symlink_metadata(exact(&j.src)).ok()?;
        if src.is_dir() && dst.is_dir() {
            // (a folder that is only renamed: Windows refuses to put one over another, and the shell's engine merges the two)
            return None;
        }
        let in_time = if j.replace {
            // (written beside it, under a temporary name: the file itself still has the date it was asked about with)
            dst.modified().is_ok_and(|t| t <= self.to)
        } else {
            dst.created().is_ok_and(|t| self.from <= t && t <= self.to)
        };
        // (a finished copy whose record was lost, with dates of the source's)
        let by_dates = in_time || (src.is_file() && same_meta(kind, &j.src, &j.dst));
        // The dates alone took any file made there while the job ran for its own half copy, and it was written over unasked. What the
        // job wrote is the source's own bytes. (A file the user chose to replace is somebody else's by nature: its date decides.)
        if by_dates && (j.replace || !src.is_file() || written_from(&j.src, &j.dst)) {
            return None;
        }
        Some(Conflict {
            src: j.src.clone(),
            dst: j.dst.clone(),
            src_dir: src.is_dir(),
            dst_dir: dst.is_dir(),
            src_size: if src.is_dir() { 0 } else { src.len() },
            dst_size: if dst.is_dir() { 0 } else { dst.len() },
            src_time: src.modified().ok(),
            dst_time: dst.modified().ok(),
        })
    }
}

/// Carries an interrupted job on with its original plan: no conflict is asked again. A file is
/// skipped only when the journal says it finished (and its copy is checked in `finish` for every
/// file, skipped or not). Anything else at a destination is a partial copy from the cut, and is
/// replaced (through a temporary name, as always), or a file that came there since, which is asked
/// about ([`Written::stranger`]). Moves delete sources only after the check.
/// A source that is away ends in [`SourceAway`] and another drive in its place in [`OtherDrive`], both with the journal kept, items
/// removed from it in [`ItemsGone`].
pub fn resume(journal: &Path, tracker: Arc<Tracker>) -> anyhow::Result<bool> {
    let Some(mut l) = load(journal) else {
        discard(journal);
        return Ok(true);
    };
    let tag = journal.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let mut p = Plan::default();
    let mut finished: HashSet<usize> = HashSet::new();
    // answered with "skip" when the job was carried on before
    let mut skipped: HashSet<usize> = HashSet::new();
    let mut jobs: Vec<Job> = Vec::new();
    for r in &l.records {
        match (r[0].as_str(), r.len()) {
            ("D", 2) => p.dirs.push(PathBuf::from(&r[1])),
            ("N", 3) => p.new_dirs.push((PathBuf::from(&r[1]), PathBuf::from(&r[2]))),
            ("S", 2) => p.src_dirs.push(PathBuf::from(&r[1])),
            ("W", 2) => p.whole.push(PathBuf::from(&r[1])),
            ("L", 3) => p.links.push((PathBuf::from(&r[1]), PathBuf::from(&r[2]))),
            ("A", 3) => {
                let dst = PathBuf::from(&r[2]);
                p.apart.push(DirFallback { src: PathBuf::from(&r[1]), parent: dst.parent().unwrap_or(Path::new("")).to_path_buf(), dst });
            }
            ("J", 6) => jobs.push(Job {
                op: if r[1] == "r" { Op::Rename } else { Op::Copy },
                replace: r[2] == "1",
                size: r[3].parse().unwrap_or(0),
                src: PathBuf::from(&r[4]),
                dst: PathBuf::from(&r[5]),
                resume: false,
            }),
            ("F", 2) => {
                if let Ok(i) = r[1].parse() {
                    finished.insert(i);
                }
            }
            ("X", 2) => {
                if let Ok(i) = r[1].parse() {
                    skipped.insert(i);
                }
            }
            _ => {}
        }
    }
    // before anything is changed: a job whose source is away stays exactly as it is
    let gone = items_gone(&l.info, &mut p, &jobs, &(&finished | &skipped))?;
    if let Some(at) = lost(&l.info.dest) {
        return Err(SourceAway { at }.into());
    }
    right_drives(&l, &jobs, &finished)?;
    p.ends = Some((l.info.sources.clone(), l.info.dest.clone()));
    let written = Written::of(journal, &l.info.dest);
    let (at, strangers): (Vec<usize>, Vec<Conflict>) =
        jobs.iter().enumerate().filter(|(i, _)| !finished.contains(i) && !skipped.contains(i)).filter_map(|(i, j)| Some((i, written.as_ref()?.stranger(l.info.kind, j)?))).unzip();
    let answers = match &tracker.ask {
        _ if strangers.is_empty() => Some(Vec::new()),
        Some(ask) => ask(&strangers),
        None => Some(vec![Resolve::KeepBoth; strangers.len()]),
    };
    // (cancelled at the question: the job stays as it is, to be carried on later)
    let Some(answers) = answers else { return Ok(false) };
    p.taken = jobs.iter().map(|j| key(&j.dst)).collect();
    // The answers go into the journal: cut off once more, the job goes on with them. Its last record is newer then, and a file that was
    // asked about now would count as the job's own.
    let mut plan_records: Vec<&mut Vec<String>> = l.records.iter_mut().filter(|r| r[0] == "J" && r.len() == 6).collect();
    for ((i, c), answer) in at.into_iter().zip(&strangers).zip(answers) {
        let j = &mut jobs[i];
        match c.settled(answer) {
            Resolve::Skip => {
                skipped.insert(i);
            }
            Resolve::Replace if !c.mismatched() => {
                j.replace = true;
                p.replacements.remember(c.clone());
            }
            other => {
                let wanted = match other {
                    Resolve::As(name) if plain_name(&name) => c.dst.with_file_name(name),
                    _ => c.dst.clone(),
                };
                j.dst = if p.taken.contains(&key(&wanted)) || there(&wanted) { p.free_name(&wanted, c.src_dir) } else { wanted };
                j.replace = false;
                p.taken.insert(key(&j.dst));
            }
        }
        plan_records[i][2] = if j.replace { "1" } else { "0" }.to_string();
        plan_records[i][5] = ps(&j.dst);
    }
    l.records.retain(|r| r[0] != "X");
    l.records.extend(skipped.iter().map(|i| vec!["X".to_string(), i.to_string()]));
    let mut already = Vec::new();
    let mut index = Vec::new();
    for (i, mut j) in jobs.into_iter().enumerate() {
        if skipped.contains(&i) {
            continue;
        }
        let src_there = std::fs::symlink_metadata(exact(&j.src)).is_ok();
        let dst_there = std::fs::symlink_metadata(exact(&j.dst)).is_ok();
        match j.op {
            Op::Rename => {
                if !src_there {
                    continue; // renamed before the cut, or in `gone`
                }
            }
            Op::Copy => {
                let tmp = part_name(&j.dst, &tag);
                if !src_there {
                    let _ = std::fs::remove_file(exact(&tmp));
                    continue; // a move that already deleted it (its copy checked out then), or in `gone`
                }
                if dst_there && finished.contains(&i) {
                    let _ = std::fs::remove_file(exact(&tmp));
                    already.push((j.src.clone(), j.dst.clone()));
                    continue;
                }
                if copies_restartably(true, j.size, &j.src, &j.dst) && (if j.replace { std::fs::symlink_metadata(exact(&tmp)).is_ok() } else { dst_there }) {
                    // a restartable copy cut off mid-way: it carries on where it stopped
                    j.resume = true;
                } else {
                    let _ = std::fs::remove_file(exact(&tmp));
                    // Replace a partial copy or the file the plan already meant to replace.
                    j.replace = j.replace || dst_there;
                }
            }
        }
        index.push(i);
        p.jobs.push(j);
    }
    if !l.rename && l.info.kind == Transfer::Move {
        for s in &l.info.sources {
            if exact(s).is_dir() && !p.whole.contains(s) {
                walk_dirs(s, &mut p.src_dirs);
            }
        }
    }
    // a clean journal (no torn tail) to go on recording into
    let w = crate::journal::rewrite(journal, &l.records)?;
    let jr = Jr { w: Mutex::new((w, Instant::now())), path: journal.to_path_buf() };
    tracker.set_verify(l.info.verify);
    let threads = if l.rename { 4 } else { threads_for(&l.info.sources, &l.info.dest) };
    let out = run_jobs(p, &tracker, threads, Some((&jr, index)), already);
    let kind = if l.rename { Transfer::Move } else { l.info.kind };
    // done, failed or cancelled by the user: either way nothing is left to resume. Only a drive that went away again keeps the job
    let r = end(kind, &l.info.sources, &l.info.dest, &tracker, out, Some(jr));
    notify_folders(l.info.sources.iter().filter_map(|s| s.parent()), &l.info.dest);
    for i in &gone.items {
        log::warn!("fastcopy: {} is no longer there, left out", i.display());
    }
    // (cancelled, or failed for another reason: that is what the user is told)
    if matches!(r, Ok(true)) && !gone.items.is_empty() {
        return Err(gone.into());
    }
    r
}

/// Error text for copies that didn't verify (translated by the app).
pub const NOT_VERIFIED: &str = "Doğrulanamayan dosyalar";
/// Shown while copies are read back.
pub const VERIFYING: &str = "Doğrulanıyor…";

/// Makes the junctions of a move again at their new places and takes the old ones away; gives how many had to stay. One that leads
/// into a folder of the same move (`folders`: source folder, its copy) leads to the copy from now on, since the original goes.
fn move_links(links: &[(PathBuf, PathBuf)], sources: &[PathBuf], folders: &[(PathBuf, PathBuf)], tracker: &Tracker) -> usize {
    if links.is_empty() {
        return 0;
    }
    let mut moved: HashMap<String, &Path> = folders.iter().map(|(from, to)| (key(from), to.as_path())).collect();
    // (the folders above a junction too: one that was merged into a folder already there is not a new one)
    for (src, dst) in links {
        for (a, b) in src.ancestors().zip(dst.ancestors()).skip(1).take_while(|(a, _)| sources.iter().any(|s| a.starts_with(s))) {
            moved.entry(key(a)).or_insert(b);
        }
    }
    let mut stay = 0;
    for (src, dst) in links {
        if tracker.stopped() {
            break;
        }
        // (carried on after a cut: this one was done before it)
        let Some(target) = crate::junction::target(&exact(src)) else { continue };
        let there = target.ancestors().find_map(|a| Some(moved.get(&key(a))?.join(target.strip_prefix(a).ok()?)));
        // (joined with nothing, a path ends in a separator)
        let there = there.map(|t| t.components().collect::<PathBuf>()).unwrap_or(target);
        let made = crate::junction::point(&exact(dst), &there).and_then(|()| Ok(std::fs::remove_dir(exact(src))?));
        if let Err(e) = made {
            log::warn!("fastcopy: a junction stays where it was ({}): {e:#}", src.display());
            stay += 1;
        }
    }
    stay
}

/// Every folder under `dir` (and `dir`).
fn walk_dirs(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        if let Ok(rd) = std::fs::read_dir(exact(&d)) {
            for e in rd.flatten() {
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    stack.push(d.join(e.file_name()));
                }
            }
        }
        out.push(d);
    }
}

/// Gives `made` the created date of `from`, a file's or a folder's.
///
/// WHY: a move to another drive copies, and Windows gives every copy the moment it was made as its created date. With the original
/// deleted, the real one was gone for good. Explorer keeps it when it moves (a copy that stays a copy is a new file there too).
pub(crate) fn keep_created_date(from: &Path, made: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
    // (a folder opens too; and a link itself, not the file it points at, which is somebody else's)
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let created = std::fs::symlink_metadata(exact(from))?.created()?;
    let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
    let f = std::fs::OpenOptions::new().access_mode(FILE_WRITE_ATTRIBUTES).share_mode(7).custom_flags(flags).open(exact(made))?;
    f.set_times(std::fs::FileTimes::new().set_created(created))
}

/// [`keep_created_date`] for all of a move, as many at once as it copied. A date that cannot be set (a share or a file system that
/// takes none) holds nothing up: the item is moved all the same.
fn keep_created_dates(pairs: &[&(PathBuf, PathBuf)], tracker: &Tracker) {
    let Some((from, made)) = pairs.first() else { return };
    let (next, failed) = (AtomicUsize::new(0), AtomicUsize::new(0));
    std::thread::scope(|s| {
        for _ in 0..threads_for(std::slice::from_ref(from), made).min(pairs.len()) {
            s.spawn(|| {
                while let Some((from, made)) = pairs.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if tracker.stopped() {
                        return;
                    }
                    if let Err(e) = keep_created_date(from, made)
                        && failed.fetch_add(1, Ordering::Relaxed) == 0
                    {
                        log::info!("move: {} keeps its new created date ({e})", made.display());
                    }
                }
            });
        }
    });
    let failed = failed.into_inner();
    if failed > 1 {
        log::info!("move: {failed} items keep their new created date");
    }
}

/// A source's size and time when its copy was checked: it goes at the end of the move only while it is still that.
type Checked = HashMap<PathBuf, (u64, Option<SystemTime>)>;

fn size_and_time(p: &Path) -> Option<(u64, Option<SystemTime>)> {
    std::fs::metadata(exact(p)).ok().map(|m| (m.len(), m.modified().ok()))
}

/// Sources whose copy doesn't match. `checked`: for a move, how each source was just before it was compared.
fn check(kind: Transfer, pairs: &[(PathBuf, PathBuf)], mode: Verify, tracker: &Tracker, checked: &mut Checked) -> Vec<PathBuf> {
    if mode == Verify::Off || pairs.is_empty() {
        return Vec::new();
    }
    if mode == Verify::Full {
        (tracker.on_progress)(1000, 0, Some(VERIFYING.to_string()));
    }
    let next = AtomicUsize::new(0);
    let bad = Mutex::new(Vec::new());
    let states = Mutex::new(std::mem::take(checked));
    // (reading both copies back: as many at once as the copy itself took, a spinning disk one)
    let threads = pairs.first().map_or(2, |(a, b)| threads_for(std::slice::from_ref(a), b)).min(8);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                // A folder can be on a different volume from its drive letter. Check each folder once per worker.
                let mut exfat = HashMap::new();
                let mut buffers = CompareBuffers::default();
                loop {
                    if tracker.stopped() {
                        return;
                    }
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some((a, b)) = pairs.get(i) else { return };
                    if kind == Transfer::Move && let Some(was) = size_and_time(a) {
                        states.lock().unwrap().insert(a.clone(), was);
                    }
                    let is_exfat = || *exfat.entry(b.parent()).or_insert_with(|| on_exfat(b));
                    let same = match mode {
                        Verify::Quick if same_meta_on(kind, a, b, is_exfat) => true,
                        // (a drive that gives the copy a date of its own, such as a cloud drive: then the bytes decide, or a move
                        // there would keep every source)
                        Verify::Quick => {
                            if same_len(a, b) {
                                (tracker.on_progress)(1000, (i * 1000 / pairs.len()) as u32, Some(VERIFYING.to_string()));
                            }
                            same_len(a, b) && same_bytes(a, b, tracker, &mut buffers).unwrap_or(false)
                        }
                        _ => same_len(a, b) && same_bytes(a, b, tracker, &mut buffers).unwrap_or(false),
                    };
                    if tracker.cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    if !same {
                        log::warn!("fastcopy: {} does not match {}", b.display(), a.display());
                        bad.lock().unwrap().push(a.clone());
                    }
                    if mode == Verify::Full && i % 16 == 0 {
                        (tracker.on_progress)(1000, (i * 1000 / pairs.len()) as u32, None);
                    }
                }
            });
        }
    });
    *checked = states.into_inner().unwrap();
    bad.into_inner().unwrap()
}

/// If Windows can't identify the volume, compare the contents before removing the original.
fn on_exfat(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::GetVolumeInformationByHandleW;
    let Ok(file) = std::fs::OpenOptions::new().access_mode(0).share_mode(7).open(exact(path)) else { return false };
    let mut fs = [0u16; 261];
    unsafe { GetVolumeInformationByHandleW(HANDLE(file.as_raw_handle()), None, None, None, None, Some(&mut fs)) }.is_ok()
        && crate::wide::from_wide(&fs).eq_ignore_ascii_case("exFAT")
}

fn same_meta(kind: Transfer, a: &Path, b: &Path) -> bool {
    same_meta_on(kind, a, b, || on_exfat(b))
}

/// exFAT rounds modification times to 10 ms. On other volumes even a smaller difference
/// can mean someone edited the file (#7400).
fn same_meta_on(kind: Transfer, a: &Path, b: &Path, exfat: impl FnOnce() -> bool) -> bool {
    let (Ok(ma), Ok(mb)) = (std::fs::metadata(exact(a)), std::fs::metadata(exact(b))) else { return false };
    if ma.len() != mb.len() {
        return false;
    }
    match (ma.modified(), mb.modified()) {
        (Ok(x), Ok(y)) if x == y => true,
        (Ok(x), Ok(y)) => x.duration_since(y).or_else(|_| y.duration_since(x)).is_ok_and(|d| match kind {
            Transfer::Copy => d <= Duration::from_secs(2),
            Transfer::Move => d <= Duration::from_millis(10) && exfat(),
        }),
        _ => false,
    }
}

fn same_len(a: &Path, b: &Path) -> bool {
    matches!((std::fs::metadata(exact(a)), std::fs::metadata(exact(b))), (Ok(x), Ok(y)) if x.len() == y.len())
}

fn same_readers(fa: &mut impl std::io::Read, fb: &mut impl std::io::Read, ba: &mut [u8], bb: &mut [u8], tracker: &Tracker) -> std::io::Result<bool> {
    loop {
        if tracker.stopped() {
            return Ok(false);
        }
        let n = fb.read(bb)?;
        if n == 0 {
            return Ok(fa.read(&mut ba[..1])? == 0);
        }
        let mut m = 0;
        while m < n {
            let k = fa.read(&mut ba[m..n])?;
            if k == 0 {
                return Ok(false);
            }
            m += k;
        }
        if ba[..n] != bb[..n] {
            return Ok(false);
        }
    }
}

/// A worker reuses these buffers across files. A quick check that only needs dates and sizes never allocates them.
#[derive(Default)]
struct CompareBuffers(Vec<u8>);

impl CompareBuffers {
    fn pair(&mut self) -> std::io::Result<(&mut [u8], &mut [u8])> {
        const CHUNK: usize = 1 << 20;
        const ALIGN: usize = 4096;
        // Unbuffered reads need a sector-aligned address. Leave room to start at the next boundary.
        if self.0.is_empty() {
            let size = 2 * CHUNK + ALIGN - 1;
            self.0.try_reserve_exact(size).map_err(std::io::Error::other)?;
            self.0.resize(size, 0);
        }
        let offset = self.0.as_ptr().align_offset(ALIGN);
        Ok(self.0[offset..offset + 2 * CHUNK].split_at_mut(CHUNK))
    }
}

/// Read the copy past the cache when the file system supports it.
fn same_bytes(a: &Path, b: &Path, tracker: &Tracker, buffers: &mut CompareBuffers) -> std::io::Result<bool> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
    const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;
    let mut fa = std::fs::OpenOptions::new().read(true).custom_flags(FILE_FLAG_SEQUENTIAL_SCAN).open(exact(a))?;
    // (a cloud's own file system may not take the unbuffered open; read through the cache then)
    let mut fb = match std::fs::OpenOptions::new().read(true).custom_flags(FILE_FLAG_NO_BUFFERING).open(exact(b)) {
        Ok(f) => f,
        Err(_) => std::fs::OpenOptions::new().read(true).custom_flags(FILE_FLAG_SEQUENTIAL_SCAN).open(exact(b))?,
    };
    let (ba, bb) = buffers.pair()?;
    same_readers(&mut fa, &mut fb, ba, bb, tracker)
}

/// `inner` is `outer` or inside it, comparing like Windows does (case-insensitive, either
/// separator).
fn inside(inner: &Path, outer: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
    let (i, o) = (norm(inner), norm(outer));
    i == o || i.strip_prefix(&o).is_some_and(|rest| rest.starts_with('\\'))
}

/// The sources on the volume of `dir` (a move of them is a rename), and the others.
fn by_volume(sources: &[PathBuf], dir: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    // asked once per folder: thousands of items usually come from one
    let mut asked: HashMap<&Path, bool> = HashMap::new();
    let (mut here, mut there) = (Vec::new(), Vec::new());
    for s in sources {
        // the folder, not the item: a link is moved itself, wherever it points
        let from = s.parent().unwrap_or(s);
        let same = *asked.entry(from).or_insert_with(|| same_volume(from, dir));
        if same { &mut here } else { &mut there }.push(s.clone());
    }
    (here, there)
}

/// Whether two folders are on one volume: the same drive letter or `\\server\share`, and no junction or mounted folder on the way
/// that leads to another disk. By the letter alone, a move from C: into a folder of C: that is a junction to D: was planned as
/// renames; they all failed, and the shell's engine copied the files with a percentage that stood near 99 from early on.
fn same_volume(a: &Path, b: &Path) -> bool {
    // (a folder that cannot be asked counts by its letter)
    same_root(a, b) && !matches!((volume_serial(a), volume_serial(b)), (Some(x), Some(y)) if x != y)
}

/// The serial number of the volume a folder is really on, links followed.
fn volume_serial(dir: &Path) -> Option<u32> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let f = std::fs::OpenOptions::new().access_mode(0).share_mode(7).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(exact(dir)).ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut info) }.ok()?;
    Some(info.dwVolumeSerialNumber)
}

/// Same drive letter or same `\\server\share`, by the paths alone.
fn same_root(a: &Path, b: &Path) -> bool {
    use std::path::Component;
    let root = |p: &Path| match p.components().next() {
        Some(Component::Prefix(x)) => Some(x.as_os_str().to_string_lossy().to_lowercase()),
        _ => None,
    };
    root(a).is_some() && root(a) == root(b)
}

/// The kinds chosen by hand for drives (Settings › Advanced), by volume key ("E:"): they win over what Windows reports.
static DISK_OVERRIDES: std::sync::RwLock<Vec<(String, crate::drives::DiskKind)>> = std::sync::RwLock::new(Vec::new());

/// Sets the hand-chosen disk kinds (the app, before each transfer).
pub fn set_disk_overrides(list: Vec<(String, crate::drives::DiskKind)>) {
    *DISK_OVERRIDES.write().unwrap_or_else(|e| e.into_inner()) = list;
}

/// The kind of disk the engine sizes its work for at `p`: the one chosen by hand, or what Windows reports.
pub fn kind_for(p: &Path) -> crate::drives::DiskKind {
    let key = volume_key(p);
    let chosen = DISK_OVERRIDES.read().unwrap_or_else(|e| e.into_inner()).iter().find(|(k, _)| k.eq_ignore_ascii_case(&key)).map(|(_, kind)| *kind);
    chosen.unwrap_or_else(|| crate::drives::disk_kind(p))
}

/// How many files at once on a kind of disk, with `cores` processor threads. A spinning disk takes one (two make its head jump
/// between them); so does removable media: one stick has one write queue, so two files written at once interleave their clusters
/// and the copy slows to a fraction of the stick's single-stream speed (issue 2265: six 600 MB files to a 32 GB FAT32 stick at
/// about 6 MB/s, against about 19 MB/s copied one at a time). Network shares and unknown disks take two; a SATA SSD up to 8; an
/// NVMe SSD up to 16. A DRAM-less NVMe drive takes as many as one with DRAM: measured with 10,000 small files on one (WD Blue
/// SN5000), 16 at once was fastest (4.1 s, 8 at once 5.7 s, 4 at once 9.5 s).
pub fn threads_for_kind(kind: crate::drives::DiskKind, cores: usize) -> usize {
    use crate::drives::DiskKind::*;
    match kind {
        Hdd | UsbStick => 1,
        Network | Unknown => 2,
        SataSsd => cores.clamp(4, 8),
        NvmeSsd | DramlessSsd => cores.clamp(4, 16),
    }
}

/// Parallel copies pay off on SSDs. A spinning disk on either side copies ONE file at a time: two at once already make its head
/// jump between them, and the copy turns from sequential into random reads (issue 679: an HDD and an HDD-backed NAS were much slower
/// than Explorer). So does a USB disk that does not say what it is (most likely a spinning one in an enclosure), and a USB stick:
/// two files at once interleave their writes on the one stick (issue 2265). Network shares, whose disks we can't ask about, take two.
fn threads_for(sources: &[PathBuf], dest: &Path) -> usize {
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let paths = sources.iter().map(PathBuf::as_path).chain(std::iter::once(dest));
    // the fewest any side allows; once per drive or share (5,000 files selected in one folder asked the same disk 5,000 times,
    // each a volume open and a query, before the first byte)
    let mut most = cores.clamp(4, 16);
    let mut seen = std::collections::HashSet::new();
    for p in paths {
        if !seen.insert(volume_key(p)) {
            continue;
        }
        most = most.min(threads_for_kind(kind_for(p), cores));
    }
    most
}

/// The drive (`C:`) or share (`\\server\share`) a path is on, to ask about each once.
fn volume_key(p: &Path) -> String {
    let s = p.to_string_lossy();
    let s = s.strip_prefix(r"\\?\UNC\").map(|r| format!(r"\\{r}")).unwrap_or_else(|| s.strip_prefix(r"\\?\").unwrap_or(&s).to_string());
    if s.len() >= 2 && s.as_bytes()[1] == b':' {
        return s[..2].to_ascii_uppercase();
    }
    if let Some(rest) = s.strip_prefix(r"\\") {
        let mut parts = rest.split('\\');
        return format!(r"\\{}\{}", parts.next().unwrap_or(""), parts.next().unwrap_or("")).to_lowercase();
    }
    s
}

/// Whether `p` is on a local or network file system path we can copy into directly (not a
/// shell namespace, library, phone, …).
fn local_fs(p: &Path) -> bool {
    let s = p.to_string_lossy();
    (s.len() >= 3 && s.as_bytes()[1] == b':') || s.starts_with(r"\\") && !s.starts_with(r"\\?\")
}

#[cfg(test)]
mod leftover_tests {
    use super::*;

    #[test]
    fn the_shells_leftovers_report_on_the_operations_card_and_obey_its_pause() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let s = seen.clone();
        let main = Arc::new(Tracker::new(Box::new(move |t, d, n| s.lock().unwrap().push((t, d, n))), Arc::new(std::sync::atomic::AtomicBool::new(false))));
        let t = leftover_tracker(&main);
        (t.on_progress)(10, 4, Some("big.iso".into()));
        assert_eq!(*seen.lock().unwrap(), vec![(10, 4, Some("big.iso".to_string()))]);
        main.paused.store(true, Ordering::Relaxed);
        assert!(t.paused.load(Ordering::Relaxed), "the card's Pause holds the shell's part");
        main.cancel.store(true, Ordering::Relaxed);
        assert!(t.cancel.load(Ordering::Relaxed));
        t.results.lock().unwrap().push(("a".into(), "b".into()));
        assert!(main.results.lock().unwrap().is_empty(), "its results stay its own");
    }
}

#[cfg(test)]
mod tests {

    /// Issue 938: Windows uses the faster plain copy when either end is on SMB.
    #[test]
    fn only_newer_is_settled_by_the_dates_of_the_question() {
        let at = |s| Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(s));
        let ask = |from, to| Conflict { src: "a".into(), dst: "b".into(), src_dir: true, dst_dir: true, src_size: 0, dst_size: 0, src_time: from, dst_time: to };
        assert_eq!(ask(at(2), at(1)).settled(Resolve::Newer), Resolve::Replace);
        assert_eq!(ask(at(1), at(1)).settled(Resolve::Newer), Resolve::Skip);
        assert_eq!(ask(None, at(1)).settled(Resolve::Newer), Resolve::Skip);
        assert_eq!(ask(at(1), at(2)).settled(Resolve::KeepBoth), Resolve::KeepBoth);
    }

    #[test]
    fn only_what_moves_into_an_encrypted_folder_is_encrypted() {
        use super::wants_encryption;
        let (folder, encrypted) = (0x10, 0x10 | crate::fileinfo::ENCRYPTED);
        assert!(wants_encryption(encrypted, 0x20) && wants_encryption(encrypted, folder));
        assert!(!wants_encryption(folder, 0x20), "an ordinary folder");
        assert!(!wants_encryption(encrypted, encrypted), "it is already");
        assert!(!wants_encryption(encrypted, 0x4) && !wants_encryption(encrypted, 0x400), "a system file, a link");
        assert!(!wants_encryption(u32::MAX, 0x20) && !wants_encryption(encrypted, u32::MAX), "not there");
    }

    #[test]
    fn only_big_journaled_copies_between_local_paths_are_restartable() {
        use std::path::Path;
        let big = super::RESTARTABLE_MIN;
        let local = std::env::temp_dir().join("big.bin");
        assert!(super::copies_restartably(true, big, &local, &local));
        // (between two NVMe drives such a file goes past the cache instead: never both, so a resume knows which one was cut off)
        assert!(!super::past_cache(big, &local, &local), "inside one drive: through the cache");
        for other in ('C'..='Z').map(|l| std::path::PathBuf::from(format!(r"{l}:\big.bin"))) {
            assert!(!super::past_cache(super::PAST_CACHE_MIN - 1, &local, &other), "under 2 GB: through the cache");
            assert_ne!(super::copies_restartably(true, big, &local, &other), super::past_cache(big, &local, &other) || crate::drives::is_network_path(&other));
        }
        let gone = Path::new(r"\\?\Volume{00000000-0000-0000-0000-000000000000}\big.bin");
        assert!(!super::past_cache(big, gone, &local) && !super::past_cache(big, &local, gone), "a disk that does not say what it is");
        assert!(super::copies_restartably(true, big, gone, &local), "stays restartable");
        assert!(!super::copies_restartably(true, big - 1, &local, &local), "under 2 GB: plain");
        assert!(!super::copies_restartably(false, big, &local, &local), "no journal: plain");
        for network in [Path::new(r"\\server\share\big.bin"), Path::new(r"\\?\UNC\server\share\big.bin")] {
            assert!(!super::copies_restartably(true, big, network, &local));
            assert!(!super::copies_restartably(true, big, &local, network));
            assert!(!super::past_cache(big, network, &local) && !super::past_cache(big, &local, network));
        }
    }

    /// A file above the size for big blocks arrives whole, whether this disk gets them or not, an odd length included.
    #[test]
    fn a_file_copied_in_big_blocks_is_the_same_file() {
        let dir = std::env::temp_dir().join(format!("rf-bigblock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("to")).unwrap();
        let (src, dst) = (dir.join("a.bin"), dir.join("to").join("a.bin"));
        let data: Vec<u8> = (0..(70usize << 20) + 4321).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        std::fs::write(&src, &data).unwrap();
        assert!(!super::big_blocks((64 << 20) - 1, &src, &dst), "a small file: Windows' own blocks");
        let network = Path::new(r"\\server\share\a.bin");
        assert!(!super::big_blocks(1 << 32, network, &dst) && !super::big_blocks(1 << 32, &src, network));
        let go = || {
            let tracker = Arc::new(Tracker::new(Box::new(|_, _, _| {}), Arc::new(AtomicBool::new(false))));
            super::transfer(Transfer::Copy, &[src.clone()], &dir.join("to"), tracker)
        };
        go().unwrap();
        assert!(std::fs::read(&dst).unwrap() == data);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Issue 608: while a file is copied it can't be deleted or renamed away, and can still be read and copied.
    #[test]
    fn a_file_being_copied_cannot_be_deleted() {
        let dir = std::env::temp_dir().join(format!("rf-hold-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("a.bin");
        std::fs::write(&src, vec![7u8; 4096]).unwrap();
        let held = hold_source(&src).expect("held");
        assert_eq!(std::fs::remove_file(&src).unwrap_err().raw_os_error(), Some(32), "in use");
        assert!(std::fs::rename(&src, dir.join("b.bin")).is_err());
        assert_eq!(std::fs::read(&src).unwrap().len(), 4096);
        let (s, d) = (long_path(&src), long_path(&dir.join("c.bin")));
        unsafe { CopyFile2(PCWSTR(s.as_ptr()), PCWSTR(d.as_ptr()), None) }.unwrap();
        drop(held);
        std::fs::remove_file(&src).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn each_kind_of_disk_gets_its_number_of_files_at_once() {
        use crate::drives::DiskKind::*;
        assert_eq!(super::threads_for_kind(Hdd, 32), 1);
        assert_eq!(super::threads_for_kind(UsbStick, 32), 1);
        assert_eq!(super::threads_for_kind(Network, 32), 2);
        assert_eq!(super::threads_for_kind(SataSsd, 32), 8);
        assert_eq!(super::threads_for_kind(NvmeSsd, 32), 16);
        assert_eq!(super::threads_for_kind(DramlessSsd, 2), 4);
        // a kind chosen by hand wins over what Windows says
        super::set_disk_overrides(vec![("Q:".into(), Hdd)]);
        assert_eq!(super::kind_for(std::path::Path::new(r"q:\x\y")), Hdd);
        super::set_disk_overrides(Vec::new());
    }

    #[test]
    fn volume_keys_group_by_drive_and_share() {
        use super::volume_key;
        use std::path::Path;
        assert_eq!(volume_key(Path::new(r"c:\a\b.txt")), "C:");
        assert_eq!(volume_key(Path::new(r"\\?\C:\uzun\yol")), "C:");
        assert_eq!(volume_key(Path::new(r"\\NAS\Paylaşım\x")), r"\\nas\paylaşım");
        assert_eq!(volume_key(Path::new(r"\\?\UNC\nas\paylaşım\y")), r"\\nas\paylaşım");
    }

    use super::*;

    #[test]
    fn wsl_paths_and_their_download_mark_files() {
        assert!(on_wsl(Path::new(r"\\wsl.localhost\Ubuntu\home\me\a.jpg")));
        assert!(on_wsl(Path::new(r"\\WSL$\Ubuntu\tmp")));
        assert!(on_wsl(Path::new(r"\\?\UNC\wsl.localhost\Debian\x")));
        assert!(!on_wsl(Path::new(r"C:\wsl.localhost\x")));
        assert!(!on_wsl(Path::new(r"\\nas\wsl.localhost")));
        let [a, b] = wsl_zone_files(Path::new(r"\\wsl.localhost\Ubuntu\a.jpg"));
        assert_eq!(a, Path::new(r"\\wsl.localhost\Ubuntu\a.jpg:Zone.Identifier"));
        assert_eq!(b.to_string_lossy(), "\\\\wsl.localhost\\Ubuntu\\a.jpg\u{F03A}Zone.Identifier");
    }

    /// The same file by two spellings is one file; two files are two.
    #[test]
    fn same_file_through_another_path() {
        let dir = std::env::temp_dir().join(format!("rf-samefile-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let (a, b) = (dir.join("a.txt"), dir.join("b.txt"));
        std::fs::write(&a, "x").unwrap();
        std::fs::write(&b, "x").unwrap();
        assert!(same_file(&a, &dir.join("sub").join("..").join("A.TXT")));
        assert!(same_file(&dir, &dir.join("sub").join("..")));
        assert!(!same_file(&a, &b));
        assert!(!same_file(&a, &dir.join("missing")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_merge_lists_file_ids_once_per_folder_only_when_names_match() {
        let base = base("merge-id-reads");
        let (src, dst) = (base.join("source"), base.join("out"));
        let into = dst.join("source");
        std::fs::create_dir(&src).unwrap();
        std::fs::create_dir_all(&into).unwrap();
        for name in ["one", "two"] {
            std::fs::write(src.join(name), name).unwrap();
        }
        let merge = || {
            ID_LISTINGS.set(0);
            plan(std::slice::from_ref(&src), &dst, false, &Names::new())
        };
        let check_new_files = || {
            let p = merge();
            assert_eq!(ID_LISTINGS.get(), 0);
            assert_eq!(p.jobs.len(), 2);
            assert!(p.conflicts.is_empty());
        };
        check_new_files();
        std::fs::write(into.join("other"), "other").unwrap();
        check_new_files();
        std::fs::hard_link(src.join("one"), into.join("one")).unwrap();
        std::fs::write(into.join("two"), "old").unwrap();
        let p = merge();
        assert_eq!(ID_LISTINGS.get(), 2);
        assert!(p.jobs.is_empty());
        assert_eq!(p.conflicts.len(), 1);
        assert_eq!(p.conflicts[0].0.dst, into.join("two"), "leave the hard link alone");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A merge planned from the listings: a hard link of the source is left alone, other files of its name are
    /// asked about (one differing in case too), a new name is copied; the inner folder goes item by item.
    #[test]
    fn a_merge_knows_a_hard_link_of_the_source() {
        let base = base("merge-listed");
        let (src, dst) = (base.join("kaynak"), base.join("hedef"));
        std::fs::create_dir_all(src.join("alt")).unwrap();
        std::fs::create_dir_all(dst.join("kaynak/alt")).unwrap();
        for n in ["bağlı.txt", "farklı.txt", "Harf.txt", "yeni.txt", "alt/iç.txt", "alt/başka.txt"] {
            std::fs::write(src.join(n), n).unwrap();
        }
        for n in ["bağlı.txt", "alt/iç.txt"] {
            std::fs::hard_link(src.join(n), dst.join("kaynak").join(n)).unwrap();
        }
        std::fs::write(dst.join("kaynak/farklı.txt"), b"eski").unwrap();
        std::fs::write(dst.join("kaynak/harf.txt"), b"eski").unwrap();
        std::fs::write(dst.join("kaynak/alt/başka.txt"), b"eski").unwrap();
        for i in 0..130 {
            std::fs::write(dst.join(format!("kaynak/alt/eski {i}.txt")), b"eski").unwrap();
        }
        let p = plan(&[src.clone()], &dst, false, &Names::new());
        let mut asked: Vec<PathBuf> = p.conflicts.iter().map(|c| c.0.dst.clone()).collect();
        let mut want: Vec<PathBuf> = ["farklı.txt", "Harf.txt", "alt/başka.txt"].iter().map(|n| dst.join("kaynak").join(n)).collect();
        asked.sort();
        want.sort();
        assert_eq!(asked, want);
        assert_eq!(p.jobs.iter().map(|j| j.dst.clone()).collect::<Vec<_>>(), vec![dst.join("kaynak/yeni.txt")]);
        // (where the volume lists file ids, the hard link was known from them)
        let ids = |d: &Path| listed_ids(d, &Default::default()).and_then(|(_, ids)| ids);
        if let (Some(a), Some(b)) = (ids(&src), ids(&dst.join("kaynak"))) {
            let n = |s: &str| OsString::from(s);
            assert_eq!(a.get(&n("bağlı.txt")), b.get(&n("bağlı.txt")));
            assert_ne!(a.get(&n("farklı.txt")), b.get(&n("farklı.txt")));
        }
        let _ = std::fs::remove_dir_all(&base);
    }
    use std::sync::atomic::AtomicBool;

    fn tracker() -> Tracker {
        Tracker::new(Box::new(|_, _, _| {}), Arc::new(AtomicBool::new(false)))
    }

    /// A copy cut off half-way (some files finished and recorded, one partial at its real name,
    /// a replace whose temporary copy was left behind), then resumed: the result is the same as
    /// an uncut copy, nothing is asked again, the user's "replace" answer still holds, and the
    /// journal is gone.
    #[test]
    fn resume_after_a_crash() {
        let b = base("resume");
        let src = b.join("kaynak");
        tree(&src);
        let dst = b.join("hedef");
        std::fs::create_dir_all(dst.join("kaynak")).unwrap();
        // an older file the user chose to replace
        std::fs::write(dst.join("kaynak/kök.txt"), b"eski").unwrap();
        set_journal_dir(std::env::temp_dir().join("rf-journals-test"));
        let t = answering(Resolve::Replace);
        let mut p = plan(std::slice::from_ref(&src), &dst, false, &Names::new());
        let list: Vec<Conflict> = p.conflicts.iter().map(|c| c.0.clone()).collect();
        p.resolve(&vec![Resolve::Replace; list.len()]);
        p.jobs = order(std::mem::take(&mut p.jobs));
        let jr = journal_start(Transfer::Copy, false, Verify::Full, std::slice::from_ref(&src), &dst, &p).expect("journal");
        for d in &p.dirs {
            let _ = std::fs::create_dir(d);
        }
        // the "crash": a third of the files done (most recorded), one partial, one torn temp
        let tag = jr.path.file_stem().unwrap().to_string_lossy().into_owned();
        let run = Run { tracker: &t, tag: tag.clone(), restartable: true, total: 1, done: AtomicU64::new(0), cancel: AtomicI32::new(0), clock: Mutex::new((Instant::now(), 0)), last_report: Mutex::new(Instant::now()), replacements: &Replacements::default() };
        let n = p.jobs.len();
        for (i, j) in p.jobs.iter().enumerate().take(n / 3) {
            run_job(j, &run).unwrap();
            if i % 4 != 0 {
                jr.done(i); // every 4th finished file's record is lost
            }
        }
        let partial = p.jobs[n / 3].clone();
        // (the source's first bytes, as a cut leaves them: anything else there is somebody else's file, and is asked about)
        let whole = std::fs::read(&partial.src).unwrap();
        std::fs::write(&partial.dst, &whole[..whole.len() / 2]).unwrap();
        let rep = p.jobs.iter().find(|j| j.replace).expect("the replace job").dst.clone();
        let name = rep.file_name().unwrap().to_string_lossy().into_owned();
        std::fs::write(rep.with_file_name(format!(".{name}.{tag}.rfpart")), b"yarim").unwrap();
        jr.sync();
        let journal = jr.path.clone();
        drop(jr); // the process dies: the journal stays
        let found = interrupted().into_iter().find(|i| i.journal == journal).expect("the cut job is found");
        assert_eq!(found.dest, dst);
        assert!(found.done > 0 && found.done < found.files);
        // resume: nothing is asked (an `ask` that panics proves it)
        let mut t2 = tracker();
        t2.ask = Some(Box::new(|_| panic!("resume must not ask")));
        assert!(resume(&journal, Arc::new(t2)).unwrap());
        same(&src, &dst.join("kaynak"));
        assert!(!journal.exists(), "the journal is removed once the job is done");
        let leftovers = std::fs::read_dir(dst.join("kaynak")).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".rfpart")).count();
        assert_eq!(leftovers, 0);
        let _ = std::fs::remove_dir_all(&b);
    }

    /// A job of three files, cut off in the second: the first is copied and recorded, the second has its full size and only half of
    /// its bytes (what CopyFile2 leaves, it reserves the size first), the third was not begun. Its journal, as the crash leaves it.
    fn cut_job(base: &Path, kind: Transfer) -> (PathBuf, PathBuf, PathBuf) {
        let (src, dst) = (base.join("card").join("DCIM"), base.join("Photos"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        for n in 1..=3 {
            std::fs::write(src.join(format!("{n}.jpg")), [n; 4096]).unwrap();
        }
        set_journal_dir(std::env::temp_dir().join("rf-journals-test"));
        let mut p = plan(std::slice::from_ref(&src), &dst, false, &Names::new());
        p.jobs.sort_by(|a, b| a.src.cmp(&b.src));
        let jr = journal_start(kind, false, Verify::Off, std::slice::from_ref(&src), &dst, &p).expect("journal");
        let to = dst.join("DCIM");
        std::fs::create_dir(&to).unwrap();
        std::fs::copy(src.join("1.jpg"), to.join("1.jpg")).unwrap();
        jr.done(0);
        jr.sync();
        std::fs::write(to.join("2.jpg"), [[2u8; 2048], [0; 2048]].concat()).unwrap();
        (src, to, jr.path.clone())
    }

    /// The card is unplugged, or another one is in the reader: the job is not "done". It stays, nothing is touched, and it is carried
    /// on once the source is back.
    #[test]
    fn a_job_whose_source_is_away_is_kept_until_it_is_back() {
        for kind in [Transfer::Copy, Transfer::Move] {
            let base = base("resume-away");
            let (src, to, journal) = cut_job(&base, kind);
            let (card, drawer) = (base.join("card"), base.join("drawer"));
            for another in [false, true] {
                std::fs::rename(&card, &drawer).unwrap();
                if another {
                    std::fs::create_dir_all(&src).unwrap();
                }
                let e = resume(&journal, Arc::new(tracker())).expect_err("nothing was copied");
                let at = if another { src.join("2.jpg") } else { card.clone() };
                assert_eq!(e.downcast_ref::<SourceAway>(), Some(&SourceAway { at }), "{kind:?}: {e:#}");
                assert!(journal.exists(), "{kind:?}: the job is kept");
                assert_eq!(std::fs::read(to.join("2.jpg")).unwrap()[2048..], [0; 2048], "nothing is touched");
                if another {
                    std::fs::remove_dir_all(&card).unwrap();
                }
                std::fs::rename(&drawer, &card).unwrap();
            }
            assert!(resume(&journal, Arc::new(tracker())).unwrap());
            for n in 1..=3 {
                assert_eq!(std::fs::read(to.join(format!("{n}.jpg"))).unwrap(), [n; 4096]);
            }
            assert_eq!(src.exists(), kind == Transfer::Copy);
            assert!(!journal.exists());
            let _ = std::fs::remove_dir_all(&base);
        }
    }

    /// A drive pulled out while a job runs: for the source and for the destination, for a copy and a move, the job says which one it
    /// was and how far it got, and stays. With the drive back it is carried on, and the file the cut left half done is copied again.
    #[test]
    fn a_drive_that_goes_away_keeps_the_job() {
        for kind in [Transfer::Copy, Transfer::Move] {
            for side in [Side::Source, Side::Destination] {
                let base = base("drive-gone");
                let (src, to, journal) = cut_job(&base, kind);
                let (drive, drawer) = (if side == Side::Source { base.join("card") } else { base.join("Photos") }, base.join("drawer"));
                let l = load(&journal).unwrap();
                let mut p = plan(&l.info.sources, &l.info.dest, false, &Names::new());
                p.ends = Some((l.info.sources.clone(), l.info.dest.clone()));
                p.jobs = (2..=3).map(|n| Job { op: Op::Copy, replace: false, size: 4096, src: src.join(format!("{n}.jpg")), dst: to.join(format!("{n}.jpg")), resume: false }).collect();
                (p.dirs, p.conflicts) = (Vec::new(), Vec::new());
                let jr = Jr { w: Mutex::new((crate::journal::rewrite(&journal, &l.records).unwrap(), Instant::now())), path: journal.clone() };
                std::fs::rename(&drive, &drawer).unwrap();
                let t = Arc::new(tracker());
                let out = run_jobs(p, &t, 1, Some((&jr, vec![1, 2])), vec![(src.join("1.jpg"), to.join("1.jpg"))]);
                let e = end(kind, &l.info.sources, &l.info.dest, &t, out, Some(jr)).expect_err("the drive is gone");
                let d = e.downcast_ref::<Disconnected>().unwrap_or_else(|| panic!("{kind:?} {side:?}: {e:#}"));
                assert_eq!((d.side, &d.at, d.done, d.left), (side, &drive, 1, 2), "{kind:?}");
                let job = d.job.clone().expect("a job to carry on");
                assert!(journal.exists() && interrupted().iter().any(|i| i.journal == journal), "asked about at the next start");
                // still away: the same job, nothing touched
                let e = resume(&job.journal, Arc::new(tracker())).expect_err("still away");
                assert_eq!(e.downcast_ref::<SourceAway>(), Some(&SourceAway { at: drive.clone() }), "{kind:?} {side:?}: {e:#}");
                std::fs::rename(&drawer, &drive).unwrap();
                assert_eq!(std::fs::read(to.join("2.jpg")).unwrap()[2048..], [0; 2048], "the half copy has its full size");
                for n in 1..=3 {
                    assert!(src.join(format!("{n}.jpg")).exists(), "no original is removed");
                }
                assert!(resume(&job.journal, Arc::new(tracker())).unwrap());
                for n in 1..=3 {
                    assert_eq!(std::fs::read(to.join(format!("{n}.jpg"))).unwrap(), [n; 4096], "{kind:?} {side:?}");
                }
                assert_eq!(src.exists(), kind == Transfer::Copy);
                assert!(!journal.exists());
                let _ = std::fs::remove_dir_all(&base);
            }
        }
    }

    /// A move whose card or whose destination was pulled out in the middle, and which was carried on: every file and the folder keep
    /// their created dates, also what was copied before the drive went.
    #[test]
    fn a_move_carried_on_after_its_drive_was_away_keeps_the_created_dates() {
        for side in [Side::Source, Side::Destination] {
            let base = base("drive-gone-created");
            let (src, to, journal) = cut_job(&base, Transfer::Move);
            let names = ["1.jpg", "2.jpg", "3.jpg", ""];
            let day = |i: usize| SystemTime::UNIX_EPOCH + Duration::from_secs(1_400_000_000 + i as u64 * 86_400);
            for (i, n) in names.iter().enumerate() {
                set_created(&src.join(n), day(i));
            }
            let (drive, drawer) = (if side == Side::Source { base.join("card") } else { base.join("Photos") }, base.join("drawer"));
            let l = load(&journal).unwrap();
            let mut p = plan(&l.info.sources, &l.info.dest, false, &Names::new());
            p.ends = Some((l.info.sources.clone(), l.info.dest.clone()));
            p.jobs = (2..=3).map(|n| Job { op: Op::Copy, replace: false, size: 4096, src: src.join(format!("{n}.jpg")), dst: to.join(format!("{n}.jpg")), resume: false }).collect();
            (p.dirs, p.conflicts) = (Vec::new(), Vec::new());
            let jr = Jr { w: Mutex::new((crate::journal::rewrite(&journal, &l.records).unwrap(), Instant::now())), path: journal.clone() };
            std::fs::rename(&drive, &drawer).unwrap();
            let t = Arc::new(tracker());
            let out = run_jobs(p, &t, 1, Some((&jr, vec![1, 2])), vec![(src.join("1.jpg"), to.join("1.jpg"))]);
            let e = end(Transfer::Move, &l.info.sources, &l.info.dest, &t, out, Some(jr)).expect_err("the drive is gone");
            assert!(e.is::<Disconnected>(), "{side:?}: {e:#}");
            std::fs::rename(&drawer, &drive).unwrap();
            assert!(resume(&journal, Arc::new(tracker())).unwrap());
            assert!(!src.exists());
            let wrong: Vec<&str> = names.iter().enumerate().filter(|(i, n)| created(&to.join(n)) != day(*i)).map(|x| *x.1).collect();
            assert_eq!(wrong, [""; 0], "{side:?}: these lost their created date");
            let _ = std::fs::remove_dir_all(&base);
        }
    }

    /// Another card, or another disk to copy to, is at the same place with the same names: nothing is copied from it, nothing is
    /// removed, and the job waits for the right one. Told by the files here, as both are on one volume.
    #[test]
    fn a_job_is_not_carried_on_with_another_drive() {
        for kind in [Transfer::Copy, Transfer::Move] {
            for side in [Side::Source, Side::Destination] {
                let base = base("drive-other");
                let (src, to, journal) = cut_job(&base, kind);
                if side == Side::Destination {
                    std::fs::copy(src.join("2.jpg"), to.join("2.jpg")).unwrap();
                    let l = load(&journal).unwrap();
                    crate::journal::rewrite(&journal, &l.records).unwrap().record(&["F", "1"]).unwrap();
                }
                let (drive, folder) = if side == Side::Source { (base.join("card"), &src) } else { (base.join("Photos"), &to) };
                let drawer = base.join("drawer");
                std::fs::rename(&drive, &drawer).unwrap();
                std::fs::create_dir_all(folder).unwrap();
                if side == Side::Source {
                    for n in 1..=3 {
                        std::fs::write(src.join(format!("{n}.jpg")), [n + 10; 5000]).unwrap();
                    }
                }
                let files = |d: &Path| std::fs::read_dir(d).unwrap().count();
                let before = (files(&src), files(&to));
                for _ in 0..2 {
                    let e = resume(&journal, Arc::new(tracker())).expect_err("another drive");
                    assert_eq!(e.downcast_ref::<OtherDrive>(), Some(&OtherDrive { side, at: drive.clone() }), "{kind:?} {side:?}: {e:#}");
                    assert_eq!((files(&src), files(&to)), before, "nothing is copied, nothing is removed");
                }
                assert!(interrupted().iter().any(|i| i.journal == journal), "asked about at the next start");
                std::fs::rename(&drive, base.join("the other one")).unwrap();
                std::fs::rename(&drawer, &drive).unwrap();
                assert!(resume(&journal, Arc::new(tracker())).unwrap());
                for n in 1..=3 {
                    assert_eq!(std::fs::read(to.join(format!("{n}.jpg"))).unwrap(), [n; 4096], "{kind:?} {side:?}");
                }
                assert_eq!(src.exists(), kind == Transfer::Copy);
                let _ = std::fs::remove_dir_all(&base);
            }
        }
    }

    /// One file the user changed since is no other card, and a journal of an older version, without the drives in it, goes on.
    #[test]
    fn a_changed_file_or_an_old_journal_does_not_stop_a_job() {
        for old in [false, true] {
            let base = base("drive-same");
            let (src, to, journal) = cut_job(&base, Transfer::Copy);
            for n in if old { 1..=3 } else { 3..=3 } {
                std::fs::write(src.join(format!("{n}.jpg")), [n + 10; 5000]).unwrap();
            }
            if old {
                let l = load(&journal).unwrap();
                let records: Vec<_> = l.records.into_iter().filter(|r| r[0] != "V" && r[0] != "K").collect();
                drop(crate::journal::rewrite(&journal, &records).unwrap());
            }
            assert!(resume(&journal, Arc::new(tracker())).unwrap());
            assert_eq!(std::fs::read(to.join("3.jpg")).unwrap(), [13; 5000], "the file as it is now");
            assert!(!journal.exists());
            let _ = std::fs::remove_dir_all(&base);
        }
    }

    /// The files say more than the volume's number, which decides where they say nothing.
    #[test]
    fn another_drive_is_told_by_its_files_and_then_by_its_number() {
        let base = base("drive-number");
        let number = volume_number(&base);
        assert_ne!(number, 0);
        let mut files = Vec::new();
        for n in 0..3u64 {
            let p = base.join(format!("{n}.jpg"));
            std::fs::write(&p, vec![1; 100]).unwrap();
            let (size, date) = size_and_date(&p).unwrap();
            files.push((p, size, Some(date)));
        }
        let (same, other, unknown) = ([(base.clone(), number)], [(base.clone(), number ^ 1)], [(base.clone(), 0)]);
        assert_eq!(swapped(&same, &files), None);
        assert_eq!(swapped(&other, &files), None, "a virtual drive mounted again");
        assert_eq!(swapped(&other, &[]), Some(base.clone()));
        assert_eq!(swapped(&unknown, &[]), None);
        // FAT keeps even seconds
        files[0].2 = files[0].2.map(|d| d + 2);
        files[1].2 = files[1].2.map(|d| d - 100);
        assert_eq!(swapped(&same, &files), None, "one changed file");
        assert_eq!(swapped(&other, &files[1..2]), Some(base.clone()), "one changed file, and another number");
        assert_eq!(swapped(&other, &files[..2]), Some(base.clone()), "one of two: the number decides");
        files[2].2 = files[2].2.map(|d| d - 100);
        assert_eq!(swapped(&same, &files), Some(base.clone()), "a cloned number");
        assert_eq!(samples((0..100).collect()), [0, 12, 25, 37, 50, 62, 75, 87]);
        assert_eq!((samples(vec![5]), samples(Vec::<i32>::new())), (vec![5], vec![]));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// One file is moved and its source is gone when the copies are checked: not a "failed verification".
    #[test]
    fn a_source_gone_before_the_check_is_not_a_failed_verification() {
        let base = base("drive-gone-check");
        let (src, dst) = (base.join("card").join("a.mov"), base.join("Photos"));
        std::fs::create_dir_all(src.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(&src, b"film").unwrap();
        let t = Arc::new(tracker());
        let (out, jr) = execute(Transfer::Move, std::slice::from_ref(&src), &dst, &t, 1, false);
        std::fs::rename(base.join("card"), base.join("drawer")).unwrap();
        let e = end(Transfer::Move, std::slice::from_ref(&src), &dst, &t, out, jr).expect_err("the originals are still to be removed");
        let d = e.downcast_ref::<Disconnected>().unwrap_or_else(|| panic!("{e:#}"));
        assert_eq!((d.side, &d.at, d.done, d.left), (Side::Source, &base.join("card"), 1, 0));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The drive a move goes to is pulled out before the originals are removed. The job is carried on later and removes them, so Undo must
    /// not take what was copied until then for plain copies.
    #[test]
    fn a_move_that_waits_for_its_drive_leaves_no_plain_copies() {
        let base = base("drive-gone-copies");
        let (src, dst) = (base.join("card").join("a.mov"), base.join("Photos"));
        std::fs::create_dir_all(src.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(&src, b"film").unwrap();
        set_journal_dir(std::env::temp_dir().join("rf-journals-test"));
        let t = Arc::new(tracker());
        let (out, jr) = execute(Transfer::Move, std::slice::from_ref(&src), &dst, &t, 1, false);
        std::fs::rename(&dst, base.join("drawer")).unwrap();
        let e = end(Transfer::Move, std::slice::from_ref(&src), &dst, &t, out, jr).expect_err("the drive is gone");
        let d = e.downcast_ref::<Disconnected>().unwrap_or_else(|| panic!("{e:#}"));
        assert_eq!((d.side, &d.at), (Side::Destination, &dst));
        assert_eq!(*t.results.lock().unwrap(), [(src.clone(), dst.join("a.mov"))], "Undo knows about it");
        assert!(t.copies.lock().unwrap().is_empty(), "but not as a copy");
        std::fs::rename(base.join("drawer"), &dst).unwrap();
        assert!(resume(&d.job.as_ref().expect("a job to carry on").journal, Arc::new(tracker())).unwrap());
        assert!(!src.exists(), "this is why");
        assert_eq!(std::fs::read(dst.join("a.mov")).unwrap(), b"film");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A file that is gone from a folder that is there was removed by someone: the rest goes on.
    #[test]
    fn a_missing_file_is_not_a_missing_drive() {
        let base = base("drive-there");
        let (src, dst) = (base.join("card").join("DCIM"), base.join("Photos"));
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::create_dir_all(base.join("card")).unwrap();
        assert_eq!(went_away(std::slice::from_ref(&src), &dst), None);
        assert_eq!(went_away(&[src.join("x")], &dst), Some((Side::Source, src.clone())));
        assert_eq!(went_away(std::slice::from_ref(&src), &base.join("no/where")), Some((Side::Destination, base.join("no"))));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Between the cut and "Continue" (the question can be put off for days) a file came to the destination by another way: it was
    /// taken for a partial copy and written over.
    #[test]
    fn a_resumed_job_asks_about_a_file_that_came_since() {
        let answers = [(Resolve::Skip, true, None), (Resolve::KeepBoth, true, Some("3 (2).jpg")), (Resolve::Replace, false, Some("3.jpg"))];
        for (kind, (answer, own, copy)) in [Transfer::Move, Transfer::Copy].into_iter().flat_map(|k| answers.clone().map(|a| (k, a))) {
            let b = base("resume-stranger");
            let (src, to, journal) = cut_job(&b, kind);
            std::fs::write(to.join("3.jpg"), b"edited by hand").unwrap();
            // (made a minute after the cut)
            let later = SystemTime::now() + Duration::from_secs(60);
            let times = std::fs::FileTimes::new().set_modified(later);
            let times = std::os::windows::fs::FileTimesExt::set_created(times, later);
            std::fs::File::options().write(true).open(to.join("3.jpg")).unwrap().set_times(times).unwrap();

            // cancelled at the question: nothing changed, and the job is still there
            let mut t = tracker();
            t.ask = Some(Box::new(|_| None));
            assert!(!resume(&journal, Arc::new(t)).unwrap());
            assert!(journal.exists() && src.join("1.jpg").exists());

            let asked = Arc::new(Mutex::new(Vec::new()));
            let (list, reply) = (asked.clone(), answer.clone());
            // (the journal as it is while the job runs, for a second cut)
            let (running, saved, once) = (journal.clone(), b.join("saved"), std::sync::Once::new());
            let keep = saved.clone();
            let mut t = Tracker::new(Box::new(move |_, _, _| once.call_once(|| drop(std::fs::copy(&running, &keep)))), Default::default());
            t.ask = Some(Box::new(move |c| {
                list.lock().unwrap().extend(c.iter().map(|c| c.dst.clone()));
                Some(vec![reply.clone(); c.len()])
            }));
            resume(&journal, Arc::new(t)).unwrap();
            let check = || {
                assert_eq!(std::fs::read(to.join("2.jpg")).unwrap(), [2; 4096]);
                assert_eq!(std::fs::read(to.join("3.jpg")).unwrap() == b"edited by hand", own, "{answer:?}");
                if let Some(name) = copy {
                    assert_eq!(std::fs::read(to.join(name)).unwrap(), [3; 4096], "{answer:?}");
                }
                assert_eq!(std::fs::read_dir(&to).unwrap().count(), if answer == Resolve::KeepBoth { 4 } else { 3 }, "{answer:?}");
                assert!(!journal.exists());
            };
            // only about that one: 2.jpg is this job's own partial copy
            assert_eq!(*asked.lock().unwrap(), [to.join("3.jpg")]);
            check();
            // a file that was not moved keeps its original
            assert_eq!(src.join("3.jpg").exists(), kind == Transfer::Copy || copy.is_none(), "{answer:?}");

            // cut off again a day later, when the file made by hand is older than the last record: the answer holds
            if kind == Transfer::Copy {
                std::fs::rename(&saved, &journal).unwrap();
                std::fs::File::options().write(true).open(&journal).unwrap().set_modified(later + Duration::from_secs(24 * 3600)).unwrap();
                let mut t = tracker();
                t.ask = Some(Box::new(|_| panic!("answered already")));
                resume(&journal, Arc::new(t)).unwrap();
                check();
            }
            let _ = std::fs::remove_dir_all(&b);
        }
    }

    /// A file another program made at the destination while the job ran has a date of the job's time, and can have the source's size
    /// and date too: it is asked about, and is not taken for the job's own half copy.
    #[test]
    fn a_resumed_job_asks_about_a_file_made_while_it_ran() {
        for (kind, same_date) in [(Transfer::Copy, false), (Transfer::Copy, true), (Transfer::Move, false), (Transfer::Move, true)] {
            let b = base("resume-stranger-in-time");
            let (src, to, journal) = cut_job(&b, kind);
            std::fs::write(to.join("3.jpg"), [9; 4096]).unwrap();
            if same_date {
                let date = std::fs::metadata(src.join("3.jpg")).unwrap().modified().unwrap();
                std::fs::File::options().write(true).open(to.join("3.jpg")).unwrap().set_modified(date).unwrap();
            }
            let asked = Arc::new(Mutex::new(Vec::new()));
            let list = asked.clone();
            let mut t = tracker();
            t.ask = Some(Box::new(move |c| {
                list.lock().unwrap().extend(c.iter().map(|c| c.dst.clone()));
                Some(vec![Resolve::Skip; c.len()])
            }));
            resume(&journal, Arc::new(t)).unwrap();
            assert_eq!(*asked.lock().unwrap(), [to.join("3.jpg")], "{same_date}");
            assert_eq!(std::fs::read(to.join("3.jpg")).unwrap(), [9; 4096]);
            assert_eq!(std::fs::read(src.join("3.jpg")).unwrap(), [3; 4096]);
            assert_eq!(std::fs::read(to.join("2.jpg")).unwrap(), [2; 4096]);
            let _ = std::fs::remove_dir_all(&b);
        }
    }

    #[test]
    fn a_half_copy_is_known_by_its_bytes() {
        let b = base("half-copy");
        let (s, d) = (b.join("s"), b.join("d"));
        let whole: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8 + 1).collect();
        std::fs::write(&s, &whole).unwrap();
        let mut half = whole[..9_000].to_vec();
        half.resize(whole.len(), 0);
        let mut changed = whole.clone();
        changed[5_000] ^= 1;
        let longer = [&whole[..], b"x"].concat();
        for (bytes, ours) in [(&whole[..9_000], true), (&half, true), (&whole, true), (&[], true), (&changed, false), (&longer, false)] {
            std::fs::write(&d, bytes).unwrap();
            assert_eq!(super::written_from(&s, &d), ours, "{} bytes", bytes.len());
        }
        assert!(!super::written_from(&s, &b.join("gone")));
        let _ = std::fs::remove_dir_all(&b);
    }

    /// A folder that was to be moved by a rename, and one of its name made at the destination since: neither loses anything.
    #[test]
    fn a_resumed_rename_never_puts_a_folder_over_another() {
        let b = base("resume-folder");
        let (src, dst) = (b.join("card").join("DCIM"), b.join("Photos"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("1.jpg"), b"from the card").unwrap();
        set_journal_dir(std::env::temp_dir().join("rf-journals-test"));
        let p = plan(std::slice::from_ref(&src), &dst, true, &Names::new());
        let jr = journal_start(Transfer::Move, true, Verify::Off, std::slice::from_ref(&src), &dst, &p).expect("journal");
        jr.sync();
        let journal = jr.path.clone();
        drop(jr);
        let to = dst.join("DCIM");
        std::fs::create_dir(&to).unwrap();
        std::fs::write(to.join("1.jpg"), b"made by hand").unwrap();
        // (with the shell its engine merges the two and asks about 1.jpg; without it the user is told that an item is left)
        let r = crate::engine_guard::with_no_shell(|| resume(&journal, Arc::new(tracker())));
        assert!(r.is_err_and(|e| e.is::<crate::engine_guard::PartlyDone>()));
        assert_eq!(std::fs::read(src.join("1.jpg")).unwrap(), b"from the card");
        assert_eq!(std::fs::read(to.join("1.jpg")).unwrap(), b"made by hand");
        let _ = std::fs::remove_dir_all(&b);
    }

    /// Files removed from the source since the cut are named, the rest is copied, and the job is over: it would ask at every start
    /// otherwise. The half copy of one of them stays (it could be the only whole one) and is named too.
    #[test]
    fn a_resumed_job_names_the_files_removed_from_the_source() {
        for kind in [Transfer::Copy, Transfer::Move] {
            let base = base("resume-removed");
            let (src, to, journal) = cut_job(&base, kind);
            std::fs::remove_file(src.join("2.jpg")).unwrap();
            let e = resume(&journal, Arc::new(tracker())).expect_err("one file is missing");
            let gone = ItemsGone { kind, items: vec![src.join("2.jpg")], maybe_cut: vec![to.join("2.jpg")] };
            assert_eq!(e.downcast_ref::<ItemsGone>(), Some(&gone), "{kind:?}: {e:#}");
            assert_eq!(std::fs::read(to.join("3.jpg")).unwrap(), [3; 4096], "the rest is copied");
            assert_eq!(src.join("3.jpg").exists(), kind == Transfer::Copy);
            assert!(!journal.exists(), "{kind:?}: the job is over");
            let _ = std::fs::remove_dir_all(&base);
        }
    }

    /// A move cut off while it deleted its originals: they are gone because their copies were recorded and checked.
    #[test]
    fn a_move_cut_off_after_its_originals_went_is_done() {
        let base = base("resume-moved");
        let (src, dst) = (base.join("DCIM"), base.join("Photos"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("1.jpg"), b"one").unwrap();
        set_journal_dir(std::env::temp_dir().join("rf-journals-test"));
        let p = plan(std::slice::from_ref(&src), &dst, false, &Names::new());
        let jr = journal_start(Transfer::Move, false, Verify::Off, std::slice::from_ref(&src), &dst, &p).expect("journal");
        std::fs::create_dir(dst.join("DCIM")).unwrap();
        std::fs::rename(src.join("1.jpg"), dst.join("DCIM/1.jpg")).unwrap();
        jr.done(0);
        jr.sync();
        std::fs::remove_dir(&src).unwrap();
        let journal = jr.path.clone();
        drop(jr);
        assert!(resume(&journal, Arc::new(tracker())).unwrap());
        assert_eq!(std::fs::read(dst.join("DCIM/1.jpg")).unwrap(), b"one");
        assert!(!journal.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    fn answering(r: Resolve) -> Tracker {
        let mut t = tracker();
        t.ask = Some(Box::new(move |c| Some(vec![r.clone(); c.len()])));
        t
    }

    #[test]
    fn replacing_two_long_names_keeps_their_contents_separate() {
        let root = base("long-replace");
        let (src, dst) = (root.join("from"), root.join("to"));
        std::fs::create_dir(&src).unwrap();
        std::fs::create_dir(&dst).unwrap();
        let names = ["a", "b"].map(|end| format!("{}{end}.txt", "x".repeat(250)));
        let sources = names.each_ref().map(|name| src.join(name));
        for (i, name) in names.iter().enumerate() {
            std::fs::write(&sources[i], [i as u8]).unwrap();
            std::fs::write(dst.join(name), b"old").unwrap();
        }
        let out = copy(&sources, &dst, &answering(Resolve::Replace), 2);
        let contents = names.each_ref().map(|name| std::fs::read(dst.join(name)).unwrap());
        let count = std::fs::read_dir(&dst).unwrap().count();
        std::fs::remove_dir_all(root).unwrap();
        assert!(out.failed.is_empty() && out.whole.is_empty(), "the copy should finish without the shell");
        assert_eq!(contents, [vec![0], vec![1]]);
        assert_eq!(count, 2, "no temporary files left");
    }

    #[test]
    fn copy_as_keeps_the_one_there_and_names_the_arriving_one() {
        let b = base("copyas");
        let (src, dst) = (b.join("src"), b.join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("a.txt"), b"yeni").unwrap();
        std::fs::write(dst.join("a.txt"), b"eski").unwrap();
        std::fs::write(dst.join("taken.txt"), b"var").unwrap();
        let one = || vec![src.join("a.txt")];
        transfer(Transfer::Copy, &one(), &dst, Arc::new(answering(Resolve::As("b.txt".into())))).unwrap();
        assert_eq!(std::fs::read(dst.join("b.txt")).unwrap(), b"yeni");
        assert_eq!(std::fs::read(dst.join("a.txt")).unwrap(), b"eski", "the one there is kept");
        // a name taken meanwhile: numbered from it, never replaced
        transfer(Transfer::Copy, &one(), &dst, Arc::new(answering(Resolve::As("taken.txt".into())))).unwrap();
        assert_eq!(std::fs::read(dst.join("taken.txt")).unwrap(), b"var");
        assert_eq!(std::fs::read(dst.join("taken (2).txt")).unwrap(), b"yeni");
        // not a plain name: it cannot leave the folder; numbered as "keep both"
        transfer(Transfer::Copy, &one(), &dst, Arc::new(answering(Resolve::As(r"..\out.txt".into())))).unwrap();
        assert!(!b.join("out.txt").exists());
        assert_eq!(std::fs::read(dst.join("a (2).txt")).unwrap(), b"yeni");
        let _ = std::fs::remove_dir_all(&b);
    }

    fn base(name: &str) -> PathBuf {
        let b = std::env::temp_dir().join(format!("rf-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&b);
        std::fs::create_dir_all(&b).unwrap();
        // (the temp folder in its long form: a runner's is C:\Users\RUNNER~1, and what the engine reports is long)
        crate::wide::long_names(&[b]).remove(0)
    }

    fn tree(root: &Path) {
        let _ = std::fs::remove_dir_all(root);
        std::fs::create_dir_all(root.join("a/b/c")).unwrap();
        std::fs::create_dir_all(root.join("boş klasör")).unwrap();
        std::fs::write(root.join("kök.txt"), b"merhaba").unwrap();
        std::fs::write(root.join("a/boş.dat"), b"").unwrap();
        let big: Vec<u8> = (0..3_000_000u32).map(|i| (i * 31 % 251) as u8).collect();
        std::fs::write(root.join("a/b/büyük.bin"), &big).unwrap();
        for i in 0..300 {
            std::fs::write(root.join(format!("a/b/c/f{i}.txt")), format!("dosya {i}").repeat(i + 1)).unwrap();
        }
    }

    fn same(a: &Path, b: &Path) {
        let ma = std::fs::metadata(a).unwrap();
        let mb = std::fs::metadata(b).unwrap();
        assert_eq!(ma.is_dir(), mb.is_dir(), "{}", b.display());
        if ma.is_dir() {
            let mut na: Vec<_> = std::fs::read_dir(a).unwrap().map(|e| e.unwrap().file_name()).collect();
            let mut nb: Vec<_> = std::fs::read_dir(b).unwrap().map(|e| e.unwrap().file_name()).collect();
            na.sort();
            nb.sort();
            assert_eq!(na, nb, "{}", b.display());
            for n in na {
                same(&a.join(&n), &b.join(&n));
            }
        } else {
            assert_eq!(std::fs::read(a).unwrap(), std::fs::read(b).unwrap(), "{}", b.display());
            assert_eq!(ma.modified().unwrap(), mb.modified().unwrap(), "{}", b.display());
        }
    }

    fn same_bytes_tree(a: &Path, b: &Path) {
        let mut stack = vec![(a.to_path_buf(), b.to_path_buf())];
        while let Some((x, y)) = stack.pop() {
            for e in std::fs::read_dir(&x).unwrap() {
                let e = e.unwrap();
                let (p, q) = (e.path(), y.join(e.file_name()));
                if p.is_dir() {
                    stack.push((p, q));
                } else {
                    assert_eq!(std::fs::read(&p).unwrap(), std::fs::read(&q).unwrap(), "{}", q.display());
                }
            }
        }
    }

    #[test]
    fn copies_a_tree_exactly() {
        let base = base("fastcopy");
        let (src, dst) = (base.join("kaynak"), base.join("hedef"));
        tree(&src);
        std::fs::create_dir_all(&dst).unwrap();
        let t = tracker();
        let out = copy(&[src.clone(), src.join("kök.txt")], &dst, &t, 8);
        assert!(out.whole.is_empty() && out.failed.is_empty());
        assert_eq!(out.undo.len(), 2);
        same(&src, &dst.join("kaynak"));
        same(&src.join("kök.txt"), &dst.join("kök.txt"));
        // again into the same place, nobody asked: the folder merges, every file gets a twin
        let out = copy(&[src.clone()], &dst, &t, 8);
        assert!(out.whole.is_empty());
        assert!(dst.join("kaynak/kök (2).txt").exists());
        assert!(dst.join("kaynak/a/b/c/f7 (2).txt").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The byte counts the interface turns into a speed: all of them by the end, never more than the total.
    #[test]
    fn the_tracker_ends_with_every_byte_counted() {
        let base = base("fastcopy-bytes");
        let (src, dst) = (base.join("kaynak"), base.join("hedef"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("a.bin"), vec![7u8; 300_000]).unwrap();
        std::fs::write(src.join("b.bin"), vec![9u8; 120_000]).unwrap();
        let t = tracker();
        assert_eq!(t.bytes.get(), (0, 0), "nothing is counted before a report");
        let out = copy(&[src.join("a.bin"), src.join("b.bin")], &dst, &t, 2);
        assert!(out.whole.is_empty() && out.failed.is_empty());
        assert_eq!(t.bytes.get(), (420_000, 420_000));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The whole transfer, not only the copy stage: when our byte counting is over the counter
    /// is cleared so the interface goes on with the units of what follows.
    #[test]
    fn the_byte_count_is_cleared_when_the_copy_stage_is_over() {
        let base = base("fastcopy-bytes-end");
        let (src, dst) = (base.join("kaynak"), base.join("hedef"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("a.bin"), vec![7u8; 200_000]).unwrap();
        let t = Arc::new(tracker());
        let ok = transfer(Transfer::Copy, &[src.join("a.bin")], &dst, t.clone()).unwrap();
        assert!(ok);
        assert!(dst.join("a.bin").exists());
        assert_eq!(t.bytes.get(), (0, 0));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Issue 5266: an item can arrive under another name than its own, by a rename as by a copy; a name that is taken is asked about.
    #[test]
    fn an_item_arrives_under_the_name_asked_for() {
        let b = base("names5266");
        let (src, dst) = (b.join("src"), b.join("dst"));
        std::fs::create_dir_all(src.join("album (2)")).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("album (2)").join("in.txt"), b"in").unwrap();
        let named = |mut t: Tracker, list: &[(&str, &str)]| {
            *t.names.get_mut().unwrap() = list.iter().map(|(from, to)| (src.join(from), OsString::from(to))).collect();
            Arc::new(t)
        };
        for kind in [Transfer::Copy, Transfer::Move] {
            std::fs::write(src.join("photo (2).jpg"), b"mine").unwrap();
            std::fs::write(src.join("other.jpg"), b"other").unwrap();
            let t = named(tracker(), &[("photo (2).jpg", "photo.jpg"), ("album (2)", "album")]);
            let items = [src.join("photo (2).jpg"), src.join("album (2)"), src.join("other.jpg")];
            assert!(transfer(kind, &items, &dst, t.clone()).unwrap());
            assert_eq!(std::fs::read(dst.join("photo.jpg")).unwrap(), b"mine", "{kind:?}");
            assert_eq!(std::fs::read(dst.join("album").join("in.txt")).unwrap(), b"in", "{kind:?}");
            assert!(dst.join("other.jpg").exists() && !dst.join("photo (2).jpg").exists(), "{kind:?}");
            assert!(t.results.lock().unwrap().contains(&(src.join("photo (2).jpg"), dst.join("photo.jpg"))), "{kind:?}");
            assert_eq!(src.join("photo (2).jpg").exists(), kind == Transfer::Copy);
            std::fs::remove_dir_all(&dst).unwrap();
            std::fs::create_dir_all(&dst).unwrap();
        }
        // the name was taken meanwhile: nothing is written over unless the answer says so
        std::fs::write(src.join("photo (2).jpg"), b"mine").unwrap();
        std::fs::write(dst.join("photo.jpg"), b"new").unwrap();
        transfer(Transfer::Move, &[src.join("photo (2).jpg")], &dst, named(answering(Resolve::Skip), &[("photo (2).jpg", "photo.jpg")])).unwrap();
        assert_eq!(std::fs::read(dst.join("photo.jpg")).unwrap(), b"new");
        assert_eq!(std::fs::read(src.join("photo (2).jpg")).unwrap(), b"mine");
        let _ = std::fs::remove_dir_all(&b);
    }

    #[test]
    fn conflicts_replace_skip_keep_both() {
        let base = base("conflicts");
        let (src, dst) = (base.join("kaynak"), base.join("hedef"));
        std::fs::create_dir_all(src.join("alt")).unwrap();
        std::fs::create_dir_all(dst.join("kaynak/alt")).unwrap();
        std::fs::write(src.join("alt/aynı.txt"), b"yeni").unwrap();
        std::fs::write(src.join("alt/yeni.txt"), b"sadece kaynakta").unwrap();
        std::fs::write(dst.join("kaynak/alt/aynı.txt"), b"eski").unwrap();
        std::fs::write(dst.join("kaynak/alt/sadece hedefte.txt"), "kalır".as_bytes()).unwrap();
        let asked = Arc::new(Mutex::new(Vec::new()));
        // skip: the old file stays, the new one arrives, the merge keeps the rest
        let mut t = tracker();
        let a2 = asked.clone();
        t.ask = Some(Box::new(move |c| {
            a2.lock().unwrap().extend(c.iter().map(|c| c.dst.clone()));
            Some(vec![Resolve::Skip; c.len()])
        }));
        transfer(Transfer::Copy, &[src.clone()], &dst, Arc::new(t)).unwrap();
        assert_eq!(*asked.lock().unwrap(), vec![dst.join("kaynak/alt/aynı.txt")], "only the clashing file is asked");
        assert_eq!(std::fs::read(dst.join("kaynak/alt/aynı.txt")).unwrap(), b"eski");
        assert_eq!(std::fs::read(dst.join("kaynak/alt/yeni.txt")).unwrap(), b"sadece kaynakta");
        assert!(dst.join("kaynak/alt/sadece hedefte.txt").exists());
        // keep both
        transfer(Transfer::Copy, &[src.clone()], &dst, Arc::new(answering(Resolve::KeepBoth))).unwrap();
        assert_eq!(std::fs::read(dst.join("kaynak/alt/aynı (2).txt")).unwrap(), b"yeni");
        assert_eq!(std::fs::read(dst.join("kaynak/alt/aynı.txt")).unwrap(), b"eski");
        // replace (a read-only target included), no temporary file left behind
        let target = dst.join("kaynak/alt/aynı.txt");
        let mut perm = std::fs::metadata(&target).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&target, perm).unwrap();
        transfer(Transfer::Copy, &[src.clone()], &dst, Arc::new(answering(Resolve::Replace))).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"yeni");
        let leftovers = std::fs::read_dir(dst.join("kaynak/alt")).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".rfpart")).count();
        assert_eq!(leftovers, 0);
        // cancel at the question: nothing written
        let mut t = tracker();
        t.ask = Some(Box::new(|_| None));
        std::fs::write(src.join("alt/başka.txt"), b"x").unwrap();
        assert!(!transfer(Transfer::Copy, &[src.clone()], &dst, Arc::new(t)).unwrap());
        assert!(!dst.join("kaynak/alt/başka.txt").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_copy_that_does_not_fit_is_asked_about_until_it_does() {
        let asked = Cell::new(0);
        let answer = |r: NoRoom| {
            let asked = &asked;
            move |free| {
                assert_eq!(free, 5);
                asked.set(asked.get() + 1);
                r
            }
        };
        assert!(settle_room(|| None, answer(NoRoom::Cancel)));
        assert_eq!(asked.get(), 0, "it fits: nothing is asked");
        assert!(!settle_room(|| Some(5), answer(NoRoom::Cancel)));
        assert!(settle_room(|| Some(5), answer(NoRoom::Anyway)));
        // room is made after the second question
        asked.set(0);
        assert!(settle_room(|| (asked.get() < 2).then_some(5), answer(NoRoom::Retry)));
        assert_eq!(asked.get(), 2);
    }

    #[test]
    fn replaced_files_make_room_for_the_new_ones() {
        let b = base("room");
        let (src, dst) = (b.join("src"), b.join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        for f in ["a", "b"] {
            std::fs::write(src.join(f), [0; 10]).unwrap();
            std::fs::write(dst.join(f), [0; 7]).unwrap();
        }
        let mut p = plan(&[src.join("a"), src.join("b")], &dst, false, &Names::new());
        p.resolve(&[Resolve::Replace, Resolve::KeepBoth]);
        assert_eq!(p.replaced, 7);
        // (from another disk: on one ReFS disk a copy takes no room)
        let from = [PathBuf::from(r"\\server\share\a")];
        assert_eq!(short_of_room(1, &from, &dst), None);
        assert!(short_of_room(u64::MAX, &from, &dst).is_some());
        let _ = std::fs::remove_dir_all(&b);
    }

    #[test]
    fn keep_both_never_takes_a_planned_name() {
        let base = base("freename");
        let (src, dst) = (base.join("kaynak"), base.join("hedef"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        // "a (2).txt" is copied in this same run; the clashing "a.txt" must become "a (3).txt"
        std::fs::write(src.join("a.txt"), b"yeni a").unwrap();
        std::fs::write(src.join("a (2).txt"), b"kaynaktaki a (2)").unwrap();
        std::fs::write(dst.join("a.txt"), b"eski a").unwrap();
        transfer(Transfer::Copy, &[src.join("a.txt"), src.join("a (2).txt")], &dst, Arc::new(answering(Resolve::KeepBoth))).unwrap();
        assert_eq!(std::fs::read(dst.join("a.txt")).unwrap(), b"eski a");
        assert_eq!(std::fs::read(dst.join("a (2).txt")).unwrap(), b"kaynaktaki a (2)");
        assert_eq!(std::fs::read(dst.join("a (3).txt")).unwrap(), b"yeni a");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn keep_both_continues_counting_and_skips_names_taken_meanwhile() {
        let base = base("keep-count");
        let name = base.join("report.txt");
        let mut p = Plan::default();
        std::fs::write(base.join("report (2).txt"), b"old").unwrap();
        let first = p.free_name(&name, false);
        assert_eq!(first, base.join("report (3).txt"));
        p.taken.insert(key(&first));
        std::fs::remove_file(base.join("report (2).txt")).unwrap();
        std::fs::write(base.join("report (4).txt"), b"new").unwrap();
        p.taken.insert(key(&base.join("REPORT (5).txt")));
        assert_eq!(p.free_name(&name, false), base.join("report (6).txt"));
        assert_eq!(p.free_name(&name, true), base.join("report.txt (2)"));
        assert_eq!(Plan::default().free_name(&name, false), base.join("report (2).txt"));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Issue 9435: the folder was listed to its end before the cancel button was looked at, and the questions came after that.
    #[test]
    fn a_cancelled_copy_stops_listing_and_asks_nothing() {
        let base = base("cancel-plan");
        let (src, dst) = (base.join("a"), base.join("dst"));
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::create_dir_all(dst.join("a")).unwrap();
        for dir in [&src, &dst.join("a")] {
            std::fs::write(dir.join("f.txt"), b"x").unwrap();
        }
        let cancel = Arc::new(AtomicBool::new(true));
        let mut p = Plan { cancel: cancel.clone(), ..Default::default() };
        p.top(&src, &dst, false, None);
        assert!(p.jobs.is_empty() && p.conflicts.is_empty() && p.dirs.is_empty());
        let none = plan_with(std::slice::from_ref(&src), &dst, false, &Names::new(), false, &cancel);
        assert!(none.whole.is_empty());
        cancel.store(false, Ordering::Relaxed);
        assert_eq!(plan_with(&[src], &dst, false, &Names::new(), false, &cancel).conflicts.len(), 1);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_folder_left_to_the_shell_gives_its_number_back() {
        let base = base("keep-number");
        let (src, linked, dst) = (base.join("src/a"), base.join("linked/a"), base.join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&linked).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        crate::junction::point(&linked.join("link"), &src).unwrap();
        let p = plan(&[src.clone(), src.clone(), linked.clone(), src], &dst, false, &Names::new());
        assert_eq!(p.whole, [linked]);
        assert_eq!(p.dirs, [dst.join("a"), dst.join("a (2)"), dst.join("a (3)")]);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Issue 2190: two sources with one name into a folder that already has it. "Replace" to
    /// both must not plan two writes onto one destination (the second would overwrite the first).
    #[test]
    fn two_sources_of_one_name_are_not_planned_onto_one_destination() {
        let base = base("twonames-plan");
        let (a, b, dst) = (base.join("a"), base.join("b"), base.join("hedef"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(a.join("rapor.txt"), b"birinci").unwrap();
        std::fs::write(b.join("rapor.txt"), b"ikinci").unwrap();
        std::fs::write(dst.join("rapor.txt"), b"eski").unwrap();
        let mut p = plan(&[a.join("rapor.txt"), b.join("rapor.txt")], &dst, false, &Names::new());
        let n = p.conflicts.len();
        assert_eq!(n, 2, "both sources clash with the file there");
        p.resolve(&vec![Resolve::Replace; n]);
        let mut dsts: Vec<PathBuf> = p.jobs.iter().map(|j| j.dst.clone()).collect();
        dsts.sort();
        dsts.dedup();
        assert_eq!(dsts.len(), 2, "one destination per source: {:?}", p.jobs.iter().map(|j| &j.dst).collect::<Vec<_>>());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Issue 2190: on a move, "Replace" twice used to leave one file and delete both sources.
    #[test]
    fn a_move_replacing_two_sources_of_one_name_keeps_both() {
        let base = base("twonames-move");
        let (a, b, dst) = (base.join("a"), base.join("b"), base.join("hedef"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        let (x, y) = (a.join("rapor.txt"), b.join("rapor.txt"));
        std::fs::write(&x, b"birinci").unwrap();
        std::fs::write(&y, b"ikinci").unwrap();
        std::fs::write(dst.join("rapor.txt"), b"eski").unwrap();
        assert!(transfer(Transfer::Move, &[x.clone(), y.clone()], &dst, Arc::new(answering(Resolve::Replace))).unwrap());
        assert!(!x.exists() && !y.exists(), "both sources moved");
        assert_eq!(std::fs::read(dst.join("rapor.txt")).unwrap(), b"birinci");
        assert_eq!(std::fs::read(dst.join("rapor (2).txt")).unwrap(), b"ikinci");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn moves_on_one_volume_rename_and_merge() {
        let base = base("rename");
        let (src, dst) = (base.join("kaynak"), base.join("hedef"));
        tree(&src);
        std::fs::create_dir_all(dst.join("kaynak/a")).unwrap();
        std::fs::write(dst.join("kaynak/kök.txt"), b"eski").unwrap();
        std::fs::write(dst.join("kaynak/a/hedefte.txt"), "kalır".as_bytes()).unwrap();
        let t = Arc::new(answering(Resolve::Skip));
        assert!(transfer(Transfer::Move, &[src.clone()], &dst, t.clone()).unwrap());
        // merged: the clash skipped (stays in the source), the rest moved
        assert_eq!(std::fs::read(dst.join("kaynak/kök.txt")).unwrap(), b"eski");
        assert_eq!(std::fs::read(src.join("kök.txt")).unwrap(), b"merhaba");
        assert!(dst.join("kaynak/a/b/c/f299.txt").exists());
        assert!(dst.join("kaynak/a/hedefte.txt").exists());
        assert!(!src.join("a").exists(), "emptied folders go");
        assert!(src.exists(), "the source keeps the skipped file");
        // undo pairs name what was moved, never the merged folder itself
        let res = t.results.lock().unwrap().clone();
        assert!(!res.iter().any(|(_, d)| *d == dst.join("kaynak")), "{res:?}");
        // a plain rename of a whole folder
        let lone = base.join("tek");
        std::fs::create_dir_all(lone.join("iç")).unwrap();
        assert!(transfer(Transfer::Move, &[lone.clone()], &dst, Arc::new(tracker())).unwrap());
        assert!(!lone.exists() && dst.join("tek/iç").is_dir());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Issue 4924: the shell's drag object names an item past 260 characters in its short form (`AAAAAA~1`), and the item arrived
    /// under that name.
    #[test]
    fn an_item_named_in_its_short_form_keeps_its_own_name() {
        let base = base("short-name");
        let (from, dst) = (base.join("a folder with a long name"), base.join("hedef"));
        std::fs::create_dir_all(&dst).unwrap();
        for (kind, name) in [(Transfer::Move, "a moved folder - Copy (6)"), (Transfer::Copy, "a copied folder - Copy (7)")] {
            let src = from.join(name);
            std::fs::create_dir_all(src.join("inner")).unwrap();
            let w = long_path(&src);
            let mut buf = vec![0u16; 1024];
            let n = unsafe { windows::Win32::Storage::FileSystem::GetShortPathNameW(PCWSTR(w.as_ptr()), Some(&mut buf)) } as usize;
            let short = PathBuf::from(String::from_utf16_lossy(&buf[..n]).trim_start_matches(r"\\?\"));
            if short.file_name() == src.file_name() {
                continue; // a drive with short names turned off
            }
            let t = Arc::new(tracker());
            assert!(transfer(kind, &[short.clone()], &dst, t.clone()).unwrap());
            let names: Vec<_> = std::fs::read_dir(&dst).unwrap().flatten().map(|e| e.file_name()).collect();
            assert!(names.iter().any(|n| n == name), "{short:?} arrived as {names:?}");
            assert!(dst.join(name).join("inner").is_dir());
            assert_eq!(src.exists(), kind == Transfer::Copy);
            assert_eq!(*t.results.lock().unwrap(), [(short.with_file_name(name), dst.join(name))], "undo knows the real name");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn undo_moves_back_into_a_folder_the_merge_removed() {
        // issue 1632: a merge move deletes the emptied source folder; Undo then moves the files back into a folder that is gone
        let base = base("undo-merge");
        let (gone, dst) = (base.join("kaynak").join("Fotoğraflar"), base.join("hedef"));
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(dst.join("resim.jpg"), b"jpg").unwrap();
        assert!(transfer(Transfer::Move, &[dst.join("resim.jpg")], &gone, Arc::new(tracker())).unwrap());
        assert_eq!(std::fs::read(gone.join("resim.jpg")).unwrap(), b"jpg");
        assert!(!dst.join("resim.jpg").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn only_a_folder_on_a_drive_is_made_again() {
        for shell in [r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\x", r"\\?\usb#vid_04e8\x", r"C:x", "x"] {
            assert!(!on_a_drive(Path::new(shell)), "{shell}");
        }
        assert!(on_a_drive(Path::new(r"\\nas\photos\x")));
        let base = base("made-again");
        let gone = base.join("one").join("two");
        make_again(&gone);
        assert!(gone.is_dir());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn move_deletes_sources_only_after_everything_arrived() {
        let base = base("fastmove");
        let (src, keep, dst) = (base.join("kaynak"), base.join("kopya-referans"), base.join("hedef"));
        tree(&src);
        tree(&keep);
        std::fs::create_dir_all(&dst).unwrap();
        let lone = base.join("tek dosya.txt");
        std::fs::write(&lone, b"tek").unwrap();
        // the cross-volume path, exercised on one volume
        let t = Arc::new(tracker());
        let (out, jr) = execute(Transfer::Move, &[src.clone(), lone.clone()], &dst, &t, 8, false);
        assert!(finish(Transfer::Move, &[src.clone(), lone.clone()], &dst, &t, out).unwrap());
        if let Some(j) = jr {
            j.close();
        }
        assert!(!src.exists() && !lone.exists(), "sources removed");
        same_bytes_tree(&keep, &dst.join("kaynak"));
        assert_eq!(std::fs::read(dst.join("tek dosya.txt")).unwrap(), b"tek");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Sets the created date of a file or a folder, a read-only one too.
    fn set_created(p: &Path, at: SystemTime) {
        use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
        let f = std::fs::OpenOptions::new().access_mode(0x100).custom_flags(0x0200_0000).open(p).unwrap();
        f.set_times(std::fs::FileTimes::new().set_created(at)).unwrap();
    }

    fn created(p: &Path) -> SystemTime {
        std::fs::metadata(p).unwrap().created().unwrap()
    }

    /// Issue 8423: a folder with a junction to a folder beside it went to the shell's engine, which never came back from it.
    #[test]
    fn a_move_to_another_drive_makes_the_junctions_inside_again() {
        let base = base("move-junction");
        let (from, to, away) = (base.join("from"), base.join("to"), base.join("away"));
        std::fs::create_dir_all(&away).unwrap();
        std::fs::write(away.join("far.txt"), "far").unwrap();
        // once into nothing, once merged into a folder of the same name
        for merged in [false, true] {
            for d in ["pkg/data/a", "pkg/rel/links"] {
                std::fs::create_dir_all(from.join(d)).unwrap();
            }
            std::fs::write(from.join("pkg/data/a/file.txt"), "hello").unwrap();
            let _ = std::fs::remove_dir_all(&to);
            std::fs::create_dir_all(if merged { to.join("pkg/data/a") } else { to.clone() }).unwrap();
            let link = |name: &str, target: &Path| crate::junction::point(&from.join("pkg/rel/links").join(name), target).unwrap();
            link("a", &from.join("pkg").join("data").join("a"));
            link("root", &from.join("pkg"));
            link("far", &away);
            // the cross-volume path, exercised on one volume
            let (t, sources) = (Arc::new(tracker()), [from.join("pkg")]);
            let (out, jr) = execute(Transfer::Move, &sources, &to, &t, 2, false);
            assert!(out.whole.is_empty(), "nothing is left to the shell");
            assert!(finish(Transfer::Move, &sources, &to, &t, out).unwrap());
            if let Some(j) = jr {
                j.close();
            }
            let at = to.join("pkg").join("rel").join("links");
            assert_eq!(crate::junction::target(&at.join("a")), Some(to.join("pkg").join("data").join("a")), "merged: {merged}");
            assert_eq!(crate::junction::target(&at.join("root")), Some(to.join("pkg")), "merged: {merged}");
            assert_eq!(crate::junction::target(&at.join("far")), Some(away.clone()));
            assert_eq!(std::fs::read_to_string(at.join("a").join("file.txt")).unwrap(), "hello");
            assert!(!from.join("pkg").exists(), "the original is gone, its junctions too");
            assert_eq!(std::fs::read_to_string(away.join("far.txt")).unwrap(), "far", "what a junction leads to is never touched");
        }
        // a copy still goes to the shell, and so does a name that is taken
        std::fs::create_dir_all(from.join("pkg")).unwrap();
        crate::junction::point(&from.join("pkg").join("far"), &away).unwrap();
        assert_eq!(copy(&[from.join("pkg")], &base.join("to2"), &tracker(), 1).whole, [from.join("pkg")]);
        std::fs::create_dir_all(to.join("pkg").join("far")).unwrap();
        assert_eq!(plan_with(&[from.join("pkg")], &to, false, &Names::new(), true, &Default::default()).whole, [from.join("pkg")]);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// To another drive a move copies and deletes. The copies got the date of the move as their created date, and the real one was
    /// gone with the originals. Explorer keeps it.
    #[test]
    fn a_move_to_another_drive_keeps_the_created_dates() {
        let base = base("move-created");
        let (from, to) = (base.join("from"), base.join("to"));
        for d in ["Photos/2014", "Photos/empty", "Photos/locked"] {
            std::fs::create_dir_all(from.join(d)).unwrap();
        }
        std::fs::create_dir_all(&to).unwrap();
        for f in ["lone.txt", "Photos/a.jpg", "Photos/2014/b.jpg", "Photos/2014/read-only.jpg", "Photos/2014/nothing.txt"] {
            std::fs::write(from.join(f), if f.ends_with("nothing.txt") { "" } else { f }).unwrap();
        }
        // (one that is held while it is copied, see `HOLD_MIN`)
        std::fs::write(from.join("Photos/film.mp4"), vec![7u8; 3 << 20]).unwrap();
        let items = [
            "lone.txt", "Photos/a.jpg", "Photos/film.mp4", "Photos/2014/b.jpg", "Photos/2014/read-only.jpg", "Photos/2014/nothing.txt", "Photos/2014",
            "Photos/empty", "Photos/locked", "Photos",
        ];
        for p in ["Photos/2014/read-only.jpg", "Photos/locked"] {
            let mut rights = std::fs::metadata(from.join(p)).unwrap().permissions();
            rights.set_readonly(true);
            std::fs::set_permissions(from.join(p), rights).unwrap();
        }
        // (a date of its own for each: 2014, a day apart)
        let day = |i: usize| SystemTime::UNIX_EPOCH + Duration::from_secs(1_400_000_000 + i as u64 * 86_400);
        for (i, p) in items.iter().enumerate() {
            set_created(&from.join(p), day(i));
        }
        let go = |kind, from: &Path, to: &Path| {
            // the cross-volume path, exercised on one volume
            let (t, sources) = (Arc::new(tracker()), [from.join("Photos"), from.join("lone.txt")]);
            let (out, jr) = execute(kind, &sources, to, &t, 4, false);
            assert!(finish(kind, &sources, to, &t, out).unwrap());
            if let Some(j) = jr {
                j.close();
            }
        };
        let wrong = |root: &Path| items.iter().enumerate().filter(|(i, p)| created(&root.join(p)) != day(*i)).map(|x| *x.1).collect::<Vec<_>>();
        // a copy is a new file, as in Explorer
        let copy = base.join("copy");
        std::fs::create_dir(&copy).unwrap();
        go(Transfer::Copy, &from, &copy);
        assert_eq!(wrong(&copy), items);
        go(Transfer::Move, &from, &to);
        assert!(!from.join("Photos").exists() && !from.join("lone.txt").exists());
        assert_eq!(wrong(&to), [""; 0], "these lost their created date");
        assert!(std::fs::metadata(to.join("Photos/2014/read-only.jpg")).unwrap().permissions().readonly());
        // and back, as Undo does it
        go(Transfer::Move, &to, &from);
        assert_eq!(wrong(&from), [""; 0], "these lost it on the way back");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The same for a move that was cut off and carried on later: for the file copied before the cut too.
    #[test]
    fn a_resumed_move_keeps_the_created_dates() {
        let base = base("resume-created");
        let (src, to, journal) = cut_job(&base, Transfer::Move);
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_400_000_000);
        let names = ["1.jpg", "2.jpg", "3.jpg", ""];
        for n in names {
            set_created(&src.join(n), old);
        }
        assert!(resume(&journal, Arc::new(tracker())).unwrap());
        assert!(!src.exists());
        let wrong: Vec<&str> = names.into_iter().filter(|n| created(&to.join(n)) != old).collect();
        assert_eq!(wrong, [""; 0], "these lost their created date");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A copy of `Studio Inc.` had the content of `Studio Inc`, and a move to another drive took `Studio Inc` away.
    #[test]
    fn a_name_with_a_dot_or_a_space_at_its_end_is_copied_and_moved_and_not_the_one_beside_it() {
        use crate::wide::twins::{Twins, content, verbatim};
        // (a move within a drive renames; to another drive it copies and deletes, exercised on one)
        for (kind, rename) in [(Transfer::Copy, false), (Transfer::Move, true), (Transfer::Move, false)] {
            Twins::each(&format!("{kind:?}-{rename}"), |t| {
                let (to, sources) = (t.dir.join("to"), [t.picked.clone()]);
                // (one that waits there under the plain name is no clash, and is not written over)
                std::fs::write(to.join("Studio Inc"), "there before").unwrap();
                let tr = Arc::new(tracker());
                let (out, jr) = execute(kind, &sources, &to, &tr, 2, rename);
                assert!(finish(kind, &sources, &to, &tr, out).unwrap());
                if let Some(j) = jr {
                    j.close();
                }
                let made = to.join(t.picked.file_name().unwrap());
                assert_eq!(content(&made), "picked");
                assert_eq!(content(&to.join("Studio Inc")), "there before");
                assert_eq!(content(&t.picked), if kind == Transfer::Copy { "picked" } else { "" });
                assert_eq!(*tr.results.lock().unwrap(), [(t.picked.clone(), made)], "Ctrl+Z gets the plain paths");
            });
        }
        // the same two inside a folder that goes to another drive
        Twins::each("move-in", |t| {
            let (from, to) = (t.dir.join("Clients"), t.dir.join("to"));
            std::fs::create_dir(&from).unwrap();
            for p in [&t.picked, &t.beside] {
                crate::fileops::rename_no_replace(p, &from.join(p.file_name().unwrap())).unwrap();
            }
            let (tr, sources) = (Arc::new(tracker()), [from.clone()]);
            let (out, jr) = execute(Transfer::Move, &sources, &to, &tr, 2, false);
            assert!(finish(Transfer::Move, &sources, &to, &tr, out).unwrap());
            if let Some(j) = jr {
                j.close();
            }
            assert!(!verbatim(&from).exists());
            for (p, text) in [(&t.picked, "picked"), (&t.beside, "beside")] {
                assert_eq!(content(&to.join("Clients").join(p.file_name().unwrap())), text);
                crate::fileops::rename_no_replace(&to.join("Clients").join(p.file_name().unwrap()), p).unwrap();
            }
        });
    }

    #[test]
    fn moves_allow_for_ten_milliseconds_of_rounding_only_on_exfat() {
        let base = base("move-rounded");
        let (src, dst) = (base.join("source"), base.join("copy"));
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let write = |path: &Path, bytes: &[u8], ms| {
            std::fs::write(path, bytes).unwrap();
            std::fs::File::options().write(true).open(path).unwrap().set_modified(time + Duration::from_millis(ms)).unwrap();
        };
        write(&dst, b"old!", 0);
        write(&src, b"old!", 0);
        assert!(same_meta_on(Transfer::Move, &src, &dst, || panic!("Equal dates need no volume check")));
        for ms in [1, 10] {
            write(&src, b"new!", ms);
            assert!(!same_meta_on(Transfer::Move, &src, &dst, || false));
            assert!(!same_meta_on(Transfer::Move, &dst, &src, || false));
            assert!(same_meta_on(Transfer::Copy, &src, &dst, || panic!("A copy needs no volume check")));
            write(&src, b"old!", ms);
            assert!(same_meta_on(Transfer::Move, &src, &dst, || true));
        }
        write(&src, b"old!", 11);
        assert!(!same_meta_on(Transfer::Move, &src, &dst, || panic!("An 11 ms difference always needs a comparison")));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_move_keeps_a_file_edited_one_second_after_it_was_copied() {
        let base = base("move-close-dates");
        for mode in [Verify::Off, Verify::Quick, Verify::Full] {
            let dir = base.join(format!("{mode:?}"));
            std::fs::create_dir(&dir).unwrap();
            let sources = ["source.txt", "copy.txt", "rounded.txt"].map(|name| base.join(name));
            for path in &sources {
                std::fs::write(path, b"old!").unwrap();
            }
            let t = Arc::new(tracker());
            t.set_verify(mode);
            let (out, jr) = execute(Transfer::Move, &sources, &dir, &t, 1, false);
            // Two same-size edits while other files are being moved. The third copy only has a rounded date.
            let save_later = |path: &Path, bytes: &[u8]| {
                let time = std::fs::metadata(path).unwrap().modified().unwrap();
                std::fs::write(path, bytes).unwrap();
                std::fs::File::options().write(true).open(path).unwrap().set_modified(time + Duration::from_secs(1)).unwrap();
            };
            save_later(&sources[0], b"new!");
            save_later(&dir.join("copy.txt"), b"new!");
            save_later(&dir.join("rounded.txt"), b"old!");
            assert!(same_meta(Transfer::Copy, &sources[2], &dir.join("rounded.txt")));
            assert!(!same_meta(Transfer::Move, &sources[2], &dir.join("rounded.txt")));
            let result = finish(Transfer::Move, &sources, &dir, &t, out);
            if let Some(j) = jr { j.close(); }
            assert!(sources[0].exists() && sources[1].exists(), "{mode:?}: {result:?}");
            let err = result.unwrap_err().to_string();
            assert!(err.contains("source.txt") && err.contains("copy.txt"));
            assert_eq!(std::fs::read(&sources[0]).unwrap(), b"new!");
            assert_eq!(std::fs::read(dir.join("source.txt")).unwrap(), b"old!");
            assert_eq!(std::fs::read(&sources[1]).unwrap(), b"old!");
            assert_eq!(std::fs::read(dir.join("copy.txt")).unwrap(), b"new!");
            assert!(!sources[2].exists());
            assert_eq!(std::fs::read(dir.join("rounded.txt")).unwrap(), b"old!");
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn pausing_a_move_at_verification_keeps_the_original_until_resume() {
        use std::sync::mpsc;
        let base = base("move-pause-check");
        for cancel in [false, true] {
            let (src, dst) = (base.join(format!("file-{cancel}")), base.join(format!("to-{cancel}")));
            std::fs::create_dir(&dst).unwrap();
            std::fs::write(&src, b"original").unwrap();
            let (tx, rx) = mpsc::channel();
            let pause = Arc::new(AtomicBool::new(false));
            let p = pause.clone();
            let mut t = Tracker::new(Box::new(move |_, _, name| {
                if name.as_deref() == Some(VERIFYING) {
                    p.store(true, Ordering::Relaxed);
                    tx.send(()).unwrap();
                }
            }), Arc::new(AtomicBool::new(false)));
            t.paused = pause;
            t.set_verify(Verify::Full);
            let t = Arc::new(t);
            let (worker, sources, to) = (t.clone(), [src.clone()], dst.clone());
            let work = std::thread::spawn(move || {
                // The cross-volume path on one disk.
                let (out, jr) = execute(Transfer::Move, &sources, &to, &worker, 1, false);
                let result = finish(Transfer::Move, &sources, &to, &worker, out);
                if let Some(j) = jr { j.close(); }
                result.unwrap()
            });
            rx.recv_timeout(Duration::from_secs(10)).unwrap();
            std::thread::sleep(Duration::from_millis(200));
            assert!(!work.is_finished());
            assert_eq!(std::fs::read(&src).unwrap(), b"original");
            if cancel {
                t.cancel.store(true, Ordering::Relaxed);
            } else {
                t.paused.store(false, Ordering::Relaxed);
            }
            assert_eq!(work.join().unwrap(), !cancel);
            assert_eq!(src.exists(), cancel);
            assert_eq!(std::fs::read(dst.join(src.file_name().unwrap())).unwrap(), b"original");
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn verify_catches_a_changed_copy() {
        let base = base("verify");
        let (src, dst) = (base.join("kaynak"), base.join("hedef"));
        tree(&src);
        std::fs::create_dir_all(&dst).unwrap();
        let t = tracker();
        t.set_verify(Verify::Full);
        assert!(transfer(Transfer::Copy, &[src.clone()], &dst, Arc::new(t)).unwrap(), "a clean copy verifies");
        let pairs = vec![(src.join("a/b/büyük.bin"), dst.join("kaynak/a/b/büyük.bin"))];
        assert!(check(Transfer::Copy, &pairs, Verify::Full, &tracker(), &mut Checked::new()).is_empty());
        // flip one byte in the middle, keep size and time
        let f = dst.join("kaynak/a/b/büyük.bin");
        let time = std::fs::metadata(&f).unwrap().modified().unwrap();
        let mut bytes = std::fs::read(&f).unwrap();
        bytes[1_500_000] ^= 0xFF;
        std::fs::write(&f, &bytes).unwrap();
        std::fs::File::options().write(true).open(&f).unwrap().set_modified(time).unwrap();
        assert!(check(Transfer::Copy, &pairs, Verify::Quick, &tracker(), &mut Checked::new()).is_empty(), "size and time still match");
        assert_eq!(check(Transfer::Copy, &pairs, Verify::Full, &tracker(), &mut Checked::new()), vec![src.join("a/b/büyük.bin")]);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A cloud drive can give the copy a date of its own (Discord: a file cut to a pCloud drive stayed where it was). Then the bytes
    /// decide: an equal copy lets a move delete the source, a changed one does not.
    #[test]
    fn a_copy_with_another_date_is_compared_byte_by_byte() {
        let base = base("otherdate");
        let (src, dst) = (base.join("a.bin"), base.join("b.bin"));
        let bytes: Vec<u8> = (0..1_500_001u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&src, &bytes).unwrap();
        std::fs::write(&dst, &bytes).unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(86_400);
        std::fs::File::options().write(true).open(&src).unwrap().set_modified(old).unwrap();
        let pairs = vec![(src.clone(), dst.clone())];
        for mode in [Verify::Quick, Verify::Full] {
            assert!(check(Transfer::Copy, &pairs, mode, &tracker(), &mut Checked::new()).is_empty(), "the same bytes, only the date differs");
        }
        let mut other = bytes.clone();
        other[700_000] ^= 1;
        std::fs::write(&dst, &other).unwrap();
        for mode in [Verify::Quick, Verify::Full] {
            assert_eq!(check(Transfer::Copy, &pairs, mode, &tracker(), &mut Checked::new()), vec![src.clone()], "one byte differs");
        }
        std::fs::write(&dst, &bytes[..1_000_000]).unwrap();
        assert_eq!(check(Transfer::Copy, &pairs, Verify::Quick, &tracker(), &mut Checked::new()), vec![src.clone()], "cut short");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn pause_holds_and_speed_limit_slows() {
        let base = base("pause");
        let src = base.join("kaynak");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(base.join("hedef")).unwrap();
        std::fs::write(src.join("2mb.bin"), vec![1u8; 2 << 20]).unwrap();
        // 4 MB/s limit: 2 MB take ~0.5 s
        let t = tracker();
        t.limit.store(4 << 20, Ordering::Relaxed);
        let start = Instant::now();
        copy(&[src.join("2mb.bin")], &base.join("hedef"), &t, 2);
        assert!(start.elapsed() >= Duration::from_millis(350), "{:?}", start.elapsed());
        // paused: nothing happens until resumed
        let t = Arc::new(tracker());
        t.paused.store(true, Ordering::Relaxed);
        let t2 = t.clone();
        let (s2, d2) = (src.clone(), base.join("hedef2"));
        std::fs::create_dir_all(&d2).unwrap();
        let h = std::thread::spawn(move || copy(&[s2.join("2mb.bin")], &d2, &t2, 2).undo.len());
        std::thread::sleep(Duration::from_millis(400));
        assert!(!base.join("hedef2/2mb.bin").exists(), "nothing copied while paused");
        t.paused.store(false, Ordering::Relaxed);
        assert_eq!(h.join().unwrap(), 1);
        assert!(base.join("hedef2/2mb.bin").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn order_spreads_small_files_over_folders() {
        let j = |d: &str, f: &str, size: u64| Job { src: PathBuf::from(format!("s/{d}/{f}")), dst: PathBuf::from(format!("d/{d}/{f}")), size, op: Op::Copy, replace: false, resume: false };
        let jobs = vec![j("a", "1", 10), j("a", "2", 10), j("a", "3", 10), j("b", "1", 10), j("b", "2", 10), j("c", "big", 100 << 20)];
        let order: Vec<String> = order(jobs).iter().map(|j| j.dst.to_string_lossy().replace('\\', "/")).collect();
        assert_eq!(order, ["d/c/big", "d/a/1", "d/b/1", "d/a/2", "d/b/2", "d/a/3"]);
    }

    #[test]
    fn order_keeps_the_spread_when_one_folder_holds_most_small_files() {
        let j = |d: &str, f: &str, size: u64| Job { src: PathBuf::from(format!("s/{d}/{f}")), dst: PathBuf::from(format!("d/{d}/{f}")), size, op: Op::Copy, replace: false, resume: false };
        let mut jobs: Vec<Job> = (1..=5).map(|n| j("a", &n.to_string(), 10)).collect();
        for d in ["b", "c", "d", "e", "f", "g", "h", "i"] {
            jobs.push(j(d, "1", 10));
        }
        let order: Vec<String> = order(jobs).iter().map(|j| j.dst.to_string_lossy().replace('\\', "/")).collect();
        assert_eq!(order, ["d/a/1", "d/b/1", "d/c/1", "d/d/1", "d/e/1", "d/f/1", "d/g/1", "d/h/1", "d/i/1", "d/a/2", "d/a/3", "d/a/4", "d/a/5"]);
    }

    #[test]
    fn inside_is_case_insensitive() {
        assert!(inside(Path::new(r"c:\a\alt"), Path::new(r"C:\A")));
        assert!(inside(Path::new(r"C:\A"), Path::new(r"c:/a/")));
        assert!(!inside(Path::new(r"C:\ab"), Path::new(r"C:\a")));
    }

    /// A folder of this drive that is a junction to another drive is on that drive: nothing can be renamed into it.
    #[test]
    fn a_junction_to_another_drive_is_not_this_volume() {
        let b = base("fastjunction");
        let (from, near) = (b.join("from"), b.join("near"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&near).unwrap();
        let link = |name: &str, to: &Path| {
            let at = b.join(name);
            std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&at).arg(to).output().is_ok_and(|o| o.status.success()).then_some(at)
        };
        let item = from.join("a.txt");
        if let Some(at) = link("same", &near) {
            assert!(same_volume(&from, &at), "a junction within the drive");
            std::fs::remove_dir(&at).unwrap();
        }
        // (nothing is written to the other drive; a PC with one drive has only the part above)
        let own = volume_serial(&b);
        let far = ('C'..='Z').map(|l| PathBuf::from(format!("{l}:\\"))).find(|d| volume_serial(d).is_some_and(|s| Some(s) != own));
        if let Some(at) = far.and_then(|far| link("other", &far)) {
            assert!(!same_volume(&from, &at));
            assert!(!same_volume(&at, &from), "and back, as Undo does");
            assert_eq!(by_volume(&[item.clone()], &at), (vec![], vec![item.clone()]));
            // the junction itself lies in this drive's folder: it is renamed
            assert_eq!(by_volume(&[at.clone()], &from), (vec![at.clone()], vec![]));
            std::fs::remove_dir(&at).unwrap();
        }
        assert_eq!(by_volume(&[item.clone()], &near), (vec![item], vec![]));
        let _ = std::fs::remove_dir_all(&b);
    }

    #[test]
    fn volumes_and_self_nesting() {
        assert!(same_volume(Path::new(r"C:\a"), Path::new(r"c:\b\c")));
        assert!(!same_volume(Path::new(r"C:\a"), Path::new(r"D:\a")));
        assert!(same_volume(Path::new(r"\\nas\paylaşım\a"), Path::new(r"\\NAS\paylaşım\b")));
        assert!(!same_volume(Path::new(r"\\nas\a\x"), Path::new(r"\\nas\b\x")));
        // a folder into its own subfolder is left to the shell (which refuses it)
        let base = base("fastnest");
        std::fs::create_dir_all(base.join("a/alt")).unwrap();
        let t = tracker();
        let out = copy(&[base.join("a")], &base.join("a/alt"), &t, 2);
        assert!(out.undo.is_empty() && out.whole == vec![base.join("a")]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn stopping_at_the_question_keeps_a_folder_from_being_created() {
        let base = base("stop-before-keep");
        let (src, dst) = (base.join("items"), base.join("to"));
        std::fs::create_dir_all(src.join("empty")).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(dst.join("items"), b"old").unwrap();
        let mut t = tracker();
        let cancel = t.cancel.clone();
        t.ask = Some(Box::new(move |_| {
            cancel.store(true, Ordering::Relaxed);
            Some(vec![Resolve::KeepBoth])
        }));
        let out = copy(&[src.clone()], &dst, &t, 1);
        assert!(out.cancelled && out.undo.is_empty() && out.whole.is_empty());
        assert!(!dst.join("items (2)").exists());
        assert_eq!(std::fs::read(dst.join("items")).unwrap(), b"old");
        assert!(src.join("empty").is_dir());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn cancel_stops_without_partial_files() {
        let base = base("fastcopy-c");
        let (src, dst) = (base.join("kaynak"), base.join("hedef"));
        tree(&src);
        std::fs::create_dir_all(&dst).unwrap();
        let t = tracker();
        t.cancel.store(true, Ordering::Relaxed);
        let _ = copy(&[src.clone()], &dst, &t, 4);
        // whatever exists is complete: no file differs from its source
        let mut stack = vec![dst.join("kaynak")];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    let rel = p.strip_prefix(dst.join("kaynak")).unwrap();
                    assert_eq!(std::fs::read(&p).unwrap(), std::fs::read(src.join(rel)).unwrap());
                }
            }
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// "Keep both" for a folder that can no longer be read (its share went away while the question was open): the shell gets it, where it
    /// was left out before and the copy called complete. It is in a merged folder here, so its place is not the destination itself.
    #[test]
    fn a_folder_kept_beside_that_cannot_be_listed_goes_to_the_shell_whole() {
        let base = base("keep-both-gone");
        let (pack, dst) = (base.join("src").join("Pack"), base.join("dst"));
        let (src, merged) = (pack.join("sub"), dst.join("Pack"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&merged).unwrap();
        std::fs::write(merged.join("sub"), b"a file of that name").unwrap();
        let mut p = plan(std::slice::from_ref(&pack), &dst, false, &Names::new());
        assert_eq!(p.conflicts.len(), 1);
        std::fs::remove_dir_all(&src).unwrap();
        p.resolve(&[Resolve::KeepBoth]);
        assert_eq!(p.apart, [DirFallback { src, parent: merged.clone(), dst: merged.join("sub (2)") }]);
        assert!(p.whole.is_empty() && p.jobs.is_empty() && p.dirs.is_empty() && p.new_dirs.is_empty() && p.undo.is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A job cut off before the shell got such a folder still hands it over when it is resumed, into its own place and under its new name.
    #[test]
    fn a_resumed_job_still_hands_over_a_folder_kept_beside() {
        if crate::engine_guard::not_run_without_shell("fastcopy::tests::a_resumed_job_still_hands_over_a_folder_kept_beside") {
            return;
        }
        for kind in [Transfer::Copy, Transfer::Move] {
            let base = base("keep-both-resumed");
            let (pack, dst) = (base.join("src").join("Pack"), base.join("dst"));
            let (sub, merged) = (pack.join("sub"), dst.join("Pack"));
            std::fs::create_dir_all(sub.join("empty")).unwrap();
            std::fs::create_dir_all(&merged).unwrap();
            std::fs::write(sub.join("f.txt"), b"data").unwrap();
            std::fs::write(merged.join("sub"), b"a file of that name").unwrap();
            set_journal_dir(std::env::temp_dir().join("rf-journals-test"));
            let p = Plan { apart: vec![DirFallback { src: sub.clone(), parent: merged.clone(), dst: merged.join("sub (2)") }], ..Default::default() };
            let jr = journal_start(kind, false, Verify::Off, std::slice::from_ref(&pack), &dst, &p).expect("journal");
            let journal = jr.path.clone();
            drop(jr);
            assert!(resume(&journal, Arc::new(tracker())).unwrap());
            assert_eq!(std::fs::read(merged.join("sub (2)/f.txt")).unwrap(), b"data");
            assert!(merged.join("sub (2)/empty").is_dir());
            assert_eq!(std::fs::read(merged.join("sub")).unwrap(), b"a file of that name");
            assert_eq!(sub.exists(), kind == Transfer::Copy);
            let _ = std::fs::remove_dir_all(&base);
        }
    }

    /// Our engine has done its part; what it could not do goes to the shell's engine, and with no shell that is refused. The user must
    /// then be told what is true: the rest WAS done.
    fn done_by_us(base: &Path) -> (PathBuf, PathBuf, Outcome) {
        let (src, dst) = (base.join("kaynak"), base.join("hedef"));
        std::fs::create_dir_all(src.join("tree")).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("done.txt"), b"copied by our engine").unwrap();
        std::fs::write(src.join("locked.txt"), b"our engine could not copy this one").unwrap();
        std::fs::copy(src.join("done.txt"), dst.join("done.txt")).unwrap();
        let pair = (src.join("done.txt"), dst.join("done.txt"));
        let out = Outcome {
            links: Vec::new(),
            undo: vec![pair.clone()],
            failed: vec![(src.join("locked.txt"), dst.join("locked.txt"))],
            replacements: Default::default(),
            failed_dirs: Vec::new(),
            whole: vec![src.join("tree")],
            copied: vec![pair],
            before_resume: 0,
            src_dirs: Vec::new(),
            new_dirs: Vec::new(),
            cancelled: false,
            blocked: false,
            gone: None,
            counts: (0, 0),
        };
        (src, dst, out)
    }

    #[test]
    fn a_copy_whose_leftovers_need_a_missing_shell_says_how_many_are_left_and_not_that_nothing_changed() {
        let base = base("fastcopy-noshell-copy");
        let (src, dst, out) = done_by_us(&base);
        let t = Arc::new(tracker());
        let sources = [src.join("done.txt"), src.join("locked.txt"), src.join("tree")];
        let r = crate::engine_guard::with_no_shell(|| finish(Transfer::Copy, &sources, &dst, &t, out));
        let e = r.expect_err("two items could not be copied");
        let partly = e.downcast_ref::<crate::engine_guard::PartlyDone>().expect("the typed error, not the shell's refusal");
        assert_eq!((partly.op, partly.left), (crate::engine_guard::Op::Copy, Some(2)));
        assert!(!e.to_string().contains("Nothing was changed"), "{e}");
        assert!(dst.join("done.txt").exists(), "what our engine copied stays");
        assert_eq!(t.results.lock().unwrap().len(), 1, "and its undo pair was recorded");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_move_with_leftovers_the_shell_must_do_still_removes_the_sources_that_were_copied_and_checked() {
        let base = base("fastcopy-noshell-move");
        let (src, dst, out) = done_by_us(&base);
        let t = Arc::new(tracker());
        let sources = [src.join("done.txt"), src.join("locked.txt"), src.join("tree")];
        let r = crate::engine_guard::with_no_shell(|| finish(Transfer::Move, &sources, &dst, &t, out));
        let e = r.expect_err("two items could not be moved");
        assert_eq!(e.downcast_ref::<crate::engine_guard::PartlyDone>().map(|p| (p.op, p.left)), Some((crate::engine_guard::Op::Move, Some(2))));
        assert!(!src.join("done.txt").exists(), "the move is not left half done: the checked copy's source is gone");
        assert!(dst.join("done.txt").exists());
        assert!(src.join("locked.txt").exists() && src.join("tree").exists(), "what was not moved stays where it was");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn other_errors_from_the_shell_engine_still_end_the_finish_as_before() {
        let mut left = 0;
        assert!(absorb_no_shell(Err(anyhow::anyhow!("disk full")), 3, &mut left).is_err());
        assert_eq!(left, 0);
        assert!(absorb_no_shell(Ok(true), 3, &mut left).unwrap());
        assert!(!absorb_no_shell(Err(crate::engine_guard::NoShellEngine { op: crate::engine_guard::Op::Copy }.into()), 3, &mut left).unwrap());
        assert_eq!(left, 3);
    }

    /// Items of two drives moved together go in two parts. Cancel at the first one's question left the second to go on.
    #[test]
    fn cancel_at_the_question_stops_the_items_of_the_other_drive_too() {
        let b = base("fastcopy-cancel-two-drives");
        let (from, dst) = (b.join("from"), b.join("to"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(from.join("a.txt"), b"new").unwrap();
        std::fs::write(dst.join("a.txt"), b"old").unwrap();
        // (never there: when its part is reached all the same, it goes to the shell, which refuses here)
        let letter = if volume_key(&b) == "Q:" { "R" } else { "Q" };
        let other = PathBuf::from(format!("{letter}:\\rf-no-such-folder\\b.txt"));
        let mut t = tracker();
        t.ask = Some(Box::new(|_| None));
        let r = crate::engine_guard::with_no_shell(|| transfer(Transfer::Move, &[from.join("a.txt"), other], &dst, Arc::new(t)));
        assert!(matches!(r, Ok(false)), "{r:?}");
        assert_eq!(std::fs::read(from.join("a.txt")).unwrap(), b"new");
        assert_eq!(std::fs::read(dst.join("a.txt")).unwrap(), b"old");
        let _ = std::fs::remove_dir_all(&b);
    }

    /// Between drives a move copies first. One that ends before the originals go has made copies, and says so; one that is over has
    /// not. A folder with a file in it that the shell gets is no plain copy: what the shell moved has no original any more.
    #[test]
    fn a_move_that_ends_early_says_what_it_only_copied() {
        let b = base("fastcopy-move-copies");
        for (name, cancel, lost) in [("cancelled", true, false), ("over", false, false), ("shell", false, true), ("shell, cancelled", true, true)] {
            let (src, dst) = (b.join(name).join("from"), b.join(name).join("to"));
            std::fs::create_dir_all(src.join("Folder/sub")).unwrap();
            std::fs::create_dir_all(&dst).unwrap();
            for f in ["one.txt", "Folder/two.txt", "Folder/sub/three.txt"] {
                std::fs::write(src.join(f), f).unwrap();
            }
            let sources = [src.join("one.txt"), src.join("Folder")];
            let t = Arc::new(tracker());
            // (as between two drives)
            let (mut out, _) = execute(Transfer::Move, &sources, &dst, &t, 1, false);
            if lost {
                out.failed.push((src.join("Folder/gone.txt"), dst.join("Folder/gone.txt")));
            }
            t.cancel.store(cancel, Ordering::Relaxed);
            let r = crate::engine_guard::with_no_shell(|| finish(Transfer::Move, &sources, &dst, &t, out));
            let copies = t.copies.lock().unwrap().clone();
            assert_eq!(t.results.lock().unwrap().len(), 2, "{name}");
            if cancel {
                assert!(!r.unwrap());
                let mut want = HashSet::from([dst.join("one.txt")]);
                if !lost {
                    want.insert(dst.join("Folder"));
                }
                assert!(copies == want, "{name}: {copies:?}");
                assert!(src.join("one.txt").exists() && src.join("Folder/sub/three.txt").exists());
            } else {
                assert!(copies.is_empty() && !src.join("one.txt").exists(), "{name}: {copies:?}");
            }
        }
        let _ = std::fs::remove_dir_all(&b);
    }

    #[test]
    fn cancelled_replace_does_not_record_untouched_undo() {
        let base = base("fastcopy-cancel-replace-undo");
        let (src, dst) = (base.join("kaynak"), base.join("hedef"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("a.txt"), b"new").unwrap();
        std::fs::write(dst.join("a.txt"), b"old").unwrap();
        let mut t = answering(Resolve::Replace);
        t.cancel.store(true, Ordering::Relaxed);
        let t = Arc::new(t);
        let ok = transfer(Transfer::Copy, &[src.join("a.txt")], &dst, t.clone()).unwrap();
        assert!(!ok);
        assert!(t.results.lock().unwrap().is_empty(), "cancelled replace must not record untouched undo pairs");
        assert_eq!(std::fs::read(dst.join("a.txt")).unwrap(), b"old");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn resume_does_not_skip_unrecorded_replace_with_same_meta() {
        let base = base("fastcopy-resume-replace");
        let (src, dst) = (base.join("kaynak"), base.join("hedef"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        let src_file = src.join("a.txt");
        let dst_file = dst.join("a.txt");
        std::fs::write(&src_file, b"AAAA").unwrap();
        std::fs::write(&dst_file, b"BBBB").unwrap();
        let mtime = std::fs::metadata(&src_file).unwrap().modified().unwrap();
        std::fs::File::options().write(true).open(&dst_file).unwrap().set_modified(mtime).unwrap();

        set_journal_dir(std::env::temp_dir().join("rf-journals-test"));
        let mut p = plan(std::slice::from_ref(&src_file), &dst, false, &Names::new());
        let len = p.conflicts.len();
        p.resolve(&vec![Resolve::Replace; len]);
        let jr = journal_start(Transfer::Move, false, Verify::Quick, std::slice::from_ref(&src_file), &dst, &p).expect("journal");
        let journal = jr.path.clone();
        drop(jr);

        assert!(resume(&journal, Arc::new(tracker())).unwrap());
        assert_eq!(std::fs::read(&dst_file).unwrap(), b"AAAA", "unrecorded replace with same size+mtime must not be skipped");
        assert!(!src_file.exists(), "move deletes verified source after replacing");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_resumed_move_keeps_an_edited_original_even_if_size_and_date_match() {
        let base = base("resume-edited");
        set_journal_dir(std::env::temp_dir().join("rf-journals-test"));
        for mode in [Verify::Off, Verify::Quick] {
            let src = base.join("a.txt");
            let dir = base.join(format!("{mode:?}"));
            let dst = dir.join("a.txt");
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(&src, b"old!").unwrap();
            let sources = std::slice::from_ref(&src);
            let p = plan(sources, &dir, false, &Names::new());
            let jr = journal_start(Transfer::Move, false, mode, sources, &dir, &p).unwrap();
            std::fs::copy(&src, &dst).unwrap();
            jr.done(0);
            jr.sync();
            let journal = jr.path.clone();
            drop(jr);

            let time = std::fs::metadata(&dst).unwrap().modified().unwrap();
            std::fs::write(&src, b"new!").unwrap();
            std::fs::File::options().write(true).open(&src).unwrap().set_modified(time).unwrap();
            assert!(same_meta(Transfer::Move, &src, &dst));
            assert!(resume(&journal, Arc::new(tracker())).unwrap_err().to_string().contains("a.txt"));
            assert_eq!(std::fs::read(&src).unwrap(), b"new!");
            assert_eq!(std::fs::read(&dst).unwrap(), b"old!");
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn resume_cross_volume_move_removes_empty_source_dirs() {
        let base = base("fastcopy-resume-dirs");
        let (src, dst) = (base.join("kaynak"), base.join("hedef"));
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("sub/f.txt"), b"data").unwrap();

        set_journal_dir(std::env::temp_dir().join("rf-journals-test"));
        let p = plan(std::slice::from_ref(&src), &dst, false, &Names::new());
        let jr = journal_start(Transfer::Move, false, Verify::Quick, std::slice::from_ref(&src), &dst, &p).expect("journal");
        let journal = jr.path.clone();
        drop(jr);

        assert!(resume(&journal, Arc::new(tracker())).unwrap());
        assert_eq!(std::fs::read(dst.join("kaynak/sub/f.txt")).unwrap(), b"data");
        assert!(!src.exists(), "resumed cross-volume move must remove empty source folders");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn one_worker_reuses_aligned_buffers_for_files_of_different_sizes() {
        let mut buffers = CompareBuffers::default();
        assert!(buffers.0.is_empty());
        let (a, b) = buffers.pair().unwrap();
        assert_eq!(b.as_ptr().align_offset(4096), 0);
        let addresses = (a.as_ptr(), b.as_ptr());
        let t = tracker();
        let mut data = vec![42; b.len() + 19];
        assert!(same_readers(&mut &data[..], &mut &data[..], a, b, &t).unwrap());

        let (a, b) = buffers.pair().unwrap();
        assert_eq!(addresses, (a.as_ptr(), b.as_ptr()));
        let mut other = data.clone();
        *other.last_mut().unwrap() ^= 1;
        assert!(!same_readers(&mut &data[..], &mut &other[..], a, b, &t).unwrap());
        data.truncate(3);
        assert!(!same_readers(&mut &data[..], &mut &other[..4], a, b, &t).unwrap());
        assert!(same_readers(&mut &data[..], &mut &other[..3], a, b, &t).unwrap());
        assert!(same_readers(&mut &data[..0], &mut &other[..0], a, b, &t).unwrap());
    }

    #[test]
    fn same_readers_handles_short_reads() {
        struct ShortReader<'a> {
            data: &'a [u8],
            step: usize,
        }
        impl std::io::Read for ShortReader<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = self.data.len().min(buf.len()).min(self.step);
                buf[..n].copy_from_slice(&self.data[..n]);
                self.data = &self.data[n..];
                Ok(n)
            }
        }
        let a: Vec<u8> = (0..100u8).collect();
        let mut b_diff = a.clone();
        b_diff[95] ^= 0xFF;
        let mut ba = [0u8; 64];
        let mut bb = [0u8; 64];

        let t = tracker();
        assert!(same_readers(&mut ShortReader { data: &a, step: 7 }, &mut ShortReader { data: &a, step: 13 }, &mut ba, &mut bb, &t).unwrap());
        assert!(!same_readers(&mut ShortReader { data: &a, step: 7 }, &mut ShortReader { data: &b_diff, step: 13 }, &mut ba, &mut bb, &t).unwrap());
        assert!(!same_readers(&mut ShortReader { data: &a, step: 7 }, &mut ShortReader { data: &a[..99], step: 13 }, &mut ba, &mut bb, &t).unwrap());
        assert!(!same_readers(&mut ShortReader { data: &a[..99], step: 7 }, &mut ShortReader { data: &a, step: 13 }, &mut ba, &mut bb, &t).unwrap());
    }

    #[test]
    fn a_large_copy_creates_folders_in_parallel_after_their_parents_and_skips_failed_branches() {
        let root = PathBuf::from("Root");
        let parents: Vec<_> = (0..128).map(|i| root.join(i.to_string())).collect();
        let mut dirs: Vec<_> = parents.iter().flat_map(|p| [p.join("One"), p.join("Two")]).collect();
        dirs.extend(parents.iter().cloned());
        dirs.push(root.clone());
        let made = Mutex::new(HashSet::new());
        let workers = Mutex::new(HashMap::new());
        let caller = std::thread::current().id();
        let (failed, blocked) = make_dirs(&dirs, 16, |d| {
            let mut seen = made.lock().unwrap();
            if d != root {
                assert!(seen.contains(d.parent().unwrap()), "the parent of {} must already exist", d.display());
            }
            if d.parent() == Some(root.as_path()) {
                assert_eq!(std::thread::current().id(), caller, "siblings under one parent stay on one thread");
            } else if d != root {
                let id = std::thread::current().id();
                let mut by_parent = workers.lock().unwrap();
                assert_eq!(*by_parent.entry(d.parent().unwrap().to_path_buf()).or_insert(id), id, "keep siblings together");
            }
            if d == parents[3] || d == parents[99] {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            assert!(seen.insert(d.to_path_buf()), "each folder is made once");
            Ok(())
        });
        assert!(!blocked);
        assert_eq!(failed, vec![parents[3].clone(), parents[99].clone()]);
        assert_eq!(made.into_inner().unwrap().len(), dirs.len() - 6);
        let ids: HashSet<_> = workers.into_inner().unwrap().into_values().collect();
        assert!((2..=4).contains(&ids.len()));
    }

    #[test]
    fn small_copies_and_slow_drives_create_one_folder_at_a_time() {
        let dirs: Vec<_> = (0..128).map(|i| PathBuf::from(i.to_string()).join("Child")).collect();
        let caller = std::thread::current().id();
        for (count, threads) in [(8, 16), (128, 1), (128, 2)] {
            let (failed, blocked) = make_dirs(&dirs[..count], threads, |_| {
                assert_eq!(std::thread::current().id(), caller);
                Ok(())
            });
            assert!(failed.is_empty() && !blocked);
        }
    }

    /// Issue 8614: the shell moves a handed-off folder with its junctions, so none of them stays with our engine.
    #[test]
    fn a_folder_handed_to_the_shell_takes_its_junctions_along() {
        let base = base("mkdir-links-8614");
        let (src, dst) = (base.join("src"), base.join("dst"));
        std::fs::create_dir_all(src.join("Profiles")).unwrap();
        std::fs::create_dir_all(src.join("Other")).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        let mut p = plan(&[src.join("Profiles"), src.join("Other")], &dst, false, &Names::new());
        let link = |folder: &str| (src.join(folder).join("link"), dst.join(folder).join("link"));
        p.links = vec![link("Profiles"), link("Other")];
        let denied = dst.join("Profiles");
        let out = run_jobs_with_mkdir(p, &tracker(), 1, None, Vec::new(), |d| {
            if d == denied { Err(std::io::ErrorKind::PermissionDenied.into()) } else { std::fs::create_dir(d) }
        });
        assert_eq!(out.failed_dirs.len(), 1);
        assert_eq!(out.links, vec![link("Other")]);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Issue 3637: when mkdir fails for a top-level folder (e.g. into Program Files), it is handed
    /// off whole to the shell in its existing parent and its child jobs are pruned instead of
    /// failing against a non-existent destination folder.
    #[test]
    fn failed_top_level_dir_mkdir_hands_off_folder_and_prunes_children() {
        let base = base("mkdir-top-3637");
        let (src, dst) = (base.join("src"), base.join("dst"));
        let profiles = src.join("Profiles");
        std::fs::create_dir_all(profiles.join("nested")).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(profiles.join("a.txt"), b"alpha").unwrap();
        std::fs::write(profiles.join("nested/b.txt"), b"beta").unwrap();
        let sibling = src.join("sibling.txt");
        std::fs::write(&sibling, b"ok").unwrap();

        set_journal_dir(std::env::temp_dir().join("rf-journals-test"));
        let mut p = plan(&[profiles.clone(), sibling.clone()], &dst, false, &Names::new());
        p.jobs = order(std::mem::take(&mut p.jobs));
        let jr = journal_start(Transfer::Copy, false, Verify::Off, &[profiles.clone(), sibling.clone()], &dst, &p).expect("journal");
        let n = p.jobs.len();
        let sibling_ix = p.jobs.iter().position(|j| j.src == sibling).expect("sibling job");

        let denied = dst.join("Profiles");
        let out = run_jobs_with_mkdir(p, &tracker(), 2, Some((&jr, (0..n).collect())), Vec::new(), |d| {
            if d == denied {
                Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"))
            } else {
                std::fs::create_dir(d)
            }
        });
        let jpath = jr.path.clone();
        drop(jr);

        assert_eq!(out.failed_dirs, vec![DirFallback { src: profiles.clone(), parent: dst.clone(), dst: denied }]);
        assert!(out.failed.is_empty(), "pruned child jobs must not land in failed single files");
        assert_eq!(out.copied, vec![(sibling.clone(), dst.join("sibling.txt"))]);
        assert_eq!(out.undo, vec![(sibling.clone(), dst.join("sibling.txt"))]);

        let records = crate::journal::read(&jpath).unwrap();
        let finished: Vec<usize> = records.iter().filter(|r| r[0] == "F").map(|r| r[1].parse().unwrap()).collect();
        assert_eq!(finished, vec![sibling_ix], "journal indices must stay aligned after pruning");
        let _ = std::fs::remove_file(&jpath);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Issue 3637: an empty folder whose mkdir fails must still be handed off rather than silently dropped.
    #[test]
    fn failed_empty_dir_mkdir_is_not_silently_dropped() {
        let base = base("mkdir-empty-3637");
        let (src, dst) = (base.join("src"), base.join("dst"));
        let empty = src.join("Empty");
        std::fs::create_dir_all(&empty).unwrap();
        std::fs::create_dir_all(&dst).unwrap();

        let p = plan(std::slice::from_ref(&empty), &dst, false, &Names::new());
        let out = run_jobs_with_mkdir(p, &tracker(), 1, None, Vec::new(), |_| {
            Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"))
        });

        assert_eq!(out.failed_dirs, vec![DirFallback { src: empty, parent: dst.clone(), dst: dst.join("Empty") }]);
        assert!(out.undo.is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Issue 3637: when only a nested subfolder's mkdir fails, sibling files copy normally and only
    /// the outermost failed subfolder is handed off.
    #[test]
    fn failed_nested_dir_mkdir_keeps_siblings_and_hands_off_outermost_failed() {
        let base = base("mkdir-nested-3637");
        let (src, dst) = (base.join("src"), base.join("dst"));
        let root = src.join("Root");
        std::fs::create_dir_all(root.join("Locked/Deep")).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(root.join("ok.txt"), b"ok").unwrap();
        std::fs::write(root.join("Locked/Deep/in.txt"), b"secret").unwrap();

        let p = plan(std::slice::from_ref(&root), &dst, false, &Names::new());
        let locked_dst = dst.join("Root/Locked");
        let out = run_jobs_with_mkdir(p, &tracker(), 2, None, Vec::new(), |d| {
            if d == locked_dst {
                Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"))
            } else {
                std::fs::create_dir(d)
            }
        });

        assert_eq!(out.copied, vec![(root.join("ok.txt"), dst.join("Root/ok.txt"))]);
        assert!(out.failed.is_empty());
        assert_eq!(out.failed_dirs, vec![DirFallback { src: root.join("Locked"), parent: dst.join("Root"), dst: locked_dst }]);
        assert_eq!(out.undo, vec![(root.clone(), dst.join("Root"))]);

        // the folder's own undo covers what the shell put inside it
        let t = Arc::new(tracker());
        assert!(finish(Transfer::Copy, std::slice::from_ref(&root), &dst, &t, out).unwrap());
        assert_eq!(std::fs::read(dst.join("Root/Locked/Deep/in.txt")).unwrap(), b"secret");
        assert_eq!(*t.results.lock().unwrap(), vec![(root, dst.join("Root"))]);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Issue 3637: a conflict-renamed folder whose mkdir failed keeps its resolved name when handed
    /// off through `finish()` to the shell engine, and records undo.
    #[test]
    fn failed_renamed_dir_mkdir_hands_off_with_resolved_name() {
        let base = base("mkdir-rename-3637");
        let (src, dst) = (base.join("src"), base.join("dst"));
        let folder = src.join("Profiles");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(folder.join("cfg.ini"), b"v=1").unwrap();
        std::fs::write(dst.join("Profiles"), b"existing file").unwrap();

        let mut p = plan(std::slice::from_ref(&folder), &dst, false, &Names::new());
        let n = p.conflicts.len();
        p.resolve(&vec![Resolve::KeepBoth; n]);
        let renamed_dst = dst.join("Profiles (2)");
        let out = run_jobs_with_mkdir(p, &tracker(), 1, None, Vec::new(), |_| {
            Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"))
        });
        assert_eq!(out.failed_dirs, vec![DirFallback { src: folder.clone(), parent: dst.clone(), dst: renamed_dst.clone() }]);

        let t = Arc::new(tracker());
        let ok = finish(Transfer::Copy, std::slice::from_ref(&folder), &dst, &t, out).unwrap();
        assert!(ok);
        assert_eq!(std::fs::read(renamed_dst.join("cfg.ini")).unwrap(), b"v=1");
        assert!(t.results.lock().unwrap().iter().any(|(s, d)| s == &folder && d == &renamed_dst));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Issue 5899: a folder and a file refused by one destination go to the shell in one call (one question for administrator rights),
    /// and Undo knows both; the file keeps the free name "Keep both" picked; a file refused in another folder still arrives there.
    #[test]
    fn a_file_refused_beside_a_folder_goes_to_the_shell_with_it() {
        let base = base("mkdir-beside-5899");
        let (src, dst) = (base.join("src"), base.join("dst"));
        let (folder, file, other) = (src.join("Pack"), src.join("loose.txt"), src.join("other.txt"));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(dst.join("sub")).unwrap();
        std::fs::write(folder.join("item.txt"), b"in").unwrap();
        std::fs::write(&file, b"loose").unwrap();
        std::fs::write(&other, b"other").unwrap();
        std::fs::write(dst.join("loose.txt"), b"old").unwrap();
        let out = Outcome {
            links: Vec::new(),
            failed: vec![(file.clone(), dst.join("loose (2).txt")), (other.clone(), dst.join("sub/other.txt"))],
            failed_dirs: vec![DirFallback { src: folder.clone(), parent: dst.clone(), dst: dst.join("Pack") }],
            ..Default::default()
        };
        let t = Arc::new(tracker());
        assert!(finish(Transfer::Copy, &[folder.clone(), file.clone(), other], &dst, &t, out).unwrap());
        assert_eq!(std::fs::read(dst.join("Pack/item.txt")).unwrap(), b"in");
        assert_eq!(std::fs::read(dst.join("loose.txt")).unwrap(), b"old");
        assert_eq!(std::fs::read(dst.join("loose (2).txt")).unwrap(), b"loose");
        assert_eq!(std::fs::read(dst.join("sub/other.txt")).unwrap(), b"other");
        let made = t.results.lock().unwrap().clone();
        assert!(made.contains(&(folder, dst.join("Pack"))) && made.contains(&(file, dst.join("loose (2).txt"))), "one call has both: {made:?}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn windows_finishes_a_replace_without_asking_again() {
        if crate::engine_guard::not_run_without_shell("windows_finishes_a_replace_without_asking_again") {
            return;
        }
        let base = base("retry-replace");
        let dst = base.join("dst");
        std::fs::create_dir(&dst).unwrap();
        let (from, to) = (base.join("report.txt"), dst.join("report.txt"));
        std::fs::write(&from, b"new").unwrap();
        std::fs::write(&to, b"original").unwrap();
        let t = Arc::new(answering(Resolve::Replace));
        // Hold the destination just long enough to make the first rename fail.
        let held = hold_source(&to).unwrap();
        let sources = std::slice::from_ref(&from);
        let out = copy(sources, &dst, &t, 1);
        drop(held);
        assert_eq!(out.failed, [(from.clone(), to.clone())]);
        assert!(out.replacements.still_confirmed(&out.failed[0]));
        assert!(finish(Transfer::Copy, sources, &dst, &t, out).unwrap());
        assert_eq!(std::fs::read(&to).unwrap(), b"new");
        assert_eq!(std::fs::read(&from).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(&dst).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn replace_does_not_cover_another_file_or_a_later_edit() {
        let base = base("retry-changed");
        let dst = base.join("dst");
        std::fs::create_dir(&dst).unwrap();
        let (a, b) = (base.join("a.txt"), base.join("b.txt"));
        let (to, late) = (dst.join("a.txt"), dst.join("b.txt"));
        std::fs::write(&a, b"new").unwrap();
        std::fs::write(&b, b"other").unwrap();
        std::fs::write(&to, b"old").unwrap();
        let mut p = plan(&[a.clone(), b.clone()], &dst, false, &Names::new());
        p.resolve(&[Resolve::Replace]);
        std::fs::write(&late, b"arrived since").unwrap();
        let held = hold_source(&to).unwrap();
        let out = run_jobs(p, &tracker(), 1, None, Vec::new());
        drop(held);
        assert_eq!(out.failed.len(), 2);
        assert!(out.replacements.still_confirmed(&(a.clone(), to.clone())));
        assert!(!out.replacements.still_confirmed(&(b, late)));
        std::fs::write(&to, b"saved since").unwrap();
        assert!(!out.replacements.still_confirmed(&(a, to)));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The user agreed to replace `a.txt`; it is saved again while the copy is on its way, and the new text is not lost.
    #[test]
    fn a_file_saved_again_during_the_copy_is_not_replaced() {
        for rename in [false, true] {
            let base = base(&format!("replace-late-{rename}"));
            let dst = base.join("dst");
            std::fs::create_dir(&dst).unwrap();
            let (a, to) = (base.join("a.txt"), dst.join("a.txt"));
            std::fs::write(&a, b"new").unwrap();
            std::fs::write(&to, b"old").unwrap();
            let mut p = plan(&[a.clone()], &dst, rename, &Names::new());
            p.resolve(&[Resolve::Replace]);
            std::fs::write(&to, b"saved since").unwrap();
            let out = run_jobs(p, &tracker(), 1, None, Vec::new());
            assert_eq!(out.failed, [(a.clone(), to.clone())], "left for the copy that asks");
            assert_eq!(std::fs::read(&to).unwrap(), b"saved since");
            assert_eq!(std::fs::read(&a).unwrap(), b"new");
            assert_eq!(std::fs::read_dir(&dst).unwrap().count(), 1, "no temporary file stays");
            let _ = std::fs::remove_dir_all(&base);
        }
    }

    /// The check of a move remembers how each original was; only one that is still so goes.
    #[test]
    fn an_original_saved_again_after_its_check_stays() {
        let base = base("move-late");
        let (kept, goes) = (base.join("kept.txt"), base.join("goes.txt"));
        let pairs: Vec<_> = [&kept, &goes].iter().map(|f| (f.to_path_buf(), base.join(format!("{}.copy", f.file_stem().unwrap().to_string_lossy())))).collect();
        for (from, to) in &pairs {
            std::fs::write(from, b"text").unwrap();
            std::fs::copy(from, to).unwrap();
        }
        let mut checked = Checked::new();
        assert!(check(Transfer::Move, &pairs, Verify::Quick, &tracker(), &mut checked).is_empty());
        std::fs::write(&kept, b"more text").unwrap();
        let changed = |p: &Path| checked.get(p).is_some_and(|was| size_and_time(p).is_some_and(|now| now != *was));
        assert!(!crate::fastdelete::remove_verified_until(&[kept.clone(), goes.clone()], &[], changed, || false));
        assert_eq!(std::fs::read(&kept).unwrap(), b"more text");
        assert!(!goes.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A file our engine could not copy goes to the shell's one under the free name "Keep both" picked, not under its own, taken one.
    #[test]
    fn a_failed_file_keeps_its_new_name_on_the_way_through_the_shell() {
        let base = base("leftover-name");
        let (src, dst) = (base.join("src"), base.join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("a.txt"), b"new").unwrap();
        std::fs::write(src.join("b.txt"), b"plain").unwrap();
        std::fs::write(dst.join("a.txt"), b"old").unwrap();
        let out = Outcome {
            links: Vec::new(),
            undo: Vec::new(),
            failed: vec![(src.join("a.txt"), dst.join("a (2).txt")), (src.join("b.txt"), dst.join("b.txt"))],
            replacements: Default::default(),
            failed_dirs: Vec::new(),
            whole: Vec::new(),
            copied: Vec::new(),
            before_resume: 0,
            src_dirs: Vec::new(),
            new_dirs: Vec::new(),
            cancelled: false,
            blocked: false,
            gone: None,
            counts: (0, 0),
        };
        let t = Arc::new(tracker());
        assert!(finish(Transfer::Copy, &[src.join("a.txt"), src.join("b.txt")], &dst, &t, out).unwrap());
        assert_eq!(std::fs::read(dst.join("a.txt")).unwrap(), b"old", "the file that was there stays as it was");
        assert_eq!(std::fs::read(dst.join("a (2).txt")).unwrap(), b"new");
        assert_eq!(std::fs::read(dst.join("b.txt")).unwrap(), b"plain");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Issue 3637: a cross-volume move whose folder mkdir failed hands the folder to the shell via
    /// `finish()`, removing the source only via the shell move and preserving sibling undo/cleanup.
    #[test]
    fn failed_dir_move_hands_off_through_finish() {
        let base = base("mkdir-move-3637");
        let (src, dst) = (base.join("src"), base.join("dst"));
        let folder = src.join("Pack");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(folder.join("item.txt"), b"moved").unwrap();

        let p = plan(std::slice::from_ref(&folder), &dst, false, &Names::new());
        let out = run_jobs_with_mkdir(p, &tracker(), 1, None, Vec::new(), |_| {
            Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"))
        });

        let t = Arc::new(tracker());
        let ok = finish(Transfer::Move, std::slice::from_ref(&folder), &dst, &t, out).unwrap();
        assert!(ok);
        assert!(!folder.exists(), "shell move must relocate the source folder");
        assert_eq!(std::fs::read(dst.join("Pack/item.txt")).unwrap(), b"moved");
        assert!(t.results.lock().unwrap().iter().any(|(s, d)| s == &folder && d == &dst.join("Pack")));
        let _ = std::fs::remove_dir_all(&base);
    }
}
