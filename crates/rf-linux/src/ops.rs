//! Copy, move and permanent delete on Linux, behind `fileops`, `fastcopy` and `fastdelete` (issue 2: they were stubs that
//! failed with "not implemented"). Plain `std::fs` plus `renameat2`: there is no shell engine to hand the work to, so this is
//! the whole engine. It keeps the contract the app relies on with the Windows engine: undo pairs in `tracker.results`,
//! progress through `on_progress` and `bytes`, `Ok(false)` when the user cancelled, pause and the speed limit honoured,
//! and the conflicts asked in one list through `tracker.ask`.

use std::collections::HashSet;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::fastcopy::{Conflict, Resolve, Verify};
use crate::fileops::{Tracker, Transfer};

// ---------------------------------------------------------------------------------------------------------------------
// Copy and move
// ---------------------------------------------------------------------------------------------------------------------

/// What the walk found: files (and links) to count, bytes to show.
#[derive(Default, Clone, Copy)]
struct Totals {
    items: u32,
    bytes: u64,
}

/// (a cancelled operation does not count a big tree to its end first: issue 9435)
fn measure(p: &Path, t: &mut Totals, cancel: &AtomicBool) {
    let Ok(md) = std::fs::symlink_metadata(p) else { return };
    if md.is_dir() {
        t.items += 1;
        measure_dir(p, t, cancel);
    } else {
        t.items += 1;
        t.bytes += md.len();
    }
}

/// The entries of one folder, counted from the directory entries themselves: only a
/// subfolder needs its path built, to read it in turn. A link counts as a file with
/// the link's own size, as before.
fn measure_dir(p: &Path, t: &mut Totals, cancel: &AtomicBool) {
    if let Ok(rd) = std::fs::read_dir(p) {
        for e in rd.flatten() {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let Ok(kind) = e.file_type() else { continue };
            if kind.is_dir() {
                t.items += 1;
                measure_dir(&e.path(), t, cancel);
            } else {
                t.items += 1;
                if let Ok(md) = e.metadata() {
                    t.bytes += md.len();
                }
            }
        }
    }
}

/// Whether `dir` is `folder` or somewhere in it, also when a link on the way hides that. (A link is no folder: it can go anywhere.)
fn is_inside(dir: &Path, real_dir: Option<&Path>, folder: &Path) -> bool {
    dir.starts_with(folder)
        || (!folder.is_symlink()
            && real_dir.zip(std::fs::canonicalize(folder).ok()).is_some_and(|(d, f)| d.starts_with(&f)))
}

struct Run<'a> {
    tracker: &'a Tracker,
    done_items: u32,
    total_items: u32,
    done_bytes: u64,
    total_bytes: u64,
    last_report: Option<std::time::Instant>,
    errors: Vec<String>,
    /// What came into folders that were there already, for Undo: taking such a folder itself back took its old files along (issue 9003).
    arrived: Vec<(PathBuf, PathBuf)>,
    /// The item in hand is a folder merged with "replace only newer ones": a file at the destination that is as new or newer stays.
    newer_only: bool,
    /// How many files it left where they were for that reason.
    stayed: usize,
    // Kept for the whole operation and lent to each file copy, so copying many
    // small files does not allocate and zero a megabyte for every one of them.
    buf: Vec<u8>,
    verify_buf: Vec<u8>,
}

impl Run<'_> {
    fn cancelled(&self) -> bool {
        // a paused operation waits here (the Status Center's pause button)
        while self.tracker.paused.load(Ordering::Relaxed) && !self.tracker.cancel.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(100));
        }
        self.tracker.cancel.load(Ordering::Relaxed)
    }
    fn step(&mut self, name: &Path) {
        self.done_items = (self.done_items + 1).min(self.total_items.max(1));
        // Item progress is throttled like chunk progress: a many-small-files copy
        // otherwise allocates a label and calls back for every single item. The
        // last item always reports, so completion is never hidden.
        if self.done_items >= self.total_items || self.last_report.is_none_or(|t| t.elapsed() >= Duration::from_millis(50)) {
            self.last_report = Some(std::time::Instant::now());
            let label = name.file_name().map(|n| n.to_string_lossy().into_owned());
            (self.tracker.on_progress)(self.total_items.max(1), self.done_items, label);
        }
    }
    fn add_bytes(&mut self, n: u64) {
        self.done_bytes += n;
        self.tracker.bytes.set(self.done_bytes, self.total_bytes);
    }
    /// Records a copied chunk and emits a throttled progress report (at most every 50 ms,
    /// matching Windows' `fastcopy`) so a single large file keeps updating speed, ETA and the
    /// current filename while it copies instead of stalling until the file finishes.
    fn add_chunk(&mut self, n: u64, name: &Path) {
        self.add_bytes(n);
        if self.last_report.is_none_or(|t| t.elapsed() >= Duration::from_millis(50)) {
            self.last_report = Some(std::time::Instant::now());
            let label = name.file_name().map(|n| n.to_string_lossy().into_owned());
            (self.tracker.on_progress)(self.total_items.max(1), self.done_items, label);
        }
    }
    /// Bytes that will not go through the engine after all (an item renamed instead of copied):
    /// they leave the total, so the bar stays right without the speed meter seeing them arrive at
    /// once (issue 1292: the "1.29GB/s" of a move inside one file system).
    fn drop_bytes(&mut self, n: u64) {
        self.total_bytes = self.total_bytes.saturating_sub(n).max(self.done_bytes);
        self.tracker.bytes.set(self.done_bytes, self.total_bytes);
    }
    fn fail(&mut self, p: &Path, e: &std::io::Error) {
        self.tracker.failures.lock().unwrap().push((e.raw_os_error().unwrap_or(-1), Some(p.to_path_buf())));
        self.errors.push(format!("{}: {e}", p.display()));
    }
}

/// `name (2).ext`, `name (3).ext`… the first one free in `dir`.
fn keep_both_name(dir: &Path, name: &str, is_dir: bool) -> PathBuf {
    free_name(dir, name, is_dir, &HashSet::<PathBuf>::new(), &mut 2)
}

/// The same, also skipping the names `taken` already has: a plan can send several sources of one
/// name to one folder before any of them is on disk (issue 2536). `next` remembers where the
/// numbering got to within one operation, so the hundredth copy does not stat `name (2)` through
/// `name (100)` again; a name freed meanwhile is skipped, which only changes the number chosen.
fn free_name<T: std::borrow::Borrow<Path> + std::hash::Hash + Eq>(
    dir: &Path,
    name: &str,
    is_dir: bool,
    taken: &HashSet<T>,
    next: &mut u32,
) -> PathBuf {
    let (stem, ext) = if is_dir { (name, "") } else { split_ext(name) };
    for n in (*next).max(2)..100_000 {
        let end = if ext.is_empty() { format!(" ({n})") } else { format!(" ({n}).{ext}") };
        // (a name takes 255 bytes at most: one that leaves no room for the number is made shorter)
        let mut cut = stem.len().min(255usize.saturating_sub(end.len()));
        while !stem.is_char_boundary(cut) {
            cut -= 1;
        }
        let p = dir.join(format!("{}{end}", &stem[..cut]));
        if std::fs::symlink_metadata(&p).is_err() && !taken.contains(p.as_path()) {
            *next = n + 1;
            return p;
        }
    }
    *next = 100_000;
    dir.join(name)
}

fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i + 1..]),
        _ => (name, ""),
    }
}

fn exists(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

// A path that was free when we asked about conflicts can name an earlier arrival
// by the time we use it (Note.txt and note.txt on exFAT, issue 5633). Let the
// destination filesystem decide which names alias. Only Replace may reuse the
// original entry, and only while it is still the one we agreed to replace.
fn check_arrival(src: &Path, dst: &mut PathBuf, replace: Option<(u64, u64)>) -> std::io::Result<()> {
    let md = match std::fs::symlink_metadata(&*dst) {
        Ok(md) => md,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if replace == Some((md.dev(), md.ino())) {
        return Ok(());
    }
    let name = dst.file_name().unwrap_or_default().to_string_lossy();
    let next = keep_both_name(dst.parent().unwrap_or(Path::new(".")), &name, src.is_dir());
    // The numbering helper returns the original name if every suffix was taken.
    if next == *dst {
        return Err(std::io::ErrorKind::AlreadyExists.into());
    }
    *dst = next;
    Ok(())
}

/// A part left by an unplug or in use by another copy must survive a retry (issue 5632).
/// Claim the name and create the private file in one step. Leave room for the number within 255 bytes.
fn create_part(dst: &Path, verify: Verify) -> std::io::Result<(PathBuf, std::fs::File)> {
    claim_part(dst, |path| std::fs::OpenOptions::new().read(verify != Verify::Off).write(true).create_new(true).mode(0o600).open(path))
}

/// Makes a part beside `dst` with `make`, under the first name that is free.
fn claim_part<T>(dst: &Path, make: impl Fn(&Path) -> std::io::Result<T>) -> std::io::Result<(PathBuf, T)> {
    let name = dst.file_name().unwrap_or_default().to_string_lossy();
    let mut end = name.len().min(240);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    let stem = &name[..end];
    for n in 0..1000 {
        let part = if n == 0 { format!(".{stem}.rf-part") } else { format!(".{stem}.{n}.rf-part") };
        let path = dst.with_file_name(part);
        match make(&path) {
            Ok(made) => return Ok((path, made)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::ErrorKind::AlreadyExists.into())
}

/// What asking for a file's bytes to be on the disk came to. A file system that has no such call (some network and FUSE ones) says so;
/// every other error is a copy that did not arrive.
fn reached_the_disk(synced: std::io::Result<()>) -> std::io::Result<()> {
    match synced {
        Err(e) if matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)) => Ok(()),
        other => other,
    }
}

/// Keeps a copy's writes close to what the destination has really taken (issue 6006). The kernel's write cache takes gigabytes at
/// once: with a slow share or stick behind it the bar was at 100 % within seconds and then stood there, with no way to pause or
/// cancel, until the last sync was through. Each full window is handed to the disk at once, and the one before it waited for, so at
/// most two are on their way while a fast disk always has one to work on.
struct WriteBehind {
    at: u64,
    works: bool,
}

impl WriteBehind {
    const WINDOW: u64 = 8 << 20;

    fn new() -> Self {
        Self { at: 0, works: true }
    }

    /// `written`: how much of the file has been written so far. An error here is one of the copy: the last sync may not tell of it again.
    fn follow(&mut self, to: &std::fs::File, written: u64) -> std::io::Result<()> {
        const START: libc::c_uint = libc::SYNC_FILE_RANGE_WRITE;
        const FINISH: libc::c_uint = libc::SYNC_FILE_RANGE_WAIT_BEFORE | libc::SYNC_FILE_RANGE_WRITE | libc::SYNC_FILE_RANGE_WAIT_AFTER;
        while self.works && written - self.at >= Self::WINDOW {
            self.ask(to, self.at, START)?;
            if self.at >= Self::WINDOW {
                self.ask(to, self.at - Self::WINDOW, FINISH)?;
            }
            self.at += Self::WINDOW;
        }
        Ok(())
    }

    fn ask(&mut self, to: &std::fs::File, from: u64, flags: libc::c_uint) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        // SAFETY: a plain call on a file that stays open.
        if unsafe { libc::sync_file_range(to.as_raw_fd(), from as libc::off64_t, Self::WINDOW as libc::off64_t, flags) } == 0 {
            return Ok(());
        }
        let e = std::io::Error::last_os_error();
        // (a file system without this call: the last sync alone, as before)
        self.works = false;
        if e.raw_os_error() == Some(libc::ESPIPE) { Ok(()) } else { reached_the_disk(Err(e)) }
    }
}

/// What is at `dst` when its copy begins: another program may save there while a big file is on its way.
#[derive(PartialEq)]
struct Target(Option<(u64, u64, u64, i64, i64)>);

impl Target {
    fn of(dst: &Path) -> Self {
        Target(std::fs::symlink_metadata(dst).ok().map(|m| (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec())))
    }

    /// Gives the finished part its name, over the file that was there at the start and over no other.
    fn take(&self, part: &Path, dst: &Path) -> std::io::Result<()> {
        if self.0.is_none() {
            return rename_new(part, dst);
        }
        if *self != Self::of(dst) {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "the file to replace changed during the copy"));
        }
        std::fs::rename(part, dst)
    }
}

/// A rename that replaces nothing. A file system without such a call (some network and FUSE ones) is asked first instead.
fn rename_new(from: &Path, to: &Path) -> std::io::Result<()> {
    match crate::fileops::rename_no_replace(from, to) {
        Err(e) if matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)) => {
            if exists(to) {
                return Err(std::io::ErrorKind::AlreadyExists.into());
            }
            std::fs::rename(from, to)
        }
        other => other,
    }
}

/// Copies one file's bytes, permissions and times; a link as a link.
fn copy_file(src: &Path, dst: &Path, run: &mut Run) -> std::io::Result<bool> {
    let md = std::fs::symlink_metadata(src)?;
    if md.file_type().is_symlink() {
        let target = std::fs::read_link(src)?;
        if !exists(dst) {
            std::os::unix::fs::symlink(target, dst)?;
            return Ok(true);
        }
        // Made beside the old file and renamed over it: a stick with exFAT takes no links, and the old file was gone by the time it
        // said so (issue 9014).
        let (tmp, ()) = claim_part(dst, |path| std::os::unix::fs::symlink(&target, path))?;
        std::fs::rename(&tmp, dst).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })?;
        return Ok(true);
    }
    // (opening a pipe waits for a program to write to it, and a device may never end)
    if !md.is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "a pipe, socket or device cannot be copied"));
    }
    let from = std::fs::File::open(src)?;
    let verify = run.tracker.verify_mode();
    let target = Target::of(dst);
    let (tmp, to) = create_part(dst, verify)?;
    let result = write_part(src, from, to, &md, run, verify).and_then(|finished| {
        if finished {
            target.take(&tmp, dst)?;
        }
        Ok(finished)
    });
    if !matches!(result, Ok(true)) {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Whether the file system `new` is on can hold a file with gaps: parts nothing was written to, which read as zeros and take no
/// space. Asked by making a gap in the still empty file. FAT and exFAT say no, and would write the zeros out themselves.
fn can_hold_gaps(new: &std::fs::File) -> bool {
    use std::os::fd::AsRawFd;
    // SAFETY: a plain call on a file that stays open.
    unsafe { libc::fallocate(new.as_raw_fd(), libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE, 0, 4096) == 0 }
}

/// The next part of `from` with data in it, at or after `at`: where it starts and ends. `None`: only a gap is left. An error means
/// that the file system cannot tell.
fn next_data(from: &std::fs::File, at: u64) -> std::io::Result<Option<(u64, u64)>> {
    use std::os::fd::AsRawFd;
    let seek = |at: u64, to: libc::c_int| {
        // SAFETY: a plain call on a file that stays open.
        let found = unsafe { libc::lseek64(from.as_raw_fd(), at as libc::off64_t, to) };
        if found < 0 { Err(std::io::Error::last_os_error()) } else { Ok(found as u64) }
    };
    match seek(at, libc::SEEK_DATA) {
        Ok(start) => match seek(start, libc::SEEK_HOLE)? {
            end if start >= at && end > start => Ok(Some((start, end))),
            // (the file changed between the two questions: a part with nothing in it would pass for the end of the file)
            _ => Err(std::io::Error::other("the data moved")),
        },
        Err(e) if e.raw_os_error() == Some(libc::ENXIO) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Gives `to` the `user.` extended attributes of `from`: the tags and the comment of other file managers, the address a browser notes on a
/// download. A move to another drive lost them. What the file system there cannot keep is left out; the copy is whole without it.
fn copy_user_xattrs(from: &std::fs::File, to: &std::fs::File) {
    use std::os::fd::AsRawFd;
    let (from, to) = (from.as_raw_fd(), to.as_raw_fd());
    // SAFETY: plain calls on files that stay open. The names are C strings, and each buffer is given with its own length (0 asks for it).
    let names = filled(|p, len| unsafe { libc::flistxattr(from, p.cast(), len) });
    for name in names.split_inclusive(|b| *b == 0).filter(|n| n.starts_with(b"user.")) {
        let Ok(name) = std::ffi::CStr::from_bytes_with_nul(name) else { continue };
        let value = filled(|p, len| unsafe { libc::fgetxattr(from, name.as_ptr(), p.cast(), len) });
        if unsafe { libc::fsetxattr(to, name.as_ptr(), value.as_ptr().cast(), value.len(), 0) } != 0 {
            log::info!("copy: {name:?} is not kept: {}", std::io::Error::last_os_error());
        }
    }
}

/// What `call` writes into a buffer of the length it asks for; nothing when it fails.
fn filled(call: impl Fn(*mut u8, usize) -> isize) -> Vec<u8> {
    let mut buf = vec![0u8; usize::try_from(call(std::ptr::null_mut(), 0)).unwrap_or(0)];
    let n = if buf.is_empty() { 0 } else { usize::try_from(call(buf.as_mut_ptr(), buf.len())).unwrap_or(0) };
    buf.truncate(n);
    buf
}

fn write_part(src: &Path, from: std::fs::File, to: std::fs::File, md: &std::fs::Metadata, run: &mut Run, verify: Verify) -> std::io::Result<bool> {
    let mut buf = std::mem::take(&mut run.buf);
    let mut verify_buf = std::mem::take(&mut run.verify_buf);
    if buf.len() < (1 << 20) {
        buf.resize(1 << 20, 0);
    }
    let result = write_part_with(src, from, to, md, run, verify, &mut buf, &mut verify_buf);
    run.buf = buf;
    run.verify_buf = verify_buf;
    result
}

fn write_part_with(src: &Path, mut from: std::fs::File, mut to: std::fs::File, md: &std::fs::Metadata, run: &mut Run, verify: Verify, buf: &mut [u8], verify_buf: &mut Vec<u8>) -> std::io::Result<bool> {
    use std::io::{Seek, SeekFrom};
    let limit = run.tracker.limit.load(Ordering::Relaxed);
    let started = std::time::Instant::now();
    let mut copied: u64 = 0;
    // A file that takes less space than it is long has gaps, as the disk image of a virtual machine does. Written out as zeros they
    // made a 100 GB image with 5 GB in it fill the disk.
    let mut gaps = md.blocks() * 512 < md.len() && can_hold_gaps(&to);
    // (`copied` is how far into the file the copy is, gaps included)
    let mut data_end: u64 = 0;
    let mut written: u64 = 0;
    let mut behind = WriteBehind::new();
    loop {
        if run.cancelled() {
            return Ok(false);
        }
        if gaps && copied == data_end {
            let next = match next_data(&from, copied) {
                Ok(Some((start, end))) => {
                    data_end = end;
                    start
                }
                Ok(None) => {
                    gaps = false;
                    from.seek(SeekFrom::End(0))?.max(copied)
                }
                // (read it all, as a file without gaps)
                Err(_) => {
                    gaps = false;
                    copied
                }
            };
            from.seek(SeekFrom::Start(next))?;
            if next > copied {
                // (the length first: a gap at the end has nothing written after it)
                to.set_len(next)?;
                to.seek(SeekFrom::Start(next))?;
                run.drop_bytes(next - copied);
                copied = next;
            }
        }
        let want = if gaps { (data_end - copied).min(buf.len() as u64) as usize } else { buf.len() };
        let n = from.read(&mut buf[..want])?;
        if n == 0 {
            break;
        }
        to.write_all(&buf[..n])?;
        copied += n as u64;
        written += n as u64;
        behind.follow(&to, copied)?;
        run.add_chunk(n as u64, src);
        // the speed limit from Settings (bytes per second, 0 = none)
        if limit > 0 {
            let should = Duration::from_secs_f64(written as f64 / limit as f64);
            if let Some(wait) = should.checked_sub(started.elapsed()) {
                std::thread::sleep(wait);
            }
        }
    }
    // (before the permissions: a read-only file takes none)
    copy_user_xattrs(&from, &to);
    // (best effort, as for a folder: a share or a phone that GVfs shows keeps no permissions and refuses them, and no file could be
    // copied there. The copy is then as closed as it was made)
    let _ = to.set_permissions(std::fs::Permissions::from_mode(md.mode() & 0o7777));
    if let (Ok(a), Ok(m)) = (md.accessed(), md.modified()) {
        let _ = to.set_times(std::fs::FileTimes::new().set_accessed(a).set_modified(m));
    }
    // (a full or failing disk can tell of it only here, and a move removes the original once this has succeeded)
    reached_the_disk(to.sync_all())?;
    if verify == Verify::Off {
        return Ok(true);
    }
    // Check the part before replacing an existing file or giving up a move's source (#4582).
    let dest = to.metadata()?;
    let mismatch = || std::io::Error::new(std::io::ErrorKind::InvalidData, "the copy does not match the original");
    if copied != md.len() || dest.len() != copied {
        return Err(mismatch());
    }
    // Some drives set their own date. As on Windows, let the contents decide then.
    if verify == Verify::Full || !same_copy_date(md, &dest, &to) {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::FileExt;
        (run.tracker.on_progress)(run.total_items, run.done_items, Some(crate::fastcopy::VERIFYING.to_owned()));
        // Ask Linux to drop the synced pages. A filesystem can ignore the hint, so always read back.
        // SAFETY: the open file owns the descriptor throughout the call.
        unsafe { libc::posix_fadvise(to.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED); }
        verify_buf.resize(copied.min(buf.len() as u64) as usize, 0);
        let other = &mut verify_buf[..];
        let mut at = 0;
        while at < copied {
            if run.cancelled() {
                return Ok(false);
            }
            let n = (copied - at).min(buf.len() as u64) as usize;
            from.read_exact_at(&mut buf[..n], at)?;
            to.read_exact_at(&mut other[..n], at)?;
            if buf[..n] != other[..n] {
                return Err(mismatch());
            }
            at += n as u64;
        }
        if SourceVersion::of(&to.metadata()?) != SourceVersion::of(&dest) {
            return Err(mismatch());
        }
    }
    if SourceVersion::of(&from.metadata()?) != SourceVersion::of(md) {
        return Err(std::io::Error::other("the source changed during the copy"));
    }
    Ok(!run.cancelled())
}

fn same_copy_date(src: &std::fs::Metadata, dst: &std::fs::Metadata, file: &std::fs::File) -> bool {
    // exFAT drops fractions of 10 ms (#7400). Only accept the date it would have stored.
    let rounded = src.mtime_nsec() / 10_000_000 * 10_000_000;
    src.mtime() == dst.mtime() && (src.mtime_nsec() == dst.mtime_nsec()
        || (rounded == dst.mtime_nsec() && on_exfat(file).unwrap_or(false)))
}

// A move to another drive (or a folder merge) copies first. Remember what was
// copied, children before parents. Walking the source again to delete it also
// deleted files saved there while the copy was running.
#[derive(PartialEq)]
struct SourceVersion {
    dev: u64,
    ino: u64,
    // Removing children changes a folder's size and time. Only remove it if empty.
    file: Option<(u64, i64, i64)>,
}

impl SourceVersion {
    fn of(md: &std::fs::Metadata) -> Self {
        Self {
            dev: md.dev(),
            ino: md.ino(),
            file: (!md.is_dir()).then(|| (md.len(), md.mtime(), md.mtime_nsec())),
        }
    }

    /// Deletes the source at `path`, whose copy is at `copy`.
    fn remove(&self, path: &Path, copy: &Path) -> std::io::Result<()> {
        let md = std::fs::symlink_metadata(path)?;
        if *self != Self::of(&md) {
            return Err(std::io::Error::other("the source changed during the move"));
        }
        // Only the moved folder itself was looked for at the destination: a file deleted from it there, before the move ended, was
        // deleted here as well. (Not told by its number: some network and FUSE mounts give a file another one each time.)
        let there = std::fs::symlink_metadata(copy)?;
        if there.file_type() != md.file_type() || (md.is_file() && there.len() != md.len()) {
            return Err(std::io::Error::other("the copy is no longer at the destination"));
        }
        if self.file.is_some() { std::fs::remove_file(path) } else { std::fs::remove_dir(path) }
    }
}

/// Copies `src` (file or folder) to `dst`, merging into a folder that is there. `Ok(false)`: cancelled.
fn copy_tree(src: &Path, dst: &Path, run: &mut Run, mut copied: Option<&mut Vec<(PathBuf, PathBuf, SourceVersion)>>) -> bool {
    if run.cancelled() {
        return false;
    }
    let md = match std::fs::symlink_metadata(src) {
        Ok(m) => m,
        Err(e) => {
            run.fail(src, &e);
            return true;
        }
    };
    let stayed = run.stayed;
    if md.is_dir() {
        let merging = dst.is_dir();
        if !merging {
            if exists(dst) {
                if let Err(e) = std::fs::remove_file(dst) {
                    run.fail(dst, &e);
                    return true;
                }
            }
            // (as closed as the source from the start, open to its owner so that it can be filled)
            if let Err(e) = std::fs::DirBuilder::new().mode(md.mode() & 0o777 | 0o700).create(dst) {
                run.fail(dst, &e);
                return true;
            }
        }
        run.step(src);
        // In a merge only children that were already here may be replaced. Take
        // their identities before the first sibling arrives (issue 5633).
        let mut entries = Vec::new();
        match std::fs::read_dir(src) {
            Ok(rd) => for e in rd {
                // (an item that could not be read is one that did not arrive: a move must not remove the folder then)
                let e = match e {
                    Ok(e) => e,
                    Err(e) => {
                        run.fail(src, &e);
                        continue;
                    }
                };
                let target = dst.join(e.file_name());
                // (a file and a folder of one name are both kept, as on Windows: the folder went for good, with all in it, issue 8996)
                let old = if merging && !of_two_kinds(&e.path(), &target) {
                    std::fs::symlink_metadata(&target).ok().map(|md| (md.dev(), md.ino()))
                } else { None };
                entries.push((e.path(), target, old));
            },
            Err(e) => {
                run.fail(src, &e);
                return true;
            }
        }
        for (child, mut target, old) in entries {
            if let Err(e) = check_arrival(&child, &mut target, old) {
                run.fail(&target, &e);
                continue;
            }
            let (merges, before) = (merges(&child, &target), run.errors.len());
            // (by each file's own date, not by the folders': issue 8997)
            if run.newer_only && old.is_some() && !merges && !is_newer(&child, &target) {
                let mut left = Totals::default();
                measure(&child, &mut left, &run.tracker.cancel);
                run.drop_bytes(left.bytes);
                run.step(&child);
                run.stayed += 1;
                continue;
            }
            if !copy_tree(&child, &target, run, copied.as_deref_mut()) {
                return false;
            }
            if merging && !merges && run.errors.len() == before {
                run.arrived.push((child, target));
            }
        }
        if !merging && let (Ok(from), Ok(to)) = (std::fs::File::open(src), std::fs::File::open(dst)) {
            copy_user_xattrs(&from, &to);
        }
        // The folder's date, as its files keep theirs; last, since every item put in changes it. One that was there already has its own.
        if !merging && let (Ok(a), Ok(m)) = (md.accessed(), md.modified()) {
            let times = std::fs::FileTimes::new().set_accessed(a).set_modified(m);
            let _ = std::fs::File::open(dst).and_then(|f| f.set_times(times));
        }
        let _ = std::fs::set_permissions(dst, std::fs::Permissions::from_mode(md.mode() & 0o7777));
    } else {
        match copy_file(src, dst, run) {
            Ok(true) => run.step(src),
            Ok(false) => return false,
            Err(e) => {
                run.fail(src, &e);
                return true;
            }
        }
    }
    // (a folder in which something stayed is not empty: a move leaves it)
    if let Some(copied) = copied && run.stayed == stayed {
        copied.push((src.to_owned(), dst.to_owned(), SourceVersion::of(&md)));
    }
    true
}

/// Whether `src` was changed after `dst`; not when one of the two dates cannot be read.
fn is_newer(src: &Path, dst: &Path) -> bool {
    let changed = |p: &Path| std::fs::symlink_metadata(p).and_then(|m| m.modified()).ok();
    changed(src).zip(changed(dst)).is_some_and(|(from, to)| from > to)
}

/// Whether the folder `src` goes into the folder `dst` that is there already.
fn merges(src: &Path, dst: &Path) -> bool {
    dst.is_dir() && std::fs::symlink_metadata(src).is_ok_and(|m| m.is_dir())
}

/// Whether one of the two is a folder and the other is not. (A folder merges through a link to a folder; a file only takes the link's place.)
fn of_two_kinds(src: &Path, dst: &Path) -> bool {
    let folder = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    exists(dst) && if folder(src) { !dst.is_dir() } else { folder(dst) }
}

/// Whether `a` and `b` are one item: the same name in the same folder, which a link to that folder (or a second mount of it) gives
/// another path.
fn same_place(a: &Path, b: &Path) -> bool {
    let folder = |p: &Path| p.parent().and_then(|d| std::fs::metadata(d).ok()).map(|m| (m.dev(), m.ino()));
    a == b || (a.file_name() == b.file_name() && folder(a).is_some_and(|f| folder(b) == Some(f)))
}

fn on_exfat(file: &std::fs::File) -> std::io::Result<bool> {
    use std::os::fd::AsRawFd;
    const EXFAT_SUPER_MAGIC: u32 = 0x2011bab0;
    let mut fs = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: the file stays open and fstatfs initializes fs on success.
    unsafe {
        if libc::fstatfs(file.as_raw_fd(), fs.as_mut_ptr()) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(fs.assume_init().f_type as u32 == EXFAT_SUPER_MAGIC)
    }
}

// The temporary file was synced before the rename. On exFAT the new directory entry
// can still be lost on unplug (issue 5632). Flush the volume holding the destination
// and check that the final name is still reachable before giving up the source.
fn check_move_destination(dir: &std::fs::File, dst: &Path) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    if on_exfat(dir)? {
        // SAFETY: the directory stays open during the call.
        if unsafe { libc::syncfs(dir.as_raw_fd()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // exFAT's directory fsync also requests a device flush. With syncfs alone
        // an unplug still left just the part on disk after a successful rename (issue 5632).
        dir.sync_all()?;
    }
    std::fs::symlink_metadata(dst)?;
    Ok(())
}

/// Copy or move `sources` into `dest_dir`. Returns like `fileops::transfer_tracked`.
pub fn transfer(kind: Transfer, sources: &[PathBuf], dest_dir: &Path, tracker: &Tracker) -> anyhow::Result<bool> {
    std::fs::create_dir_all(dest_dir)?;
    // A source inside another source (a folder and something in it, from a search result or on
    // the shelf) is moved with it: left in the list, its turn comes after the folder has taken it
    // away and the move fails with "path not found" (issue 2498).
    let kept;
    let sources = if kind == Transfer::Move {
        // Only an ancestor of this path can cover it (issues 2498 and 5636). Check those few
        // components in the selection instead of visiting every other item.
        let selected: HashSet<&Path> = sources.iter().map(PathBuf::as_path).collect();
        kept = sources.iter().filter(|s| !s.ancestors().skip(1).any(|p| selected.contains(p)))
            .cloned().collect::<Vec<_>>();
        kept.as_slice()
    } else {
        sources
    };
    // what goes where; a copy into its own folder keeps both without asking (Explorer's "- Copy")
    let mut replacements = std::collections::HashMap::new();
    let mut plan: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut conflict_indices = Vec::new();
    let mut conflicts: Vec<Conflict> = Vec::new();
    let mut newer_only: HashSet<PathBuf> = HashSet::new();
    // resolved once for the whole plan, not once per source
    let real_dest = std::fs::canonicalize(dest_dir).ok();
    // where keep-both numbering got to per name, and the names it already handed out
    let mut numbering: std::collections::HashMap<(String, bool), u32> = std::collections::HashMap::new();
    let mut kept_names: HashSet<PathBuf> = HashSet::new();
    for src in sources {
        let Some(name) = tracker.arriving_name(src) else { continue };
        let dst = dest_dir.join(&name);
        // (a folder merged into itself, then removed as moved, would be gone)
        if same_place(src, &dst) {
            if kind == Transfer::Move {
                continue;
            }
            let is_dir = src.is_dir();
            let name = name.to_string_lossy().into_owned();
            let next = numbering.entry((name.clone(), is_dir)).or_insert(2);
            let dst = free_name(dest_dir, &name, is_dir, &kept_names, next);
            kept_names.insert(dst.clone());
            plan.push((src.clone(), dst));
            continue;
        }
        // a plain file cannot contain the destination, so only folder sources are checked
        if src.is_dir() && is_inside(dest_dir, real_dest.as_deref(), src) {
            anyhow::bail!("cannot put a folder inside itself: {}", src.display());
        }
        if exists(&dst) {
            conflict_indices.push(plan.len());
            let (sm, dm) = (std::fs::symlink_metadata(src).ok(), std::fs::symlink_metadata(&dst).ok());
            if let Some(md) = &dm {
                replacements.insert((src.clone(), dst.clone()), (md.dev(), md.ino()));
            }
            conflicts.push(Conflict {
                src: src.clone(),
                dst: dst.clone(),
                src_dir: sm.as_ref().is_some_and(|m| m.is_dir()),
                dst_dir: dm.as_ref().is_some_and(|m| m.is_dir()),
                src_size: sm.as_ref().map_or(0, |m| m.len()),
                dst_size: dm.as_ref().map_or(0, |m| m.len()),
                src_time: sm.and_then(|m| m.modified().ok()),
                dst_time: dm.and_then(|m| m.modified().ok()),
            });
        }
        plan.push((src.clone(), dst));
    }
    // the conflicts in one question (no question asked: the existing items are replaced, as the shell would after asking)
    if !conflicts.is_empty() {
        let answers = match &tracker.ask {
            Some(ask) => match ask(&conflicts) {
                Some(a) => a,
                None => return Ok(false),
            },
            None => vec![Resolve::Replace; conflicts.len()],
        };
        // A conflict points at its original slot (issue 5636). Discard skipped slots only once
        // all the answers are applied so the remaining indices stay valid.
        let mut skip = vec![false; plan.len()];
        for ((c, r), i) in conflicts.iter().zip(answers).zip(conflict_indices) {
            // A file never takes the place of a folder, nor a folder that of a file: both are kept, as on Windows. The folder was
            // deleted for good before the copy began, also when the file to copy was in it (issue 8996).
            let r = if r == Resolve::Replace && c.mismatched() { Resolve::KeepBoth } else { r };
            let r = if c.src_dir && c.dst_dir { r } else { c.settled(r) };
            match r {
                // (a folder over a folder merges)
                Resolve::Replace => {}
                Resolve::Newer => {
                    newer_only.insert(c.src.clone());
                }
                Resolve::Skip => {
                    skip[i] = true;
                }
                Resolve::KeepBoth => {
                    replacements.remove(&plan[i]);
                    let name = c.dst.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    let next = numbering.entry((name.clone(), c.src_dir)).or_insert(2);
                    plan[i].1 = free_name(dest_dir, &name, c.src_dir, &kept_names, next);
                    kept_names.insert(plan[i].1.clone());
                }
                Resolve::As(name) => {
                    replacements.remove(&plan[i]);
                    plan[i].1 = dest_dir.join(name);
                }
            }
        }
        let mut skipped = skip.into_iter();
        plan.retain(|_| !skipped.next().unwrap());
    }

    // Two sources of one name must not end at one path: the second copy would write over the
    // first, and a move then deletes both sources (issue 2536). The first keeps the name; the
    // others are kept beside it, as "Keep both" does.
    // Borrow the final paths from the plan (issue 5636). A scan here did nearly 50 million
    // path comparisons before the first of 10,000 distinct files could be copied.
    let mut taken = HashSet::with_capacity(plan.len());
    for (src, dst) in plan.iter_mut() {
        if taken.contains(dst.as_path()) {
            let name = dst.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let is_dir = src.is_dir();
            let next = numbering.entry((name.clone(), is_dir)).or_insert(2);
            *dst = free_name(dest_dir, &name, is_dir, &taken, next);
        }
        taken.insert(dst.as_path());
    }
    drop(taken);

    // each item counted once, before the move: a rename changes nothing about the tree, so
    // the numbers are kept beside the plan instead of walking the destination again
    let mut totals = Totals::default();
    let measured: Vec<Totals> = plan
        .iter()
        .map(|(src, _)| {
            let mut one = Totals::default();
            measure(src, &mut one, &tracker.cancel);
            totals.items += one.items;
            totals.bytes += one.bytes;
            one
        })
        .collect();
    let mut run = Run { tracker, done_items: 0, total_items: totals.items, done_bytes: 0, total_bytes: totals.bytes, last_report: None, errors: Vec::new(), arrived: Vec::new(), newer_only: false, stayed: 0, buf: Vec::new(), verify_buf: Vec::new() };
    tracker.bytes.set(0, totals.bytes);
    (tracker.on_progress)(totals.items.max(1), 0, None);

    'items: for (item, counted) in plan.iter_mut().zip(&measured) {
        if run.cancelled() {
            return Ok(false);
        }
        let replace = replacements.remove(item);
        if let Err(e) = check_arrival(&item.0, &mut item.1, replace) {
            run.fail(&item.1, &e);
            continue;
        }
        let (src, dst) = &*item;
        if kind == Transfer::Move {
            // the same file system: a rename, at once (into an existing folder of the same name: merged below)
            if !dst.is_dir() || !src.is_dir() {
                // A file renamed over a file replaces it in one step on Linux, so a rename that
                // fails leaves the old file as it was.
                let moved = if replace.is_some() && exists(dst) { std::fs::rename(src, dst) } else { rename_new(src, dst) };
                match moved {
                    Ok(()) => {
                        run.drop_bytes(counted.bytes);
                        run.done_items = run.done_items.saturating_add(counted.items.saturating_sub(1));
                        run.step(dst);
                        tracker.results.lock().unwrap().push((src.clone(), dst.clone()));
                        continue;
                    }
                    Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {}
                    Err(e) => {
                        run.fail(src, &e);
                        continue;
                    }
                }
            }
        }
        // Open before writing so syncfs can report writeback errors from this copy.
        let move_dir = if kind == Transfer::Move {
            match std::fs::File::open(dest_dir) {
                Ok(dir) => Some(dir),
                Err(e) => {
                    run.fail(dest_dir, &e);
                    continue;
                }
            }
        } else {
            None
        };
        let before = run.errors.len();
        let merged = merges(src, dst);
        run.arrived.clear();
        run.newer_only = newer_only.contains(src);
        let mut copied = Vec::new();
        if !copy_tree(src, dst, &mut run, move_dir.is_some().then_some(&mut copied)) {
            return Ok(false);
        }
        if run.errors.len() != before {
            continue;
        }
        if let Some(dir) = move_dir {
            if let Err(e) = check_move_destination(&dir, dst) {
                run.fail(dst, &e);
                continue;
            }
            for (path, copy, version) in copied {
                if run.cancelled() {
                    return Ok(false);
                }
                if let Err(e) = version.remove(&path, &copy) {
                    run.fail(&path, &e);
                    continue 'items;
                }
            }
        }
        let mut results = tracker.results.lock().unwrap();
        if merged {
            results.append(&mut run.arrived);
        } else {
            results.push((src.clone(), dst.clone()));
        }
    }
    if !run.errors.is_empty() {
        anyhow::bail!("{} item(s) failed:\n{}", run.errors.len(), run.errors.join("\n"));
    }
    Ok(true)
}

// ---------------------------------------------------------------------------------------------------------------------
// Delete and trash
// ---------------------------------------------------------------------------------------------------------------------

fn delete_tree(p: &Path, run: &mut Run) -> bool {
    if run.cancelled() {
        return false;
    }
    let md = match std::fs::symlink_metadata(p) {
        Ok(m) => m,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                run.fail(p, &e);
            }
            return true;
        }
    };
    if md.is_dir() {
        // (nothing can be taken out of a read-only folder, and Go keeps its downloads in such ones: emptying the trash does the same)
        if md.mode() & 0o700 != 0o700 {
            let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(md.mode() & 0o7777 | 0o700));
        }
        if let Ok(rd) = std::fs::read_dir(p) {
            for e in rd.flatten() {
                if !delete_tree(&e.path(), run) {
                    return false;
                }
            }
        }
        if let Err(e) = std::fs::remove_dir(p) {
            run.fail(p, &e);
        }
    } else if let Err(e) = std::fs::remove_file(p) {
        run.fail(p, &e);
    } else {
        run.add_bytes(md.len());
    }
    run.step(p);
    true
}

/// The place in `p`, or `p` itself, where one of `mounts` is mounted.
fn mounted_in<'a>(p: &Path, mounts: &'a [crate::devices::Mount]) -> Option<&'a Path> {
    // (a link is deleted as a link, so only its folder is followed)
    let real = p.parent().and_then(|d| std::fs::canonicalize(d).ok()).zip(p.file_name()).map(|(d, n)| d.join(n));
    let p = real.as_deref().unwrap_or(p);
    mounts.iter().map(|m| m.point.as_path()).find(|m| m.starts_with(p))
}

pub fn delete_permanent(paths: &[PathBuf], tracker: &Tracker) -> anyhow::Result<bool> {
    let mounts = crate::devices::parse_mountinfo(&std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default());
    delete_all(paths, &mounts, tracker)
}

fn delete_all(paths: &[PathBuf], mounts: &[crate::devices::Mount], tracker: &Tracker) -> anyhow::Result<bool> {
    let mut totals = Totals::default();
    for p in paths {
        if mounted_in(p, mounts).is_none() {
            measure(p, &mut totals, &tracker.cancel);
        }
    }
    let mut run = Run { tracker, done_items: 0, total_items: totals.items, done_bytes: 0, total_bytes: totals.bytes, last_report: None, errors: Vec::new(), arrived: Vec::new(), newer_only: false, stayed: 0, buf: Vec::new(), verify_buf: Vec::new() };
    for p in paths {
        if run.cancelled() {
            return Ok(false);
        }
        // Nothing of such a folder is deleted: the walk went on into the other drive and emptied that too (issue 9017).
        if let Some(place) = mounted_in(p, mounts) {
            run.fail(p, &std::io::Error::other(format!("another drive is mounted at {}; eject it first", place.display())));
            continue;
        }
        if !delete_tree(p, &mut run) {
            return Ok(false);
        }
    }
    if !run.errors.is_empty() {
        anyhow::bail!("{} item(s) could not be deleted:\n{}", run.errors.len(), run.errors.join("\n"));
    }
    Ok(true)
}

/// Moves `paths` into `trash` (rf-core's freedesktop implementation), reporting each one like
/// [`delete_permanent`] does and remembering where each went in `tracker.results` (the undo record).
fn trash_into(trash: &rf_core::freedesktop_trash::Trash, paths: &[PathBuf], tracker: &Tracker) -> anyhow::Result<bool> {
    // each path counted once: the per-path numbers are kept for the progress steps below
    let mut totals = Totals::default();
    let measured: Vec<Totals> = paths
        .iter()
        .map(|p| {
            let mut one = Totals::default();
            measure(p, &mut one, &tracker.cancel);
            totals.items += one.items;
            totals.bytes += one.bytes;
            one
        })
        .collect();
    let mut run = Run { tracker, done_items: 0, total_items: totals.items, done_bytes: 0, total_bytes: totals.bytes, last_report: None, errors: Vec::new(), arrived: Vec::new(), newer_only: false, stayed: 0, buf: Vec::new(), verify_buf: Vec::new() };
    tracker.bytes.set(0, totals.bytes);
    (tracker.on_progress)(totals.items.max(1), 0, None);
    for (p, one) in paths.iter().zip(&measured) {
        if run.cancelled() {
            return Ok(false);
        }
        // one path at a time: the operation can be cancelled between two of them
        match trash.trash(std::slice::from_ref(p)).pop() {
            Some((_, Ok(dest))) => {
                tracker.results.lock().unwrap().push((p.clone(), dest));
                run.done_items = run.done_items.saturating_add(one.items.saturating_sub(1));
                run.add_bytes(one.bytes);
                run.step(p);
            }
            Some((_, Err(e))) => {
                run.fail(p, &e);
                run.step(p);
            }
            None => {}
        }
    }
    if !run.errors.is_empty() {
        anyhow::bail!("{} item(s) could not be moved to the trash:\n{}", run.errors.len(), run.errors.join("\n"));
    }
    Ok(true)
}

pub fn delete_tracked(paths: &[PathBuf], permanent: bool, tracker: &Tracker) -> anyhow::Result<bool> {
    if permanent {
        return delete_permanent(paths, tracker);
    }
    let Some(trash) = rf_core::freedesktop_trash::Trash::from_env() else {
        anyhow::bail!("no home folder: the trash cannot be found");
    };
    trash_into(&trash, paths, tracker)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn tracker() -> Tracker {
        Tracker::new(Box::new(|_, _, _| {}), Arc::new(Default::default()))
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rf-linux-ops-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn xattr(path: &Path, set: Option<&[u8]>) -> Option<Vec<u8>> {
        use std::os::unix::ffi::OsStrExt;
        let (path, name) = (std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap(), c"user.xdg.comment");
        let mut buf = [0u8; 256];
        // SAFETY: both names are C strings, and each buffer is given with its own length.
        let n = unsafe {
            if let Some(v) = set
                && libc::setxattr(path.as_ptr(), name.as_ptr(), v.as_ptr().cast(), v.len(), 0) != 0
            {
                return None;
            }
            libc::getxattr(path.as_ptr(), name.as_ptr(), buf.as_mut_ptr().cast(), buf.len())
        };
        (n >= 0).then(|| buf[..n as usize].to_vec())
    }

    /// The comment and the tags other file managers give a file, and the address a browser notes on a download, are extended attributes.
    #[test]
    fn a_copy_keeps_the_comment_of_a_file_and_of_a_folder() {
        let d = scratch("xattrs");
        std::fs::create_dir(d.join("out")).unwrap();
        std::fs::create_dir(d.join("trip")).unwrap();
        std::fs::write(d.join("trip/photo.jpg"), "x").unwrap();
        std::fs::write(d.join("trip/locked.txt"), "l").unwrap();
        // (the temp folder can be on a file system that has none)
        std::fs::write(d.join("trip/notes.txt"), "n").unwrap();
        if xattr(&d.join("trip/notes.txt"), Some(b"from the beach")).is_none() || xattr(&d.join("trip"), Some(b"summer")).is_none() {
            let _ = std::fs::remove_dir_all(&d);
            return;
        }
        xattr(&d.join("trip/locked.txt"), Some(b"read-only")).unwrap();
        std::fs::set_permissions(d.join("trip/locked.txt"), std::fs::Permissions::from_mode(0o444)).unwrap();
        assert!(transfer(Transfer::Copy, &[d.join("trip")], &d.join("out"), &tracker()).unwrap());
        assert_eq!(xattr(&d.join("out/trip/notes.txt"), None).as_deref(), Some(&b"from the beach"[..]));
        assert_eq!(xattr(&d.join("out/trip/locked.txt"), None).as_deref(), Some(&b"read-only"[..]));
        assert_eq!(xattr(&d.join("out/trip"), None).as_deref(), Some(&b"summer"[..]));
        assert_eq!(xattr(&d.join("out/trip/photo.jpg"), None), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Issue 6006: a file of several write-behind windows and a bit more arrives whole.
    #[test]
    fn a_file_longer_than_the_write_behind_windows_arrives_whole() {
        let d = scratch("behind6006");
        std::fs::create_dir(d.join("out")).unwrap();
        let data: Vec<u8> = (0..(WriteBehind::WINDOW * 3 + 12_345) as u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
        std::fs::write(d.join("big"), &data).unwrap();
        assert!(transfer(Transfer::Copy, &[d.join("big")], &d.join("out"), &tracker()).unwrap());
        assert!(std::fs::read(d.join("out/big")).unwrap() == data);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Issue 6006: a place that cannot be synced in parts is no failed copy, and is asked only once.
    #[test]
    fn write_behind_gives_up_quietly_where_there_is_no_such_call() {
        let null = std::fs::OpenOptions::new().write(true).open("/dev/null").unwrap();
        let mut behind = WriteBehind::new();
        behind.follow(&null, WriteBehind::WINDOW * 3).unwrap();
        assert!(!behind.works);
    }

    /// 64 MB long with 2 MB of data in it: at the start, across the end of a read, and followed by a gap up to the end.
    fn file_with_gaps(path: &Path) -> Vec<u8> {
        use std::io::{Seek, SeekFrom};
        let mut data = vec![0u8; 64 << 20];
        let mut f = std::fs::File::create(path).unwrap();
        for (at, len) in [(0, 1 << 20), ((20 << 20) + 4096, 512 << 10), ((40 << 20) - (256 << 10), 512 << 10)] {
            for (i, b) in data[at..at + len].iter_mut().enumerate() {
                *b = (i % 251) as u8 + 1;
            }
            f.seek(SeekFrom::Start(at as u64)).unwrap();
            f.write_all(&data[at..at + len]).unwrap();
        }
        f.set_len(data.len() as u64).unwrap();
        f.sync_all().unwrap();
        data
    }

    fn space_taken(path: &Path) -> u64 {
        std::fs::metadata(path).unwrap().blocks() * 512
    }

    #[test]
    fn a_copied_disk_image_takes_no_more_space_than_the_original() {
        let d = scratch("gaps-copy");
        std::fs::create_dir(d.join("out")).unwrap();
        let data = file_with_gaps(&d.join("disk.img"));
        let t = tracker();
        assert!(transfer(Transfer::Copy, &[d.join("disk.img")], &d.join("out"), &t).unwrap());
        assert!(std::fs::read(d.join("out/disk.img")).unwrap() == data, "the copy reads the same");
        // (a temp folder that cannot hold gaps has none to keep)
        if space_taken(&d.join("disk.img")) < 8 << 20 {
            let space = space_taken(&d.join("out/disk.img"));
            assert!(space < 8 << 20, "2 MB of data took {space} bytes");
            let (done, total) = t.bytes.get();
            assert!(done == total && done < 8 << 20, "gaps count as copied bytes: {done} of {total}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A folder merged into one of the same name is copied and then removed, as a move to another drive is.
    #[test]
    fn a_moved_disk_image_arrives_whole_before_the_original_goes() {
        let d = scratch("gaps-move");
        std::fs::create_dir_all(d.join("vm")).unwrap();
        std::fs::create_dir_all(d.join("out/vm")).unwrap();
        let data = file_with_gaps(&d.join("vm/disk.img"));
        assert!(transfer(Transfer::Move, &[d.join("vm")], &d.join("out"), &tracker()).unwrap());
        assert!(std::fs::read(d.join("out/vm/disk.img")).unwrap() == data);
        assert!(!d.join("vm").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn an_empty_disk_image_keeps_its_length() {
        let d = scratch("gaps-only");
        std::fs::create_dir(d.join("out")).unwrap();
        std::fs::File::create(d.join("new.img")).unwrap().set_len(5 << 20).unwrap();
        assert!(transfer(Transfer::Copy, &[d.join("new.img")], &d.join("out"), &tracker()).unwrap());
        assert!(std::fs::read(d.join("out/new.img")).unwrap() == vec![0u8; 5 << 20]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn copy_into_same_folder_keeps_both() {
        let d = scratch("same");
        std::fs::write(d.join("a.txt"), b"x").unwrap();
        let t = tracker();
        assert!(transfer(Transfer::Copy, &[d.join("a.txt")], &d, &t).unwrap());
        assert_eq!(std::fs::read(d.join("a (2).txt")).unwrap(), b"x");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Issue 5266: Undo of a move that kept both gives the item its own name back.
    #[test]
    fn an_item_arrives_under_the_name_asked_for() {
        let d = scratch("names5266");
        std::fs::create_dir(d.join("out")).unwrap();
        std::fs::write(d.join("photo (2).jpg"), b"mine").unwrap();
        let t = tracker();
        t.names.lock().unwrap().insert(d.join("photo (2).jpg"), "photo.jpg".into());
        assert!(transfer(Transfer::Move, &[d.join("photo (2).jpg")], &d.join("out"), &t).unwrap());
        assert_eq!(std::fs::read(d.join("out/photo.jpg")).unwrap(), b"mine");
        assert!(!d.join("photo (2).jpg").exists() && !d.join("out/photo (2).jpg").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn copy_and_move_a_tree_with_a_link() {
        let d = scratch("tree");
        std::fs::create_dir_all(d.join("src/inner")).unwrap();
        std::fs::write(d.join("src/inner/f"), b"hello").unwrap();
        std::os::unix::fs::symlink("inner/f", d.join("src/link")).unwrap();
        std::fs::create_dir(d.join("out")).unwrap();
        let t = tracker();
        assert!(transfer(Transfer::Copy, &[d.join("src")], &d.join("out"), &t).unwrap());
        assert_eq!(std::fs::read(d.join("out/src/inner/f")).unwrap(), b"hello");
        assert_eq!(std::fs::read_link(d.join("out/src/link")).unwrap(), PathBuf::from("inner/f"));
        assert_eq!(t.results.lock().unwrap().len(), 1);
        std::fs::create_dir(d.join("moved")).unwrap();
        assert!(transfer(Transfer::Move, &[d.join("src")], &d.join("moved"), &tracker()).unwrap());
        assert!(!d.join("src").exists());
        assert!(d.join("moved/src/inner/f").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Issue 1292: a move inside one file system is a rename, so no byte goes through the engine.
    /// Counting them as done at once makes the speed read as gigabytes a second.
    #[test]
    fn a_move_by_rename_reports_no_bytes_arriving_at_once() {
        let d = scratch("rename-bytes");
        std::fs::create_dir(d.join("out")).unwrap();
        std::fs::write(d.join("big.bin"), vec![0u8; 2 * 1024 * 1024]).unwrap();
        let t = tracker();
        assert!(transfer(Transfer::Move, &[d.join("big.bin")], &d.join("out"), &t).unwrap());
        assert!(d.join("out/big.bin").exists());
        let (done, total) = t.bytes.get();
        assert_eq!((done, total), (0, 0), "a rename writes nothing: neither the speed nor the bytes left may count it");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The destination is a link to the folder the items are in already.
    #[test]
    fn a_folder_moved_to_where_it_is_through_a_link_stays() {
        let d = scratch("through-link");
        std::fs::create_dir_all(d.join("docs/work")).unwrap();
        std::fs::write(d.join("docs/work/a.txt"), b"mine").unwrap();
        std::os::unix::fs::symlink(d.join("docs"), d.join("link")).unwrap();
        assert!(transfer(Transfer::Move, &[d.join("docs/work")], &d.join("link"), &tracker()).unwrap());
        assert_eq!(std::fs::read(d.join("docs/work/a.txt")).unwrap(), b"mine");
        // a copy keeps both, as it does in the folder itself
        assert!(transfer(Transfer::Copy, &[d.join("docs/work")], &d.join("link"), &tracker()).unwrap());
        assert_eq!(std::fs::read(d.join("docs/work (2)/a.txt")).unwrap(), b"mine");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn conflicts_are_asked_and_skip_is_kept() {
        let d = scratch("conflict");
        std::fs::create_dir(d.join("out")).unwrap();
        std::fs::write(d.join("a"), b"new").unwrap();
        std::fs::write(d.join("out/a"), b"old").unwrap();
        let mut t = tracker();
        t.ask = Some(Box::new(|c| {
            assert_eq!(c.len(), 1);
            Some(vec![Resolve::Skip])
        }));
        assert!(transfer(Transfer::Copy, &[d.join("a")], &d.join("out"), &t).unwrap());
        assert_eq!(std::fs::read(d.join("out/a")).unwrap(), b"old");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_folder_is_not_copied_into_itself_through_a_link() {
        let d = scratch("into-itself");
        std::fs::create_dir_all(d.join("docs/sub")).unwrap();
        std::os::unix::fs::symlink(d.join("docs/sub"), d.join("link")).unwrap();
        assert!(transfer(Transfer::Copy, &[d.join("docs")], &d.join("link"), &tracker()).is_err());
        assert_eq!(std::fs::read_dir(d.join("docs/sub")).unwrap().count(), 0, "nothing was copied");
        // the link itself is a small file: it may go into the folder it leads to
        assert!(transfer(Transfer::Copy, &[d.join("link")], &d.join("docs/sub"), &tracker()).unwrap());
        assert!(d.join("docs/sub/link").is_symlink());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_conflict_kept_under_a_typed_name_leaves_the_old_file() {
        let d = scratch("as");
        std::fs::create_dir(d.join("out")).unwrap();
        std::fs::write(d.join("a"), b"new").unwrap();
        std::fs::write(d.join("out/a"), b"old").unwrap();
        let mut t = tracker();
        t.ask = Some(Box::new(|_| Some(vec![Resolve::As("b".into())])));
        assert!(transfer(Transfer::Move, &[d.join("a")], &d.join("out"), &t).unwrap());
        assert_eq!(std::fs::read(d.join("out/a")).unwrap(), b"old");
        assert_eq!(std::fs::read(d.join("out/b")).unwrap(), b"new");
        assert!(!d.join("a").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A generated name can itself be the name of a selected file (issue 2536).
    #[test]
    fn keep_both_respects_a_suffix_reserved_earlier_in_the_plan() {
        let d = scratch("planned-suffix");
        for dir in ["left", "right", "out"] {
            std::fs::create_dir(d.join(dir)).unwrap();
        }
        let files = [d.join("left/a.txt"), d.join("left/a (2).txt"), d.join("right/a.txt")];
        for (i, path) in files.iter().enumerate() {
            std::fs::write(path, [i as u8]).unwrap();
        }
        let t = tracker();
        assert!(transfer(Transfer::Copy, &files, &d.join("out"), &t).unwrap());
        for (i, name) in ["a.txt", "a (2).txt", "a (3).txt"].iter().enumerate() {
            assert_eq!(std::fs::read(d.join("out").join(name)).unwrap(), [i as u8]);
        }
        assert_eq!(t.results.lock().unwrap().len(), files.len());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_file_with_a_very_long_name_is_copied() {
        let d = scratch("long");
        std::fs::create_dir(d.join("out")).unwrap();
        for name in ["a".repeat(255), format!("{}.txt", "文".repeat(83))] {
            std::fs::write(d.join(&name), b"x").unwrap();
            transfer(Transfer::Copy, &[d.join(&name)], &d.join("out"), &tracker()).unwrap();
            assert_eq!(std::fs::read(d.join("out").join(&name)).unwrap(), b"x");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn quick_rejects_a_short_copy_and_full_also_catches_a_changed_byte() {
        let d = scratch("verify-copy");
        let out = d.join("out");
        std::fs::create_dir(&out).unwrap();
        std::fs::write(d.join("a"), b"abc").unwrap();
        for (mode, bytes, accepted) in [
            (Verify::Off, &b"abc"[..], true),
            (Verify::Quick, b"a", false),
            (Verify::Quick, b"abd", true),
            (Verify::Full, b"abd", false),
            (Verify::Full, b"abc", true),
        ] {
            std::fs::write(out.join("a"), b"old").unwrap();
            let part = out.join(".a.rf-part");
            let mut t = tracker();
            // Change the copy after the write, before the engine sets the original date.
            t.on_progress = Box::new(move |_, done, name| {
                if done == 0 && name.as_deref() == Some("a") {
                    std::fs::write(&part, bytes).unwrap();
                }
            });
            t.set_verify(mode);
            let result = transfer(Transfer::Copy, &[d.join("a")], &out, &t);
            assert_eq!(matches!(result, Ok(true)), accepted, "{mode:?} {bytes:?}");
            assert_eq!(t.failures.lock().unwrap().len(), usize::from(!accepted));
            assert_eq!(t.results.lock().unwrap().len(), usize::from(accepted));
            assert_eq!(std::fs::read(out.join("a")).unwrap(), if accepted { bytes } else { b"old" });
            assert!(!out.join(".a.rf-part").exists());
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn quick_rejects_a_source_edited_while_copying() {
        let d = scratch("verify-source");
        let src = d.join("a");
        std::fs::write(&src, b"abc").unwrap();
        let edit = src.clone();
        let mut t = tracker();
        t.set_verify(Verify::Quick);
        t.on_progress = Box::new(move |_, done, name| {
            if done == 0 && name.as_deref() == Some("a") {
                std::fs::write(&edit, b"new").unwrap();
                std::fs::File::open(&edit).unwrap().set_modified(std::time::UNIX_EPOCH).unwrap();
            }
        });
        assert!(transfer(Transfer::Copy, std::slice::from_ref(&src), &d.join("out"), &t).is_err());
        assert_eq!(std::fs::read(src).unwrap(), b"new");
        assert!(!d.join("out/a").exists());
        assert!(!d.join("out/.a.rf-part").exists());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_failed_or_cancelled_check_keeps_both_files_during_a_move() {
        let d = scratch("verify-move");
        // A folder merge copies and then removes the source even on one filesystem.
        let src = d.join("folder");
        let dst = d.join("out/folder");
        std::fs::create_dir(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        let data = vec![7u8; (1 << 20) + 1];
        std::fs::write(src.join("a"), &data).unwrap();
        std::fs::write(dst.join("a"), b"old").unwrap();
        for cancel in [false, true] {
            let mut t = tracker();
            let stop = t.cancel.clone();
            let part = dst.join(".a.rf-part");
            t.on_progress = Box::new(move |_, _, name| {
                if name.as_deref() == Some(crate::fastcopy::VERIFYING) {
                    if cancel {
                        stop.store(true, Ordering::Relaxed);
                    } else {
                        use std::os::unix::fs::FileExt;
                        let file = std::fs::File::options().write(true).open(&part).unwrap();
                        file.write_all_at(&[8], 1 << 20).unwrap();
                    }
                }
            });
            t.set_verify(Verify::Full);
            let result = transfer(Transfer::Move, std::slice::from_ref(&src), &d.join("out"), &t);
            if cancel { assert!(matches!(result, Ok(false))) } else { assert!(result.is_err()) }
            assert!(t.results.lock().unwrap().is_empty());
            assert_eq!(std::fs::read(src.join("a")).unwrap(), data);
            assert_eq!(std::fs::read(dst.join("a")).unwrap(), b"old");
            assert!(!dst.join(".a.rf-part").exists());
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    /// One file deleted, or cut short, in the folder it was moved into before the move ended: its original stays.
    #[test]
    fn a_move_keeps_the_original_of_a_file_lost_at_the_destination() {
        for cut in [false, true] {
            let d = scratch("lost-child");
            let (src, dst) = (d.join("folder"), d.join("out/folder"));
            std::fs::create_dir(&src).unwrap();
            std::fs::create_dir_all(&dst).unwrap();
            for name in ["a", "b"] {
                std::fs::write(src.join(name), name.repeat(8)).unwrap();
            }
            let lost = dst.join("a");
            let t = Tracker::new(Box::new(move |total, done, _| {
                if done == total {
                    if cut { std::fs::write(&lost, b"a").unwrap() } else { std::fs::remove_file(&lost).unwrap() }
                }
            }), Arc::new(Default::default()));
            assert!(transfer(Transfer::Move, std::slice::from_ref(&src), &d.join("out"), &t).is_err());
            assert_eq!(std::fs::read(src.join("a")).unwrap(), b"aaaaaaaa", "cut: {cut}");
            assert_eq!(std::fs::read(dst.join("b")).unwrap(), b"bbbbbbbb");
            std::fs::remove_dir_all(d).unwrap();
        }
    }

    /// A directory merge takes the copy-and-remove path even on one filesystem.
    #[test]
    fn a_move_keeps_the_source_if_the_destination_disappears_after_copying() {
        let d = scratch("lost-destination");
        let src = d.join("folder");
        let dst = d.join("out/folder");
        std::fs::create_dir(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("a"), b"original").unwrap();
        let t = Tracker::new(Box::new(move |total, done, _| {
            if done == total {
                std::fs::remove_dir_all(&dst).unwrap();
            }
        }), Arc::new(Default::default()));
        assert!(transfer(Transfer::Move, std::slice::from_ref(&src), &d.join("out"), &t).is_err());
        assert_eq!(std::fs::read(src.join("a")).unwrap(), b"original");
        assert!(t.results.lock().unwrap().is_empty());
        assert_eq!(t.failures.lock().unwrap().len(), 1);
        std::fs::remove_dir_all(d).unwrap();
    }

    /// An unplug can leave a part behind. Another copy can also be using one (issue 5632).
    #[test]
    fn retrying_a_copy_preserves_occupied_part_names() {
        let d = scratch("retry-part");
        let out = d.join("out");
        std::fs::create_dir(&out).unwrap();
        let src = d.join("a");
        std::fs::write(&src, b"new").unwrap();
        std::fs::write(out.join(".a.rf-part"), b"interrupted").unwrap();
        std::fs::write(out.join(".a.1.rf-part"), b"busy").unwrap();
        let t = tracker();
        assert!(transfer(Transfer::Copy, std::slice::from_ref(&src), &out, &t).unwrap());
        assert_eq!(std::fs::read(out.join("a")).unwrap(), b"new");
        assert_eq!(std::fs::read(out.join(".a.rf-part")).unwrap(), b"interrupted");
        assert_eq!(std::fs::read(out.join(".a.1.rf-part")).unwrap(), b"busy");
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 3);
        assert_eq!(*t.results.lock().unwrap(), [(src, out.join("a"))]);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn cancelling_a_retry_removes_only_its_own_part() {
        let d = scratch("cancel-retry");
        let out = d.join("out");
        std::fs::create_dir(&out).unwrap();
        let src = d.join("a");
        std::fs::write(&src, b"new").unwrap();
        std::fs::write(out.join("a"), b"previous").unwrap();
        std::os::unix::fs::symlink("a", out.join(".a.rf-part")).unwrap();
        let mut t = tracker();
        let cancel = t.cancel.clone();
        t.on_progress = Box::new(move |_, _, name| {
            if name.is_some() {
                cancel.store(true, Ordering::Relaxed);
            }
        });
        assert!(!transfer(Transfer::Copy, std::slice::from_ref(&src), &out, &t).unwrap());
        assert_eq!(std::fs::read(src).unwrap(), b"new");
        assert_eq!(std::fs::read(out.join("a")).unwrap(), b"previous");
        assert_eq!(std::fs::read_link(out.join(".a.rf-part")).unwrap(), Path::new("a"));
        assert_eq!(std::fs::read_dir(out).unwrap().count(), 2);
        assert!(t.results.lock().unwrap().is_empty());
        std::fs::remove_dir_all(d).unwrap();
    }

    /// A copy that stops half way left its hidden ".rf-part" file behind, which nobody saw taking up the room.
    #[test]
    fn a_copy_that_fails_leaves_no_hidden_file() {
        let d = scratch("leftover");
        std::fs::create_dir(d.join("out")).unwrap();
        // (a file that can be opened, but gives an error when it is read from its start)
        let t = tracker();
        assert!(transfer(Transfer::Copy, &[PathBuf::from("/proc/self/mem")], &d.join("out"), &t).is_err());
        assert_eq!(std::fs::read_dir(d.join("out")).unwrap().count(), 0);
        assert!(t.results.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// GVfs refuses a file's permissions on an SMB share and a phone, and every copy to them failed.
    #[test]
    fn a_copy_arrives_where_permissions_cannot_be_set() {
        let d = scratch("no-permissions");
        let src = d.join("a.txt");
        std::fs::write(&src, b"hello").unwrap();
        // (this thread's name: a file that can be written, on a file system that lets no one change permissions)
        let name = Path::new("/proc/thread-self/comm");
        let to = std::fs::OpenOptions::new().write(true).open(name).unwrap();
        assert!(to.set_permissions(std::fs::Permissions::from_mode(0o644)).is_err());
        let t = tracker();
        let mut run = Run { tracker: &t, done_items: 0, total_items: 1, done_bytes: 0, total_bytes: 5, last_report: None, errors: Vec::new(), arrived: Vec::new(), newer_only: false, stayed: 0, buf: Vec::new(), verify_buf: Vec::new() };
        let md = std::fs::metadata(&src).unwrap();
        assert!(write_part(&src, std::fs::File::open(&src).unwrap(), to, &md, &mut run, Verify::Off).unwrap());
        assert_eq!(std::fs::read(name).unwrap(), b"hello\n");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A move to another disk removes the original after the copy, so a write that failed at the end must not pass for one that worked.
    #[test]
    fn only_a_missing_sync_call_is_let_pass() {
        let says = |code| reached_the_disk(Err(std::io::Error::from_raw_os_error(code)));
        for full_or_broken in [libc::EIO, libc::ENOSPC, libc::EDQUOT] {
            assert_eq!(says(full_or_broken).unwrap_err().raw_os_error(), Some(full_or_broken));
        }
        for no_such_call in [libc::EINVAL, libc::ENOSYS, libc::EOPNOTSUPP] {
            assert!(says(no_such_call).is_ok());
        }
        assert!(reached_the_disk(Ok(())).is_ok());
    }

    #[test]
    fn moving_siblings_with_a_common_prefix_keeps_both() {
        let d = scratch("move-prefix");
        std::fs::create_dir_all(d.join("a/inner")).unwrap();
        std::fs::write(d.join("ab"), b"neighbour").unwrap();
        std::fs::write(d.join("a/inner/item"), b"inside").unwrap();
        let items = [d.join("a/inner/item"), d.join("ab"), d.join("a")];
        let t = tracker();
        assert!(transfer(Transfer::Move, &items, &d.join("out"), &t).unwrap());
        assert_eq!(std::fs::read(d.join("out/ab")).unwrap(), b"neighbour");
        assert_eq!(std::fs::read(d.join("out/a/inner/item")).unwrap(), b"inside");
        assert_eq!(t.results.lock().unwrap().len(), 2);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_private_item_is_private_while_it_is_copied() {
        let d = scratch("private");
        std::fs::create_dir_all(d.join("secret")).unwrap();
        std::fs::create_dir(d.join("out")).unwrap();
        std::fs::write(d.join("secret/key"), vec![1u8; 2 << 20]).unwrap();
        std::fs::set_permissions(d.join("secret/key"), std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::set_permissions(d.join("secret"), std::fs::Permissions::from_mode(0o700)).unwrap();
        // the permissions of the folder and of the file being written, as each report finds them
        let seen = Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
        let (modes, out) = (seen.clone(), d.join("out/secret"));
        let t = Tracker::new(
            Box::new(move |_, _, _| {
                for p in [out.clone(), out.join(".key.rf-part")] {
                    if let Ok(m) = std::fs::metadata(&p) {
                        modes.lock().unwrap().insert((m.is_dir(), m.mode() & 0o777));
                    }
                }
            }),
            Arc::new(Default::default()),
        );
        // (slow enough that the second piece of the file is reported on its own)
        t.limit.store(8 << 20, Ordering::Relaxed);
        assert!(transfer(Transfer::Copy, &[d.join("secret")], &d.join("out"), &t).unwrap());
        assert_eq!(seen.lock().unwrap().iter().copied().collect::<Vec<_>>(), [(false, 0o600), (true, 0o700)]);
        assert_eq!(std::fs::metadata(d.join("out/secret/key")).unwrap().mode() & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn conflict_choices_stay_with_their_files_when_a_row_is_skipped() {
        let d = scratch("mixed-conflicts");
        let out = d.join("out");
        std::fs::create_dir(&out).unwrap();
        let paths: Vec<_> = ["a", "b", "c", "d", "e"].iter().map(|p| d.join(p)).collect();
        for p in &paths { std::fs::write(p, p.file_name().unwrap().as_encoded_bytes()).unwrap(); }
        for name in ["a", "c", "d", "e"] { std::fs::write(out.join(name), b"old").unwrap(); }
        let mut t = tracker();
        t.ask = Some(Box::new(|cs| {
            assert_eq!(cs.len(), 4);
            Some(vec![Resolve::Skip, Resolve::KeepBoth, Resolve::As("renamed".into()), Resolve::Replace])
        }));
        assert!(transfer(Transfer::Copy, &paths, &out, &t).unwrap());
        for name in ["a", "c", "d"] { assert_eq!(std::fs::read(out.join(name)).unwrap(), b"old"); }
        for (name, text) in [("b", "b"), ("c (2)", "c"), ("renamed", "d"), ("e", "e")] {
            assert_eq!(std::fs::read(out.join(name)).unwrap(), text.as_bytes());
        }
        assert_eq!(t.results.lock().unwrap().len(), 4);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_pipe_in_a_folder_does_not_hold_the_copy_up() {
        use std::os::unix::ffi::OsStrExt;
        let d = scratch("pipe");
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::create_dir(d.join("out")).unwrap();
        std::fs::write(d.join("src/a.txt"), b"x").unwrap();
        let pipe = std::ffi::CString::new(d.join("src/pipe").as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        let (src, out) = (d.join("src"), d.join("out"));
        std::thread::spawn(move || tx.send(transfer(Transfer::Move, &[src], &out, &tracker()).map_err(|e| e.to_string())));
        // (a move inside one file system is a rename, and takes the pipe along)
        assert_eq!(rx.recv_timeout(Duration::from_secs(20)), Ok(Ok(true)));
        let (tx, rx) = std::sync::mpsc::channel();
        let (src, out) = (d.join("out/src"), d.join("copy"));
        std::thread::spawn(move || tx.send(transfer(Transfer::Copy, &[src], &out, &tracker()).map_err(|e| e.to_string())));
        let said = rx.recv_timeout(Duration::from_secs(20)).expect("the copy waits on the pipe").unwrap_err();
        assert!(said.contains("pipe"), "{said}");
        assert_eq!(std::fs::read(d.join("copy/src/a.txt")).unwrap(), b"x", "the rest is copied");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A copied folder got the day it was copied on, though the files in it kept theirs; so did one moved to another drive.
    #[test]
    fn a_copied_folder_keeps_its_date() {
        let d = scratch("folder-date");
        std::fs::create_dir_all(d.join("a/sub")).unwrap();
        std::fs::create_dir_all(d.join("out")).unwrap();
        std::fs::write(d.join("a/sub/f"), b"x").unwrap();
        let old = std::time::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
        let date = |p: &Path| std::fs::metadata(p).unwrap().modified().unwrap();
        for p in ["a/sub", "a"] {
            std::fs::File::open(d.join(p)).unwrap().set_modified(old).unwrap();
        }
        assert!(transfer(Transfer::Copy, &[d.join("a")], &d.join("out"), &tracker()).unwrap());
        assert_eq!((date(&d.join("out/a")), date(&d.join("out/a/sub"))), (old, old));
        // merged into a folder that is there: that one is not given another's date
        std::fs::write(d.join("a/new"), b"x").unwrap();
        std::fs::File::open(d.join("a")).unwrap().set_modified(old).unwrap();
        assert!(transfer(Transfer::Copy, &[d.join("a")], &d.join("out"), &tracker()).unwrap());
        assert!(date(&d.join("out/a")) > old);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Issue 9017: the files of a stick mounted in the folder were deleted with it.
    #[test]
    fn a_folder_with_another_drive_in_it_is_not_deleted() {
        let d = std::fs::canonicalize(scratch("mounted")).unwrap();
        std::fs::create_dir_all(d.join("work/a stick")).unwrap();
        std::fs::create_dir_all(d.join("work 2")).unwrap();
        std::fs::write(d.join("work/a stick/photo"), b"x").unwrap();
        std::fs::write(d.join("work/mine"), b"x").unwrap();
        std::os::unix::fs::symlink(d.join("work"), d.join("link")).unwrap();
        let line = format!("50 27 8:17 / {} rw - ext4 /dev/sdb1 rw", d.join("work/a stick").display().to_string().replace("a stick", "a\\040stick"));
        let mounts = crate::devices::parse_mountinfo(&line);
        let t = tracker();
        let all = [d.join("work"), d.join("work/a stick"), d.join("work 2"), d.join("link")];
        let e = delete_all(&all, &mounts, &t).unwrap_err().to_string();
        assert!(e.contains("another drive"), "{e}");
        assert!(d.join("work/a stick/photo").exists() && d.join("work/mine").exists());
        assert!(!d.join("work 2").exists() && !exists(&d.join("link")), "the others go, and a link to such a folder too");
        assert_eq!(t.failures.lock().unwrap().len(), 2);
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Issue 9014: the old file went before the link was made.
    #[test]
    fn a_link_takes_the_place_of_a_file_in_one_step() {
        let d = scratch("link-over");
        std::fs::create_dir(d.join("out")).unwrap();
        std::os::unix::fs::symlink("somewhere", d.join("x")).unwrap();
        std::fs::write(d.join("out/x"), b"old").unwrap();
        // (a part another copy left keeps its name)
        std::fs::write(d.join("out/.x.rf-part"), b"part").unwrap();
        let mut t = tracker();
        t.ask = Some(Box::new(|c| Some(vec![Resolve::Replace; c.len()])));
        assert!(transfer(Transfer::Copy, &[d.join("x")], &d.join("out"), &t).unwrap());
        assert_eq!(std::fs::read_link(d.join("out/x")).unwrap(), Path::new("somewhere"));
        assert_eq!(std::fs::read(d.join("out/.x.rf-part")).unwrap(), b"part");
        assert_eq!(std::fs::read_dir(d.join("out")).unwrap().count(), 2, "no part of ours is left");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn delete_permanent_removes_a_tree() {
        let d = scratch("del");
        std::fs::create_dir_all(d.join("x/y")).unwrap();
        std::fs::write(d.join("x/y/z"), b"1").unwrap();
        assert!(delete_permanent(&[d.join("x")], &tracker()).unwrap());
        assert!(!d.join("x").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Go keeps its downloads in read-only folders. (Root can delete anything, so this says something only as another user.)
    #[test]
    fn read_only_folders_are_deleted_and_a_link_in_them_is_not_followed() {
        let d = scratch("delete-read-only");
        let mode = |p: &Path, m: u32| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        let (module, outside) = (d.join("mod"), d.join("outside"));
        std::fs::create_dir_all(module.join("sub")).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("kept.txt"), "kept").unwrap();
        std::fs::write(module.join("sub/a.go"), "a").unwrap();
        std::os::unix::fs::symlink(&outside, module.join("link")).unwrap();
        for p in [&module.join("sub"), &module, &outside] {
            mode(p, 0o555);
        }
        let done = delete_permanent(&[module.clone()], &tracker());
        let left = std::fs::metadata(&outside).unwrap().mode() & 0o777;
        mode(&outside, 0o755);
        assert!(done.unwrap());
        assert!(!exists(&module));
        assert_eq!(left, 0o555, "a folder the link leads to keeps its permissions");
        assert!(outside.join("kept.txt").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn keep_both_numbering_resumes_where_it_left_off() {
        let d = scratch("numbering");
        std::fs::write(d.join("report.txt"), b"x").unwrap();
        std::fs::write(d.join("report (2).txt"), b"x").unwrap();
        let mut next = 2;
        let mut taken: HashSet<PathBuf> = HashSet::new();
        let first = free_name(&d, "report.txt", false, &taken, &mut next);
        assert_eq!(first, d.join("report (3).txt"));
        taken.insert(first);
        let second = free_name(&d, "report.txt", false, &taken, &mut next);
        assert_eq!(second, d.join("report (4).txt"), "two same-name conflicts get different names");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn both_are_kept_when_the_name_has_no_room_for_a_number() {
        let d = scratch("long-both");
        for (name, second) in [("a".repeat(240) + ".txt", "a".repeat(240) + " (2).txt"), ("ğ".repeat(125) + ".txt", "ğ".repeat(123) + " (2).txt")] {
            std::fs::write(d.join(&name), b"x").unwrap();
            assert_eq!(keep_both_name(&d, &name, false), d.join(second));
        }
        let long = "b".repeat(255);
        std::fs::create_dir(d.join(&long)).unwrap();
        transfer(Transfer::Copy, &[d.join(&long)], &d, &tracker()).unwrap();
        assert!(d.join("b".repeat(251) + " (2)").is_dir());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Simulate a name becoming occupied after planning, even on a case-sensitive
    /// test filesystem. The real exFAT lookup returns the earlier file via either spelling.
    /// Saved at the target while the copy is being written: neither a new file nor a newer version of the old one is lost.
    #[test]
    fn a_file_saved_at_the_target_during_the_copy_stays() {
        let dir = std::env::temp_dir().join(format!("rf-ops-late-target-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (part, dst) = (dir.join("part"), dir.join("a.txt"));
        std::fs::write(&part, b"copied").unwrap();
        let free = Target::of(&dst);
        std::fs::write(&dst, b"saved").unwrap();
        assert_eq!(free.take(&part, &dst).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        let old = Target::of(&dst);
        std::fs::write(&dst, b"saved again").unwrap();
        assert!(old.take(&part, &dst).is_err());
        assert_eq!(std::fs::read(&dst).unwrap(), b"saved again");
        Target::of(&dst).take(&part, &dst).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"copied");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_late_arrival_is_kept_and_undo_records_the_actual_name() {
        let d = scratch("late-arrival");
        for (kind, name) in [(Transfer::Copy, "copy"), (Transfer::Move, "move")] {
            let out = d.join(name);
            let src = d.join("note.txt");
            std::fs::write(&src, b"second").unwrap();
            let first = out.join("note.txt");
            let t = Tracker::new(Box::new(move |_, done, _| {
                if done == 0 {
                    std::fs::write(&first, b"first").unwrap();
                }
            }), Arc::new(Default::default()));
            assert!(transfer(kind, std::slice::from_ref(&src), &out, &t).unwrap());
            assert_eq!(std::fs::read(out.join("note.txt")).unwrap(), b"first");
            assert_eq!(std::fs::read(out.join("note (2).txt")).unwrap(), b"second");
            assert_eq!(src.exists(), kind == Transfer::Copy);
            assert_eq!(*t.results.lock().unwrap(), vec![(src, out.join("note (2).txt"))]);
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_replace_answer_does_not_apply_to_a_new_occupant() {
        let d = scratch("changed-replacement");
        let out = d.join("out");
        std::fs::create_dir(&out).unwrap();
        std::fs::write(d.join("a"), b"mine").unwrap();
        std::fs::write(out.join("a"), b"old").unwrap();
        let path = out.clone();
        let mut t = tracker();
        t.ask = Some(Box::new(move |_| {
            std::fs::rename(path.join("a"), path.join("saved")).unwrap();
            std::fs::write(path.join("a"), b"other").unwrap();
            Some(vec![Resolve::Replace])
        }));
        assert!(transfer(Transfer::Move, &[d.join("a")], &out, &t).unwrap());
        assert_eq!(std::fs::read(out.join("saved")).unwrap(), b"old");
        assert_eq!(std::fs::read(out.join("a")).unwrap(), b"other");
        assert_eq!(std::fs::read(out.join("a (2)")).unwrap(), b"mine");
        std::fs::remove_dir_all(d).unwrap();
    }

    // Merging into an existing folder takes the same copy-and-remove path as a move to another drive.
    #[test]
    fn a_move_leaves_files_added_after_the_folder_was_read() {
        let d = scratch("move-new-file");
        let src = d.join("src");
        let dst = d.join("out/src");
        std::fs::create_dir_all(src.join("inner")).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("inner/item"), b"copied").unwrap();
        let late = src.join("inner/new");
        let mut t = tracker();
        t.on_progress = Box::new(move |total, done, _| {
            if done == total {
                std::fs::write(&late, b"new work").unwrap();
            }
        });
        let result = transfer(Transfer::Move, std::slice::from_ref(&src), &d.join("out"), &t);
        assert_eq!(std::fs::read(dst.join("inner/item")).unwrap(), b"copied");
        assert_eq!(std::fs::read(src.join("inner/new")).unwrap(), b"new work");
        assert!(result.is_err());
        assert!(t.results.lock().unwrap().is_empty());
        assert_eq!(t.failures.lock().unwrap().len(), 1);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_move_keeps_a_file_saved_again_under_the_same_name() {
        let d = scratch("move-saved");
        let src = d.join("src");
        let dst = d.join("out/src");
        std::fs::create_dir(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("item"), b"old").unwrap();
        let item = src.join("item");
        let saved = d.join("saved");
        std::fs::write(&saved, b"new").unwrap();
        let mut t = tracker();
        t.on_progress = Box::new(move |total, done, _| {
            if done == total {
                std::fs::rename(&saved, &item).unwrap();
            }
        });
        let result = transfer(Transfer::Move, std::slice::from_ref(&src), &d.join("out"), &t);
        assert_eq!(std::fs::read(dst.join("item")).unwrap(), b"old");
        assert_eq!(std::fs::read(src.join("item")).unwrap(), b"new");
        assert!(result.is_err());
        assert!(t.results.lock().unwrap().is_empty());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_move_removes_copied_links_and_empty_folders_from_the_source() {
        let d = scratch("move-links");
        let src = d.join("src");
        let dst = d.join("out/src");
        std::fs::create_dir_all(src.join("inner/empty")).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("inner/a"), b"data").unwrap();
        std::fs::hard_link(src.join("inner/a"), src.join("b")).unwrap();
        std::os::unix::fs::symlink("inner/a", src.join("link")).unwrap();
        let t = tracker();
        assert!(transfer(Transfer::Move, std::slice::from_ref(&src), &d.join("out"), &t).unwrap());
        assert!(!src.exists());
        assert!(dst.join("inner/empty").is_dir());
        assert_eq!(std::fs::read(dst.join("b")).unwrap(), b"data");
        assert_eq!(std::fs::read_link(dst.join("link")).unwrap(), Path::new("inner/a"));
        let mut results = t.results.lock().unwrap().clone();
        results.sort();
        assert_eq!(results, ["b", "inner", "link"].map(|n| (src.join(n), dst.join(n))));
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Issue 9003: Undo took the whole folder, with the files that had been in it before.
    #[test]
    fn a_folder_merge_notes_only_what_came_for_undo() {
        let d = scratch("merge-undo");
        for kind in [Transfer::Copy, Transfer::Move] {
            let (src, out) = (d.join("docs"), d.join("out"));
            std::fs::create_dir_all(src.join("inner")).unwrap();
            std::fs::create_dir_all(src.join("fresh/deep")).unwrap();
            std::fs::create_dir_all(out.join("docs/inner")).unwrap();
            std::fs::write(src.join("new.txt"), b"new").unwrap();
            std::fs::write(src.join("inner/new.txt"), b"new").unwrap();
            std::fs::write(out.join("docs/old.txt"), b"old").unwrap();
            std::fs::write(out.join("docs/inner/old.txt"), b"old").unwrap();
            let t = tracker();
            assert!(transfer(kind, std::slice::from_ref(&src), &out, &t).unwrap());
            let mut results = t.results.lock().unwrap().clone();
            results.sort();
            assert_eq!(results, ["fresh", "inner/new.txt", "new.txt"].map(|n| (src.join(n), out.join("docs").join(n))));
            assert!(out.join("docs/old.txt").exists() && out.join("docs/inner/old.txt").exists());
            assert_eq!(src.exists(), kind == Transfer::Copy);
            std::fs::remove_dir_all(&out).unwrap();
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Issue 8996: the folder was deleted for good, with the file that was to be moved out of it.
    #[test]
    fn a_file_and_a_folder_of_one_name_are_both_kept() {
        let d = scratch("two-kinds");
        std::fs::create_dir(d.join("video.mp4")).unwrap();
        std::fs::write(d.join("video.mp4/video.mp4"), b"film").unwrap();
        std::fs::write(d.join("video.mp4/other"), b"other").unwrap();
        let mut t = tracker();
        t.ask = Some(Box::new(|c| Some(vec![Resolve::Replace; c.len()])));
        assert!(transfer(Transfer::Move, &[d.join("video.mp4/video.mp4")], &d, &t).unwrap());
        assert_eq!(std::fs::read(d.join("video (2).mp4")).unwrap(), b"film");
        assert_eq!(std::fs::read(d.join("video.mp4/other")).unwrap(), b"other");

        // the same inside a folder that merges, both ways round
        for p in ["src/all/a", "out/all/b"] {
            std::fs::create_dir_all(d.join(p)).unwrap();
            std::fs::write(d.join(p).join("in"), b"folder").unwrap();
        }
        std::fs::write(d.join("src/all/b"), b"file").unwrap();
        std::fs::write(d.join("out/all/a"), b"file").unwrap();
        assert!(transfer(Transfer::Copy, &[d.join("src/all")], &d.join("out"), &t).unwrap());
        for p in ["a", "b (2)"] {
            assert_eq!(std::fs::read(d.join("out/all").join(p)).unwrap(), b"file", "{p}");
        }
        for p in ["a (2)/in", "b/in"] {
            assert_eq!(std::fs::read(d.join("out/all").join(p)).unwrap(), b"folder", "{p}");
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_folder_merge_still_replaces_existing_children_and_keeps_unrelated_files() {
        let d = scratch("merge-alias");
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::create_dir_all(d.join("out/src")).unwrap();
        std::fs::write(d.join("src/a"), b"new").unwrap();
        std::fs::write(d.join("out/src/a"), b"old").unwrap();
        std::fs::write(d.join("out/src/b"), b"other").unwrap();
        assert!(transfer(Transfer::Move, &[d.join("src")], &d.join("out"), &tracker()).unwrap());
        assert_eq!(std::fs::read(d.join("out/src/a")).unwrap(), b"new");
        assert_eq!(std::fs::read(d.join("out/src/b")).unwrap(), b"other");
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Issue 8997: the folders' own dates do not decide for the files in them.
    #[test]
    fn replacing_only_newer_ones_goes_by_each_file_in_a_merged_folder() {
        for kind in [Transfer::Copy, Transfer::Move] {
            let d = scratch("merge-newer");
            let (from, to) = (d.join("in/docs"), d.join("out/docs"));
            let put = |path: PathBuf, text: &str, secs: u64| {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, text).unwrap();
                let file = std::fs::File::options().write(true).open(&path).unwrap();
                file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(secs)).unwrap();
            };
            put(to.join("old"), "there", 1_000);
            put(to.join("sub/new"), "there", 9_000);
            put(from.join("old"), "came", 5_000);
            put(from.join("sub/new"), "came", 5_000);
            put(from.join("sub/only"), "came", 5_000);
            let mut t = tracker();
            t.ask = Some(Box::new(|c| Some(vec![Resolve::Newer; c.len()])));
            assert!(transfer(kind, std::slice::from_ref(&from), &d.join("out"), &t).unwrap());
            let read = |p: PathBuf| std::fs::read_to_string(p).unwrap();
            assert_eq!(read(to.join("old")), "came");
            assert_eq!(read(to.join("sub/new")), "there", "the newer one stays");
            assert_eq!(read(to.join("sub/only")), "came");
            assert_eq!(read(from.join("sub/new")), "came", "and the one that was not taken is not lost");
            assert_eq!(from.join("old").exists(), kind == Transfer::Copy);
            assert_eq!(from.join("sub/only").exists(), kind == Transfer::Copy);
            std::fs::remove_dir_all(d).unwrap();
        }
    }

    /// Issue 2536: two sources of one name must not end at one path. Without a
    /// clash question the second copy wrote over the first.
    #[test]
    fn two_sources_of_one_name_both_arrive() {
        let d = scratch("twice");
        for sub in ["a", "b", "out"] {
            std::fs::create_dir(d.join(sub)).unwrap();
        }
        std::fs::write(d.join("a/report.txt"), b"first").unwrap();
        std::fs::write(d.join("b/report.txt"), b"second").unwrap();
        let sources = [d.join("a/report.txt"), d.join("b/report.txt")];
        assert!(transfer(Transfer::Copy, &sources, &d.join("out"), &tracker()).unwrap());
        assert_eq!(std::fs::read(d.join("out/report.txt")).unwrap(), b"first");
        assert_eq!(std::fs::read(d.join("out/report (2).txt")).unwrap(), b"second");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Issue 2536: "Replace" answered for both sources of one name wrote both to
    /// one path, and the move then deleted both sources: one file was lost.
    #[test]
    fn replacing_twice_keeps_the_second_file_beside_the_first() {
        let d = scratch("twice-replace");
        for sub in ["a", "b", "out"] {
            std::fs::create_dir(d.join(sub)).unwrap();
        }
        std::fs::write(d.join("a/report.txt"), b"first").unwrap();
        std::fs::write(d.join("b/report.txt"), b"second").unwrap();
        std::fs::write(d.join("out/report.txt"), b"old").unwrap();
        let mut t = tracker();
        t.ask = Some(Box::new(|c| {
            assert_eq!(c.len(), 2, "one clash for each source");
            Some(vec![Resolve::Replace; c.len()])
        }));
        let sources = [d.join("a/report.txt"), d.join("b/report.txt")];
        assert!(transfer(Transfer::Move, &sources, &d.join("out"), &t).unwrap());
        assert_eq!(std::fs::read(d.join("out/report.txt")).unwrap(), b"first");
        assert_eq!(std::fs::read(d.join("out/report (2).txt")).unwrap(), b"second");
        assert!(!d.join("a/report.txt").exists() && !d.join("b/report.txt").exists(), "both sources moved");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A deleted file goes to the freedesktop trash, not away for good, and where it went is
    /// remembered for the undo record (the same as the Recycle Bin on Windows).
    #[test]
    fn trashing_a_file_moves_it_to_the_trash_and_records_it() {
        let d = scratch("trash");
        let trash = rf_core::freedesktop_trash::Trash::new(d.join("Trash"));
        let f = d.join("notes.txt");
        std::fs::write(&f, b"hello").unwrap();
        let t = tracker();
        assert!(trash_into(&trash, &[f.clone()], &t).unwrap());
        assert!(!f.exists(), "the deleted file left its folder");
        let items = trash.list().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].original_path, f);
        assert_eq!(items[0].deletion_date.len(), 19, "YYYY-MM-DDTHH:MM:SS");
        let results = t.results.lock().unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0], (f, items[0].trashed_path.clone()));
        assert!(t.failures.lock().unwrap().is_empty());
        drop(results);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// One path that cannot go does not stop the rest: the failure is recorded in the tracker and
    /// said in the error the app shows, and the file after it is still trashed.
    #[test]
    fn a_file_that_cannot_be_trashed_is_reported_and_the_rest_goes() {
        let d = scratch("trash-fail");
        let trash = rf_core::freedesktop_trash::Trash::new(d.join("Trash"));
        let ok = d.join("ok.txt");
        std::fs::write(&ok, b"x").unwrap();
        let missing = d.join("gone.txt");
        let t = tracker();
        let err = trash_into(&trash, &[missing.clone(), ok.clone()], &t).unwrap_err();
        assert!(err.to_string().contains("gone.txt"), "{err}");
        assert!(!ok.exists());
        assert_eq!(t.results.lock().unwrap().len(), 1);
        assert_eq!(t.failures.lock().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Issue 2498: a folder and something inside it (both rows of a search result, or on the
    /// shelf) are moved once. The child goes with its folder; left in the list its turn comes
    /// after the folder has taken it away and the move fails with "path not found".
    #[test]
    fn a_folder_and_a_file_inside_it_are_moved_once() {
        let d = scratch("nested");
        std::fs::create_dir_all(d.join("src/sub")).unwrap();
        std::fs::write(d.join("src/sub/f.txt"), b"x").unwrap();
        std::fs::create_dir(d.join("out")).unwrap();
        // the file first and the folder first: either order is one move
        for sources in [[d.join("src/sub/f.txt"), d.join("src")], [d.join("src"), d.join("src/sub/f.txt")]] {
            assert!(transfer(Transfer::Move, &sources, &d.join("out"), &tracker()).unwrap(), "{sources:?}");
            assert_eq!(std::fs::read(d.join("out/src/sub/f.txt")).unwrap(), b"x");
            std::fs::rename(d.join("out/src"), d.join("src")).unwrap();
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A move that fails must not take the file it would have replaced: a file renamed over a
    /// file replaces it in one step on Linux, so the destination is only removed first when it is
    /// of another kind (a folder where a file goes, or the other way).
    #[test]
    fn a_failed_move_keeps_the_file_it_would_have_replaced() {
        let d = scratch("move-fails");
        std::fs::create_dir(d.join("out")).unwrap();
        std::fs::write(d.join("a"), b"new").unwrap();
        std::fs::write(d.join("out/a"), b"old").unwrap();
        let src = d.join("a");
        let vanish = src.clone();
        let mut t = tracker();
        // the source is gone by the time the move runs, as when another program deletes it
        t.ask = Some(Box::new(move |_| {
            std::fs::remove_file(&vanish).unwrap();
            Some(vec![Resolve::Replace])
        }));
        assert!(transfer(Transfer::Move, &[src], &d.join("out"), &t).is_err());
        assert_eq!(std::fs::read(d.join("out/a")).unwrap(), b"old", "a failed move leaves the destination as it was");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn progress_reports_total_before_done_and_emits_mid_file_chunks() {
        let d = scratch("progress-order");
        std::fs::create_dir(d.join("out")).unwrap();
        std::fs::write(d.join("a"), b"1").unwrap();
        std::fs::write(d.join("b"), b"2").unwrap();
        let reports = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(u32, u32)>::new()));
        let seen = reports.clone();
        let t = Tracker::new(
            Box::new(move |total, done, _| {
                seen.lock().unwrap().push((total, done));
            }),
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        assert!(transfer(Transfer::Copy, &[d.join("a"), d.join("b")], &d.join("out"), &t).unwrap());
        let reports = reports.lock().unwrap();
        assert_eq!(reports.first().copied(), Some((2, 0)));
        assert_eq!(reports.last().copied(), Some((2, 2)));
        assert!(reports.iter().all(|&(total, done)| total == 2 && done <= total), "{reports:?}");
        drop(reports);

        // A single multi-chunk file must also emit mid-file progress with partial bytes so the
        // speed meter and ETA keep updating while it copies.
        let big = d.join("big.bin");
        let size = (2 << 20) as u64;
        std::fs::write(&big, vec![0xAB; size as usize]).unwrap();
        let bytes = Arc::new(crate::fileops::ByteProgress::default());
        let chunk_reports = Arc::new(std::sync::Mutex::new(Vec::<(u32, u32, Option<String>, (u64, u64))>::new()));
        let seen_chunks = chunk_reports.clone();
        let bytes_read = bytes.clone();
        let mut t2 = Tracker::new(
            Box::new(move |total, done, name| {
                seen_chunks.lock().unwrap().push((total, done, name, bytes_read.get()));
            }),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        t2.bytes = bytes;
        assert!(transfer(Transfer::Copy, &[big], &d.join("out"), &t2).unwrap());
        let chunk_reports = chunk_reports.lock().unwrap();
        assert!(
            chunk_reports.iter().any(|(total, done, name, (bd, bt))| {
                *total == 1 && *done == 0 && name.as_deref() == Some("big.bin") && *bd > 0 && *bd < *bt
            }),
            "expected a mid-file progress report with partial bytes: {chunk_reports:?}"
        );
        assert_eq!(chunk_reports.last().map(|(total, done, _, b)| (*total, *done, *b)), Some((1, 1, (size, size))));
        let _ = std::fs::remove_dir_all(&d);
    }
}
