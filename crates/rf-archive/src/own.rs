//! Extraction through rarchive, our own decoder (RAR 5, ZIP): members decode in parallel at
//! low priority and are written straight to their final files; the calling thread only
//! reports progress and relays cancellation.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use anyhow::{Context, Result};

use super::{Cancelled, ExtractStats, PasswordError, Progress, links, names, parwrite, quarantine, sanitize, timeconv};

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
    names: &'a names::Names,
    only: &'a crate::Only,
    /// Its attributes are not where a ZIP and a 7z have them.
    rar: bool,
    /// `Options::max_bytes`: the most all the writers may write.
    max: u64,
    mark: crate::zone::Mark,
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
    links: Mutex<links::Links>,
    /// The folders of the archive that were not in `dest` before: only these get their permissions and their dates.
    new_dirs: std::collections::HashSet<PathBuf>,
    /// Members left out by the collision choice made before extraction (issue 5103).
    collision: crate::collision::CollisionFilter,
    /// The archive's entry slice, so each sink call can recover the member's archive position.
    /// `extract_parallel` hands `begin` references into this same slice from any worker thread.
    entry_base: usize,
    entry_len: usize,
    entries: &'a [rarchive::Entry],
    /// Big files go past the file cache (see `crate::direct`).
    direct: bool,
    copies: Copies,
    /// Where the files with a copy (`Copies::sources`) were written, by their place in the archive.
    written: Mutex<HashMap<usize, PathBuf>>,
    numbering: Mutex<super::Numbering>,
}

/// RAR 5 stores files with the same content once: the others are members without data that name the first ("save identical files as
/// references" in WinRAR; a hard link is stored the same way). They were taken for links and left out, so a file dragged out of such
/// an archive was "not found in the archive" (issue 5153). The content is always looked up among the members by that name, never on
/// the disk: a crafted archive cannot copy a file of this PC.
#[derive(Default)]
pub(crate) struct Copies {
    /// A copy's place in the archive, and the place of the member with its content.
    pub(crate) source: HashMap<usize, usize>,
    /// The members with the content of a copy.
    sources: HashSet<usize>,
    /// A member that is not extracted itself while a copy of it is: the first such copy, written in its place.
    stand_in: HashMap<usize, usize>,
}

impl Copies {
    pub(crate) fn of(entries: &[rarchive::Entry]) -> Copies {
        let mut source = HashMap::new();
        if !entries.iter().any(is_copy) {
            return Copies::default();
        }
        // (the last member of a name before the copy; a copy of a copy leads to the first one's content)
        let mut at: HashMap<String, usize> = HashMap::new();
        for (i, e) in entries.iter().enumerate() {
            if is_copy(e) {
                let target = e.link.as_ref().map(|l| l.target.replace('\\', "/")).unwrap_or_default();
                let Some(&j) = at.get(&target) else { continue };
                source.insert(i, j);
                at.insert(e.name.replace('\\', "/"), j);
            } else if !e.is_dir && !e.is_link {
                at.insert(e.name.replace('\\', "/"), i);
            }
        }
        Copies { sources: source.values().copied().collect(), source, stand_in: HashMap::new() }
    }

    /// The size of the member at `i`: a copy is as big as what it is a copy of.
    fn size(&self, entries: &[rarchive::Entry], i: usize) -> u64 {
        entries[self.source.get(&i).copied().unwrap_or(i)].size
    }
}

fn is_copy(e: &rarchive::Entry) -> bool {
    !e.is_dir && e.link.as_ref().is_some_and(|l| matches!(l.kind, rarchive::LinkKind::FileCopy | rarchive::LinkKind::HardLink))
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
    /// A link being read: its path and what it points to.
    link: Option<(PathBuf, Vec<u8>)>,
    /// The place in the archive of the copy being written from its source's file (see [`Copies`]).
    copy: Option<usize>,
}

struct SmallFile {
    wanted: PathBuf,
    mtime: Option<std::time::SystemTime>,
    mode: Option<u32>,
    data: Vec<u8>,
}

struct OpenFile {
    w: crate::direct::Out,
    target: PathBuf,
    /// The file it takes the place of once it is whole (`crate::Taken::Replace`).
    over: Option<PathBuf>,
    mtime: Option<std::time::SystemTime>,
    mode: Option<u32>,
    written: u64,
    /// Its place in the archive, when it has copies.
    source: Option<usize>,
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
        let place = self.copy.or_else(|| {
            let addr = e as *const rarchive::Entry as usize;
            let stride = std::mem::size_of::<rarchive::Entry>();
            addr.checked_sub(self.sh.entry_base)
                .filter(|off| off % stride == 0)
                .map(|off| off / stride)
                .filter(|&i| i < self.sh.entry_len)
        });
        if self.copy.is_none() && place.is_some_and(|i| self.sh.copies.source.contains_key(&i)) {
            // written by `write_copies`, once its content is there
            return Ok(false);
        }
        // written under a copy's name when only the copy is wanted
        let stand_in = place.filter(|_| self.copy.is_none()).and_then(|i| self.sh.copies.stand_in.get(&i).copied());
        let named = stand_in.map(|i| &self.sh.entries[i]).unwrap_or(e);
        let order = stand_in.or(place);
        let source = place.filter(|i| self.copy.is_none() && self.sh.copies.sources.contains(i));
        let name = self.sh.names.of_entry(named);
        let rel = match sanitize(&name) {
            Ok(Some(r)) => r,
            Ok(None) => return Ok(false),
            Err(x) => return Err(self.fail(x)),
        };
        if !self.sh.only.wants(&rel) {
            return Ok(false);
        }
        let attributes = if self.sh.rar { links::attributes_of_rar(e) } else { e.attributes };
        if e.is_link {
            if links::is_link(attributes) && links::can_make(e.size) {
                self.link = Some((rel, Vec::new()));
                return Ok(true);
            }
            self.sh.stats.lock().unwrap().skipped += 1;
            return Ok(false);
        }
        if !self.sh.collision.admits(&rel, e.is_dir, order) {
            return Ok(false);
        }
        let mode = links::mode_of(attributes);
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
            quarantine::create_dir_all(&self.sh.mark, &wanted)
                .map_err(|x| self.fail(anyhow::Error::new(x).context(crate::tr::tr("Klasör oluşturulamadı: {path}").replace("{path}", &wanted.display().to_string()))))?;
            if self.sh.new_dirs.contains(&rel) && let Ok(made) = File::open(&wanted) {
                links::set_mode(&made, mode);
                self.sh.links.lock().unwrap_or_else(|p| p.into_inner()).folder(wanted, mtime(e));
            }
            self.sh.stats.lock().unwrap().dirs += 1;
            return Ok(false);
        }
        // A file that meets a folder at its name yields the bare name to the folder even if
        // the folder has not been created yet (issue 5103, KeepBoth). Other files keep the old
        // rule: the bare name when free, a number when something is already there.
        let yields_name = self.sh.collision.file_yields_name(&rel);
        let next_free = |p: &Path| {
            let mut numbering = self.sh.numbering.lock().unwrap_or_else(|e| e.into_inner());
            if yields_name { numbering.numbered(p, true) } else { numbering.free(p, true) }
        };
        // the pool only makes new files: one that takes another's place is written below
        // (nor does it say where it wrote them, which a file with copies needs)
        if self.pool.is_some() && source.is_none() && !over && !yields_name && e.size <= parwrite::SMALL {
            *self.sh.current.lock().unwrap() = name;
            self.small = Some(SmallFile { wanted, mtime: mtime(named), mode, data: Vec::with_capacity(e.size as usize) });
            return Ok(true);
        }
        let mut folder_made = false;
        // Never overwrite: `create_new` fails when the name is taken, and only then a free one is looked for. The folder is made
        // when it turns out to be missing. (Asking for both before every file took 0.6 of 3.8 s over 10,000 small ones.)
        let mut target = if yields_name { next_free(&wanted) } else { wanted.clone() };
        let file = loop {
            match crate::direct::Out::create_new(&target, e.size, self.sh.direct, 1 << 20) {
                Ok(f) => break f,
                Err(x) if x.kind() == io::ErrorKind::NotFound && !folder_made => {
                    folder_made = true;
                    if let Some(parent) = wanted.parent() {
                        quarantine::create_dir_all(&self.sh.mark, parent)
                            .map_err(|x| self.fail(anyhow::Error::new(x).context(crate::tr::tr("Klasör oluşturulamadı: {path}").replace("{path}", &parent.display().to_string()))))?;
                    }
                }
                // (every free name taken: the same one again would loop for ever, a private security report)
                Err(x) if crate::direct::Out::may_be_taken(&x) => {
                    let next = next_free(&wanted);
                    if next == target {
                        return Err(self.fail(anyhow::Error::new(x).context(crate::tr::tr("Dosya oluşturulamadı: {path}").replace("{path}", &target.display().to_string()))));
                    }
                    target = next;
                }
                Err(x) => {
                    return Err(self.fail(anyhow::Error::new(x).context(crate::tr::tr("Dosya oluşturulamadı: {path}").replace("{path}", &target.display().to_string()))));
                }
            }
        };
        let mode = quarantine::file(&self.sh.mark, file.file(), mode);
        if target != wanted && !over {
            self.sh.stats.lock().unwrap().renamed += 1;
        }
        *self.sh.current.lock().unwrap() = name;
        let over = (over && target != wanted).then_some(wanted);
        self.open = Some(OpenFile { w: file, target, over, mtime: mtime(named), mode, written: 0, source });
        Ok(true)
    }

    fn data(&mut self, b: &[u8]) -> io::Result<()> {
        self.check_cancel()?;
        if let Some((_, to)) = self.link.as_mut() {
            to.extend_from_slice(b);
        } else if let Some(s) = self.small.as_mut() {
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
        if let Some((rel, to)) = self.link.take() {
            self.sh.links.lock().unwrap().add(rel, to);
            return Ok(());
        }
        if let (Some(s), Some(pool)) = (self.small.take(), self.pool) {
            return pool.submit(s.wanted, s.data, s.mtime, s.mode).map_err(|x| self.fail(x));
        }
        let Some(o) = self.open.take() else { return Ok(()) };
        // flush + close (+ the antivirus scan) at normal priority; `file` drops before this
        let _io = IoPriority::raise();
        let target = o.target.clone();
        let file = match o.w.finish() {
            Ok(f) => f,
            Err(x) => {
                let _ = std::fs::remove_file(&target);
                return Err(self.fail(anyhow::Error::new(x).context(crate::tr::tr("Yazılamadı: {path}").replace("{path}", &target.display().to_string()))));
            }
        };
        crate::zone::put(&self.sh.mark, &target);
        if let Some(t) = o.mtime {
            timeconv::set_times(&file, t);
        }
        links::set_mode(&file, o.mode);
        drop(file);
        let made = o.over.clone().unwrap_or_else(|| target.clone());
        if let Some(Err(x)) = o.over.map(|old| crate::put_over(&target, &old)) {
            let _ = std::fs::remove_file(&target);
            return Err(self.fail(x));
        }
        if let Some(i) = o.source {
            self.sh.written.lock().unwrap().insert(i, made);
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
            names: Box::leak(Box::default()),
            only,
            rar: false,
            max: u64::MAX,
            mark: None,
            done: Default::default(),
            cancel: Default::default(),
            stats: Default::default(),
            current: Default::default(),
            error: Default::default(),
            relinked: Default::default(),
            collision: Default::default(),
            entry_base: 0,
            entry_len: 0,
            entries: &[],
            copies: Default::default(),
            written: Default::default(),
            numbering: Default::default(),
            direct: false,
            reporting: Default::default(),
            born: Instant::now() - Duration::from_secs(10),
            links: Default::default(),
            new_dirs: Default::default(),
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
    use super::{BIG, big_files, room};

    #[test]
    fn only_big_files_on_the_whole_go_one_by_one() {
        assert!(big_files(12 * (2 << 30), 12));
        assert!(big_files(BIG, 1));
        assert!(!big_files(BIG - 1, 1));
        assert!(!big_files(2 << 30, 10_000), "many small files keep the threads");
        assert!(!big_files(0, 0));
    }

    #[test]
    fn refuses_only_when_it_is_known_not_to_fit() {
        assert!(room(10, Some(9)).is_err());
        assert!(room(10, Some(10)).is_ok());
        assert!(room(10, None).is_ok(), "unknown free space: go ahead as before");
        let e = room(9 << 30, Some(8 << 30)).unwrap_err().to_string();
        assert!(e.contains("9.00 GB") && e.contains("8.00 GB"), "{e}");
    }
}

/// From this average size on, the files of a ZIP on a hard disk are unpacked one at a time.
const BIG: u64 = 32 << 20;

/// Whether the files wanted are big ones on the whole.
fn big_files(total: u64, files: u64) -> bool {
    files > 0 && total / files >= BIG
}

/// Writes the members that are stored as "the same as that one" (see [`Copies`]) from the files their content went to, through the
/// same sink as every other member: names that are taken, replacing, the origin mark, progress and cancelling are as for those.
fn write_copies(sh: &Shared) -> io::Result<()> {
    let mut copies: Vec<(usize, usize)> = sh.copies.source.iter().map(|(&copy, &source)| (copy, source)).collect();
    copies.sort_unstable();
    let mut buf = Vec::new();
    for (copy, source) in copies {
        if sh.copies.stand_in.get(&source) == Some(&copy) {
            continue;
        }
        let mut e = sh.entries[copy].clone();
        (e.is_link, e.link, e.size) = (false, None, sh.entries[source].size);
        let mut sink = DiskSink { sh, open: None, pool: None, small: None, link: None, copy: Some(copy) };
        let from = sh.written.lock().unwrap().get(&source).cloned();
        // (its content was left out: a member of the same name took its place)
        let Some(from) = from else { continue };
        if !rarchive::Sink::begin(&mut sink, &e)? {
            continue;
        }
        let mut file = File::open(&from)?;
        buf.resize(1 << 20, 0);
        loop {
            let n = io::Read::read(&mut file, &mut buf)?;
            if n == 0 {
                break;
            }
            rarchive::Sink::data(&mut sink, &buf[..n])?;
        }
        rarchive::Sink::end(&mut sink, &e)?;
    }
    Ok(())
}

/// Extracts with rarchive: members decode in parallel (low priority, so the machine stays
/// responsive) and go straight to their files; this thread reports progress and relays
/// cancellation. `zip` is the archive's own path when it is a ZIP.
#[allow(clippy::too_many_arguments)]
pub(crate) fn extract(
    a: rarchive::Archive,
    rar: bool,
    zip: Option<&Path>,
    dest: &Path,
    only: &crate::Only,
    collision: &crate::collision::CollisionFilter,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<ExtractStats> {
    let names = names::Names::of(&a);
    // Validate every name before writing anything.
    let (mut total, mut small) = (0u64, 0usize);
    // stored and Deflate members only: one thread unpacks those faster than a hard disk writes
    let (mut files, mut quick) = (0u64, true);
    let mut new_dirs = std::collections::HashSet::new();
    let mut copies = if rar { Copies::of(a.entries()) } else { Copies::default() };
    let wanted = |i: usize| -> Result<bool> {
        let rel = sanitize(&names.of_entry(&a.entries()[i]))?;
        Ok(rel.is_some_and(|r| only.wants(&r) && collision.admits(&r, false, Some(i))))
    };
    let mut places: Vec<(usize, usize)> = copies.source.iter().map(|(&copy, &source)| (copy, source)).collect();
    places.sort_unstable();
    for (copy, source) in places {
        if !copies.stand_in.contains_key(&source) && !wanted(source)? && wanted(copy)? {
            copies.stand_in.insert(source, copy);
        }
    }
    for (i, e) in a.entries().iter().enumerate() {
        let rel = sanitize(&names.of_entry(e))?;
        // looked at before the first write: the writers make the folders of their files too, in any order
        // (Windows sets neither permissions nor dates on them)
        if cfg!(not(windows)) && e.is_dir && let Some(r) = rel.as_deref() && std::fs::symlink_metadata(dest.join(r)).is_err() {
            new_dirs.insert(r.to_path_buf());
        }
        // (a RAR 5 link that is no copy is left out, whatever size it states: counted, the progress stopped short of the end)
        let left_out = e.link.is_some() && !copies.source.contains_key(&i);
        if !e.is_dir && !left_out && rel.as_deref().is_some_and(|r| only.wants(r)) {
            total = total.saturating_add(copies.size(a.entries(), i));
            small += (e.size <= parwrite::SMALL) as usize;
            files += 1;
            quick &= matches!(e.method, 0 | 8);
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
            if let Ok(Some(rel)) = sanitize(&names.of_entry(e))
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
        names: &names,
        only,
        rar,
        max: crate::MAX_BYTES.with(|m| m.get()),
        mark: crate::MARK.with(|m| m.borrow().clone()),
        done: AtomicU64::new(0),
        // a cancel that is already pending stops the first member
        cancel: AtomicBool::new(cancelled()),
        stats: Mutex::new(ExtractStats::default()),
        current: Mutex::new(String::new()),
        error: Mutex::new(None),
        relinked: Mutex::new(std::collections::HashMap::new()),
        reporting: AtomicU64::new(0),
        born: std::time::Instant::now(),
        links: Mutex::default(),
        new_dirs,
        collision: collision.clone(),
        entry_base: a.entries().as_ptr() as usize,
        entry_len: a.entries().len(),
        entries: a.entries(),
        copies,
        written: Mutex::default(),
        numbering: Mutex::default(),
        direct: crate::direct::wanted(dest),
    };
    let report = |progress: &mut dyn FnMut(Progress), sh: &Shared| {
        let current = sh.current.lock().unwrap().clone();
        sh.reporting.store(sh.now_ms(), Ordering::Relaxed);
        progress(Progress { done_bytes: sh.done.load(Ordering::Relaxed), total_bytes: total, current });
        sh.reporting.store(0, Ordering::Relaxed);
    };
    // (issue 6933) every member of a ZIP can be unpacked on its own, so a ZIP of videos had a file per processor thread being read
    // and written at once: on a hard disk the head goes back and forth between all of them. Many small files keep the threads,
    // and so do RAR and 7z, whose decoding needs them.
    let one_by_one = quick && big_files(total, files) && zip.is_some_and(|z| crate::direct::spinning(z) || crate::direct::spinning(dest));
    let threads = if one_by_one { 1 } else { rarchive::threads() };
    // a solid archive decodes on one thread, which would also create every file, one by one
    let pool = (a.is_solid() && small > 1).then(|| parwrite::ParWriter::new(parwrite::threads().min(small), sh.direct));
    let result = std::thread::scope(|s| {
        let (tx, rx) = std::sync::mpsc::channel();
        let (a, sh) = (&a, &sh);
        s.spawn(move || {
            let mut r = a.extract_parallel(threads, || DiskSink { sh, open: None, pool: pool.as_ref(), small: None, link: None, copy: None });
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
            let r = r.and_then(|()| write_copies(sh).map_err(rarchive::Error::Io));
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
    let mut stats = sh.stats.into_inner().unwrap();
    sh.links.into_inner().unwrap().make(dest, only, &sh.mark, &mut sh.relinked.into_inner().unwrap(), &mut stats)?;
    Ok(stats)
}
