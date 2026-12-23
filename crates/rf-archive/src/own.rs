//! Extraction through rarchive, our own decoder (RAR 5, ZIP): members decode in parallel at
//! low priority and are written straight to their final files; the calling thread only
//! reports progress and relays cancellation.

use std::borrow::Cow;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use anyhow::{Context, Result};

use super::{Cancelled, ExtractStats, PasswordError, Progress, names, parwrite, sanitize, timeconv};

/// rarchive's password answers as [`PasswordError`]; anything else as a message for the user.
pub(crate) fn map_err(e: rarchive::Error) -> anyhow::Error {
    match e {
        rarchive::Error::NeedPassword => PasswordError::Required.into(),
        rarchive::Error::BadPassword => PasswordError::Wrong.into(),
        e => anyhow::anyhow!(describe(&e)),
    }
}

/// What went wrong, in the user's words, with what they can do about it.
pub(crate) fn describe(e: &rarchive::Error) -> String {
    use rarchive::Error as E;
    match e {
        E::Io(x) => crate::tr::tr("Arşiv dosyası okunamadı: {error}").replace("{error}", &x.to_string()),
        E::NotArchive => crate::tr::tr("Bu dosya bir arşiv değil ya da başı bozuk.").into(),
        E::OldFormat => crate::tr::tr("Bu, RAR 1.3/1.4 biçiminde çok eski bir arşiv (1990'lar); rustyfiles bu biçimi açmıyor. WinRAR ya da 7-Zip açabilir.").into(),
        E::Unsupported(what) => unsupported(what),
        E::Corrupt(what) => crate::tr::tr("Arşiv bozuk ya da yarım inmiş; yeniden indirmeyi deneyin. (Ayrıntı: {what})").replace("{what}", what),
        E::BadChecksum(name) => crate::tr::tr("\"{name}\" bozuk çıktı (sağlama tutmuyor). Arşiv hasarlı olabilir; yeniden indirmeyi deneyin.").replace("{name}", name),
        E::NeedPassword => crate::tr::tr("Bu arşiv parola ile korunuyor.").into(),
        E::BadPassword => crate::tr::tr("Parola yanlış.").into(),
    }
}

fn unsupported(what: &str) -> String {
    let feature = match what {
        "old RAR encryption" => {
            return crate::tr::tr("Bu arşiv RAR 1.5/2.0'ın eski şifrelemesini kullanıyor; rustyfiles bunu açmıyor. WinRAR ya da 7-Zip açabilir.").into();
        }
        "missing volume" => {
            return crate::tr::tr("Çok parçalı arşivin bir parçası eksik. Bütün parçaları (.part1.rar, .part2.rar… ya da .rar, .r00, .r01…) aynı klasöre koyup tekrar deneyin.").into();
        }
        "dictionary larger than 4 GB" => crate::tr::tr("4 GB'tan büyük sözlük (RAR 7)"),
        "RAR compression method" | "unknown RAR 5 compression version" => crate::tr::tr("bilinmeyen RAR sıkıştırma yöntemi"),
        "ZIP volume set" => crate::tr::tr("parçalara bölünmüş ZIP"),
        "ZIP compression or encryption method" | "ZIP compression method" => crate::tr::tr("ZIP sıkıştırma ya da şifreleme yöntemi (PKWARE güçlü şifreleme olabilir)"),
        "ZIP AES strength" => crate::tr::tr("ZIP AES şifreleme gücü"),
        "encryption version" | "encryption method" => crate::tr::tr("şifreleme yöntemi"),
        "members of unknown size" => crate::tr::tr("boyutu kayıtlı olmayan dosyalar"),
        "unknown header type" => crate::tr::tr("bilinmeyen başlık türü"),
        w if w.starts_with("7z") => crate::tr::tr("7z sıkıştırma yöntemi ya da başlık biçimi"),
        other => other,
    };
    crate::tr::tr("Bu arşiv henüz desteklenmeyen bir özellik kullanıyor: {feature}.").replace("{feature}", feature)
}

/// The member's name: for ZIP names without the UTF-8 flag, decoded with the user's legacy
/// OEM code page (what Explorer does) instead of rarchive's code page 437.
pub(crate) fn display_name(e: &rarchive::Entry) -> String {
    names::entry_name(&e.raw_name, Cow::Borrowed(&e.name)).into_owned()
}

/// Modification time: the absolute one when stored, else the DOS local time.
pub(crate) fn mtime(e: &rarchive::Entry) -> Option<std::time::SystemTime> {
    e.mtime.or_else(|| {
        let t = e.dos_time?;
        let (y, mo, d) = ((t >> 25) as u16 + 1980, ((t >> 21) & 15) as u8, ((t >> 16) & 31) as u8);
        let (h, mi, s) = (((t >> 11) & 31) as u8, ((t >> 5) & 63) as u8, ((t & 31) * 2) as u8);
        timeconv::dos_local_to_systemtime(y, mo, d, h, mi, s)
    })
}

/// State the writer threads share with the calling thread.
struct Shared<'a> {
    dest: &'a Path,
    only: &'a crate::Only,
    /// `Options::max_bytes`: the most all the writers may write.
    max: u64,
    done: AtomicU64,
    cancel: AtomicBool,
    stats: Mutex<ExtractStats>,
    current: Mutex<String>,
    /// The first error a writer hit (its own: disk full, cancelled, …).
    error: Mutex<Option<anyhow::Error>>,
    /// Folders whose name a link held in `dest`, and the free name each is made under (see `crate::unlinked`); one lock for all the
    /// writers, so two of them never pick different names for one folder.
    relinked: Mutex<std::collections::HashMap<std::path::PathBuf, std::path::PathBuf>>,
    /// When the reporting thread went into the caller's progress callback, as milliseconds since `born` plus one; 0 while it is not
    /// in there. See [`Shared::hold`].
    reporting: AtomicU64,
    born: std::time::Instant,
}

/// A progress callback that has not come back for this long is holding the work: the card was paused (issue 5267).
const HOLD_AFTER_MS: u64 = 150;

impl Shared<'_> {
    fn now_ms(&self) -> u64 {
        self.born.elapsed().as_millis() as u64 + 1
    }

    /// Waits while the progress callback holds the reporting thread, and so the work. WHY (issue 5267): pausing an extraction holds
    /// the callback (`wait_while_paused` in the app), but here the members are decoded and written by other threads, and only the
    /// reporting thread waited: the card said paused while the files went on being written. A callback that comes back at once,
    /// as every ordinary one does, never holds a writer. Cancel ends the wait.
    fn hold(&self) {
        loop {
            let since = self.reporting.load(Ordering::Relaxed);
            if since == 0 || self.now_ms().saturating_sub(since) < HOLD_AFTER_MS || self.cancel.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

/// One extraction thread's output: writes its members straight to their final files.
struct DiskSink<'a> {
    sh: &'a Shared<'a>,
    open: Option<OpenFile>,
    /// Solid archives: small members are collected in `small` and written by the pool.
    pool: Option<&'a parwrite::ParWriter>,
    small: Option<SmallFile>,
}

struct SmallFile {
    wanted: PathBuf,
    mtime: Option<std::time::SystemTime>,
    data: Vec<u8>,
}

struct OpenFile {
    w: BufWriter<File>,
    target: PathBuf,
    /// The file it takes the place of once it is whole (`crate::Taken::Replace`).
    over: Option<PathBuf>,
    mtime: Option<std::time::SystemTime>,
    written: u64,
}

impl DiskSink<'_> {
    /// Records `e` as the reason extraction stops and returns the error rarchive passes up.
    fn fail(&self, e: anyhow::Error) -> io::Error {
        self.sh.error.lock().unwrap().get_or_insert(e);
        io::Error::other("extraction stopped")
    }

    fn check_cancel(&self) -> io::Result<()> {
        self.sh.hold();
        if self.sh.cancel.load(Ordering::Relaxed) { Err(self.fail(Cancelled.into())) } else { Ok(()) }
    }
}

/// Raises a low-priority decoder thread to normal priority, with Windows' wake-up boost,
/// while it creates / closes a file. Those calls barely use the CPU but each waits (the
/// antivirus scans a file on close); woken at the lowest priority without the boost on a busy
/// machine, the thread queues behind everything else. 20 000 small files from a ZIP with a
/// busy IDE running: lowest + no boost 77 s, lowest + boost 48 s, normal without boost 87 s,
/// normal + boost 21 s. Decoding itself stays low.
#[cfg_attr(not(windows), allow(dead_code))]
struct IoPriority(i32, i32);

/// Off Windows there is no wake-up boost to win back; the thread keeps its priority.
#[cfg(not(windows))]
impl IoPriority {
    fn raise() -> Self {
        IoPriority(0, 0)
    }
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThread() -> isize;
    fn GetThreadPriority(thread: isize) -> i32;
    fn SetThreadPriority(thread: isize, priority: i32) -> i32;
    fn GetThreadPriorityBoost(thread: isize, disabled: *mut i32) -> i32;
    fn SetThreadPriorityBoost(thread: isize, disable: i32) -> i32;
}

#[cfg(windows)]
impl IoPriority {
    fn raise() -> Self {
        // SAFETY: plain Win32 calls on the current thread's pseudo-handle
        unsafe {
            let t = GetCurrentThread();
            let old = GetThreadPriority(t);
            let mut no_boost = 0;
            GetThreadPriorityBoost(t, &mut no_boost);
            if old < 0 {
                SetThreadPriority(t, 0);
            }
            if no_boost != 0 {
                SetThreadPriorityBoost(t, 0);
            }
            IoPriority(old, no_boost)
        }
    }
}

#[cfg(windows)]
impl Drop for IoPriority {
    fn drop(&mut self) {
        // SAFETY: as above
        unsafe {
            if self.0 < 0 {
                SetThreadPriority(GetCurrentThread(), self.0);
            }
            if self.1 != 0 {
                SetThreadPriorityBoost(GetCurrentThread(), 1);
            }
        }
    }
}

impl rarchive::Sink for DiskSink<'_> {
    fn begin(&mut self, e: &rarchive::Entry) -> io::Result<bool> {
        self.check_cancel()?;
        let _io = IoPriority::raise();
        let name = display_name(e);
        let rel = match sanitize(&name) {
            Ok(Some(r)) => r,
            Ok(None) => return Ok(false),
            Err(x) => return Err(self.fail(x)),
        };
        if !self.sh.only.wants(&rel) {
            return Ok(false);
        }
        if e.is_link {
            self.sh.stats.lock().unwrap().skipped += 1;
            return Ok(false);
        }
        let at = {
            let mut relinked = self.sh.relinked.lock().unwrap_or_else(|p| p.into_inner());
            match crate::unlinked(self.sh.dest, &rel, e.is_dir, &mut relinked) {
                Ok(r) => r,
                Err(x) => {
                    drop(relinked);
                    return Err(self.fail(x));
                }
            }
        };
        let (wanted, over) = self.sh.only.settle(&rel, self.sh.dest.join(&at));
        if e.is_dir {
            std::fs::create_dir_all(&wanted)
                .map_err(|x| self.fail(anyhow::Error::new(x).context(crate::tr::tr("Klasör oluşturulamadı: {path}").replace("{path}", &wanted.display().to_string()))))?;
            self.sh.stats.lock().unwrap().dirs += 1;
            return Ok(false);
        }
        // the pool only makes new files: one that takes another's place is written below
        if self.pool.is_some() && !over && e.size <= parwrite::SMALL {
            *self.sh.current.lock().unwrap() = name;
            self.small = Some(SmallFile { wanted, mtime: mtime(e), data: Vec::with_capacity(e.size as usize) });
            return Ok(true);
        }
        if let Some(parent) = wanted.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|x| self.fail(anyhow::Error::new(x).context(crate::tr::tr("Klasör oluşturulamadı: {path}").replace("{path}", &parent.display().to_string()))))?;
        }
        // Never overwrite: pick a free name; create_new closes the race window (other
        // threads may be creating files in the same folder).
        let mut target = super::unique_path(&wanted, true);
        let file = loop {
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&target) {
                Ok(f) => break f,
                // (every free name taken: the same one again would loop for ever, a private security report)
                Err(x) if x.kind() == io::ErrorKind::AlreadyExists && super::unique_path(&wanted, true) != target => {
                    target = super::unique_path(&wanted, true)
                }
                Err(x) => {
                    return Err(self.fail(anyhow::Error::new(x).context(crate::tr::tr("Dosya oluşturulamadı: {path}").replace("{path}", &target.display().to_string()))));
                }
            }
        };
        if target != wanted && !over {
            self.sh.stats.lock().unwrap().renamed += 1;
        }
        *self.sh.current.lock().unwrap() = name;
        let over = (over && target != wanted).then_some(wanted);
        self.open = Some(OpenFile { w: BufWriter::with_capacity(1 << 20, file), target, over, mtime: mtime(e), written: 0 });
        Ok(true)
    }

    fn data(&mut self, b: &[u8]) -> io::Result<()> {
        self.check_cancel()?;
        if let Some(s) = self.small.as_mut() {
            s.data.extend_from_slice(b);
        } else if let Some(o) = self.open.as_mut() {
            if let Err(x) = o.w.write_all(b) {
                let target = o.target.display().to_string();
                return Err(self.fail(anyhow::Error::new(x).context(crate::tr::tr("Yazılamadı: {target}").replace("{target}", &target.to_string()))));
            }
            o.written += b.len() as u64;
        }
        let done = self.sh.done.fetch_add(b.len() as u64, Ordering::Relaxed) + b.len() as u64;
        if done > self.sh.max {
            return Err(self.fail(crate::too_big()));
        }
        Ok(())
    }

    fn end(&mut self, _: &rarchive::Entry) -> io::Result<()> {
        if let (Some(s), Some(pool)) = (self.small.take(), self.pool) {
            return pool.submit(s.wanted, s.data, s.mtime).map_err(|x| self.fail(x));
        }
        let Some(o) = self.open.take() else { return Ok(()) };
        // flush + close (+ the antivirus scan) at normal priority; `file` drops before this
        let _io = IoPriority::raise();
        let target = o.target.clone();
        let file = match o.w.into_inner() {
            Ok(f) => f,
            Err(x) => {
                let _ = std::fs::remove_file(&target);
                return Err(self.fail(anyhow::Error::new(x.into_error()).context(crate::tr::tr("Yazılamadı: {path}").replace("{path}", &target.display().to_string()))));
            }
        };
        if let Some(t) = o.mtime {
            timeconv::set_created(&file, t);
            let _ = file.set_modified(t);
        }
        drop(file);
        if let Some(Err(x)) = o.over.map(|old| crate::put_over(&target, &old)) {
            let _ = std::fs::remove_file(&target);
            return Err(self.fail(x));
        }
        let mut st = self.sh.stats.lock().unwrap();
        st.files += 1;
        st.bytes += o.written;
        Ok(())
    }
}

impl Drop for DiskSink<'_> {
    fn drop(&mut self) {
        // a member that didn't finish (error, cancel, bad checksum): no partial file
        if let Some(o) = self.open.take() {
            drop(o.w);
            let _ = std::fs::remove_file(&o.target);
        }
    }
}

/// Free bytes on the drive holding `dir` that this user may write (`None` where unknown: the check is then skipped).
#[cfg(windows)]
fn free_bytes(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let w: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0u64;
    unsafe { windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(windows::core::PCWSTR(w.as_ptr()), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

#[cfg(not(windows))]
fn free_bytes(_: &Path) -> Option<u64> {
    None
}

/// `Err` with what is needed and what there is when the unpacked size is known to be more than the free space.
fn room(need: u64, free: Option<u64>) -> Result<()> {
    let Some(free) = free.filter(|&f| need > f) else { return Ok(()) };
    let gb = |n: u64| format!("{:.2} GB", n as f64 / (1u64 << 30) as f64);
    Err(anyhow::anyhow!(crate::tr::tr("Yeterli yer yok: arşiv {need} olarak açılıyor, hedefte {free} boş yer var.").replace("{need}", &gb(need)).replace("{free}", &gb(free))))
}

#[cfg(test)]
mod hold_tests {
    use super::{HOLD_AFTER_MS, Shared};
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    fn shared<'a>(dest: &'a std::path::Path, only: &'a crate::Only) -> Shared<'a> {
        Shared {
            dest,
            only,
            max: u64::MAX,
            done: Default::default(),
            cancel: Default::default(),
            stats: Default::default(),
            current: Default::default(),
            error: Default::default(),
            relinked: Default::default(),
            reporting: Default::default(),
            born: Instant::now() - Duration::from_secs(10),
        }
    }

    #[test]
    fn a_writer_waits_while_the_progress_callback_is_held_and_not_otherwise() {
        let only = crate::Only::default();
        let sh = shared(std::path::Path::new("."), &only);
        // not reporting, or a report that has just begun: no wait
        let t = Instant::now();
        sh.hold();
        sh.reporting.store(sh.now_ms(), Ordering::Relaxed);
        sh.hold();
        assert!(t.elapsed() < Duration::from_millis(HOLD_AFTER_MS), "an ordinary report must not hold a writer");
        // a callback held for long (a paused card): the writer waits until it comes back
        sh.reporting.store(sh.now_ms() - HOLD_AFTER_MS - 50, Ordering::Relaxed);
        std::thread::scope(|s| {
            let t = Instant::now();
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(300));
                sh.reporting.store(0, Ordering::Relaxed);
            });
            sh.hold();
            assert!(t.elapsed() >= Duration::from_millis(250), "the writer went on while the card was paused");
        });
        // cancel ends the wait at once
        sh.reporting.store(sh.now_ms() - HOLD_AFTER_MS - 50, Ordering::Relaxed);
        sh.cancel.store(true, Ordering::Relaxed);
        let t = Instant::now();
        sh.hold();
        assert!(t.elapsed() < Duration::from_millis(100));
    }
}

#[cfg(test)]
mod room_tests {
    use super::room;

    #[test]
    fn refuses_only_when_it_is_known_not_to_fit() {
        assert!(room(10, Some(9)).is_err());
        assert!(room(10, Some(10)).is_ok());
        assert!(room(10, None).is_ok(), "unknown free space: go ahead as before");
        let e = room(9 << 30, Some(8 << 30)).unwrap_err().to_string();
        assert!(e.contains("9.00 GB") && e.contains("8.00 GB"), "{e}");
    }
}

/// Extracts with rarchive: members decode in parallel (low priority, so the machine stays
/// responsive) and go straight to their files; this thread reports progress and relays
/// cancellation.
pub(crate) fn extract(
    a: rarchive::Archive,
    dest: &Path,
    only: &crate::Only,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<ExtractStats> {
    // Validate every name before writing anything.
    let (mut total, mut small) = (0u64, 0usize);
    for e in a.entries() {
        let rel = sanitize(&display_name(e))?;
        if !e.is_dir && rel.as_deref().is_some_and(|r| only.wants(r)) {
            total += e.size;
            small += (e.size <= parwrite::SMALL) as usize;
        }
    }
    std::fs::create_dir_all(dest).with_context(|| crate::tr::tr("Klasör oluşturulamadı: {path}").replace("{path}", &dest.display().to_string()))?;
    // (issue 3236) a RAR that unpacks to more than the drive holds failed half way with "could not write"; say it before the first byte
    let free = free_bytes(dest);
    if room(total, free).is_err() {
        // Files already in the destination are written over, and their room comes back: an archive unpacked a second time
        // over its first copy fits where the plain sum says it does not. They are only looked for when the sum says no, so
        // an ordinary extraction asks the disk nothing more.
        let mut taken = 0u64;
        for e in a.entries() {
            if let Ok(Some(rel)) = sanitize(&display_name(e))
                && !e.is_dir
                && only.wants(&rel)
                && let Ok(m) = std::fs::metadata(dest.join(&rel))
            {
                taken = taken.saturating_add(m.len());
            }
        }
        room(total, free.map(|f| f.saturating_add(taken)))?;
    }
    let sh = Shared {
        dest,
        only,
        max: crate::MAX_BYTES.with(|m| m.get()),
        done: AtomicU64::new(0),
        // a cancel that is already pending stops the first member
        cancel: AtomicBool::new(cancelled()),
        stats: Mutex::new(ExtractStats::default()),
        current: Mutex::new(String::new()),
        error: Mutex::new(None),
        relinked: Mutex::new(std::collections::HashMap::new()),
        reporting: AtomicU64::new(0),
        born: std::time::Instant::now(),
    };
    let report = |progress: &mut dyn FnMut(Progress), sh: &Shared| {
        let current = sh.current.lock().unwrap().clone();
        sh.reporting.store(sh.now_ms(), Ordering::Relaxed);
        progress(Progress { done_bytes: sh.done.load(Ordering::Relaxed), total_bytes: total, current });
        sh.reporting.store(0, Ordering::Relaxed);
    };
    // a solid archive decodes on one thread, which would also create every file, one by one
    let pool = (a.is_solid() && small > 1).then(|| parwrite::ParWriter::new(parwrite::threads().min(small)));
    let result = std::thread::scope(|s| {
        let (tx, rx) = std::sync::mpsc::channel();
        let (a, sh) = (&a, &sh);
        s.spawn(move || {
            let mut r = a.extract_parallel(rarchive::threads(), || DiskSink { sh, open: None, pool: pool.as_ref(), small: None });
            if let Some(pool) = pool {
                if r.is_err() {
                    pool.abandon();
                }
                match pool.finish() {
                    Ok((files, bytes, renamed)) => {
                        let mut st = sh.stats.lock().unwrap();
                        st.files += files;
                        st.bytes += bytes;
                        st.renamed += renamed;
                    }
                    Err(x) => {
                        sh.error.lock().unwrap().get_or_insert(x);
                        r = r.and(Err(rarchive::Error::Io(io::Error::other("writing stopped"))));
                    }
                }
            }
            let _ = tx.send(r);
        });
        loop {
            match rx.recv_timeout(std::time::Duration::from_millis(25)) {
                Ok(r) => break r,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if cancelled() {
                        sh.cancel.store(true, Ordering::Relaxed);
                    }
                    report(progress, sh);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break Err(rarchive::Error::Corrupt("extraction thread ended")),
            }
        }
    });
    if let Err(e) = result {
        if let Some(own) = sh.error.lock().unwrap().take() {
            return Err(own);
        }
        return Err(map_err(e));
    }
    *sh.current.lock().unwrap() = String::new();
    report(progress, &sh);
    Ok(sh.stats.into_inner().unwrap())
}

