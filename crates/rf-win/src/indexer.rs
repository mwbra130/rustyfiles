//! Keeps [`crate::nameindex::Index`]es of chosen roots (drives) ready for searching.
//!
//! [`start`] loads each root's saved index (usable at once), then catches up with what changed
//! while the app wasn't running: from the volume's change journal when it can tell (only the
//! changed folders are listed again, see [`crate::usn`]), else by walking the root again in the
//! background and swapping the fresh index in. A recursive watcher on
//! each root collects changed folders; once a second they are listed again
//! ([`crate::nameindex::Index::refresh_dirs`]). Indexes are saved after a build and at most every
//! ten minutes while they change. [`stop`] ends it all.
//!
//! An index nobody searches for a while is let go of ([`SLEEP_AFTER`]): it is the biggest thing a rustyfiles in the background holds
//! (about 70 MB for 2.7 million files). The saved file and the change journal bring it back at the next search, or already when
//! HyperSearch opens ([`wake`]). Only where the volume has a journal: elsewhere what changed meanwhile would be missed.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use notify::{RecursiveMode, Watcher};
use parking_lot::{Condvar, Mutex, RwLock, RwLockReadGuard};

use crate::nameindex::Index;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Nothing usable yet: the first walk is running.
    Building,
    /// Searchable (a saved index may be refreshing behind it).
    Ready,
    /// The root couldn't be indexed.
    Failed,
}

struct Slot {
    root: PathBuf,
    file: PathBuf,
    index: RwLock<Option<Index>>,
    /// The index is let go of and comes back when it is asked for ([`doze`]). Set before the index goes, cleared after it is back.
    asleep: AtomicBool,
    /// How many entries it had then, for [`status`].
    slept_entries: AtomicUsize,
    state: AtomicU8,
    dirty: Mutex<HashSet<PathBuf>>,
    changed_since_save: AtomicBool,
    /// Followed through the volume's change journal (NTFS) instead of a recursive watcher.
    journaled: bool,
    /// A disk with a seek penalty (a hard drive): every walk of it waits until the PC is idle.
    spinning: bool,
    /// A network share (SMB): walked like any root, but its watcher is not to be trusted — a
    /// re-walk keeps it honest (see [`follow`]).
    network: bool,
    /// A cloud drive (Google Drive for desktop and the like): a fixed, internal volume with no
    /// change journal. Its watcher misses what changed on the other side (a file added on the
    /// web or another PC), so it is walked again now and then, like a share.
    cloud: bool,
    /// A re-walk of a network root is running on a thread of its own.
    rescanning: AtomicBool,
    /// The folder of the saved indexes: changes in it are not the root's.
    ignore: PathBuf,
    /// Serializes `.tmp` / `.rfidx` writes for this slot.
    save_lock: Mutex<()>,
    /// The recursive watcher on the root (none on a journaled root), and since when the root is let go of ([`release_drive`]).
    hold: Mutex<Hold>,
    /// Entries listed so far by the running build (0 when none is running).
    progress: Arc<AtomicUsize>,
}

#[derive(Default)]
struct Hold {
    watcher: Option<notify::RecommendedWatcher>,
    released: Option<Instant>,
}

/// How long a root that was let go of for an eject is left alone before it is watched again, if it is still there.
const RELEASE_GRACE: Duration = Duration::from_secs(20);

/// A recursive watcher on the slot's root that collects the folders something changed in. The watcher holds the root's folder
/// open for as long as it lives.
fn watch(slot: &Arc<Slot>) -> Option<notify::RecommendedWatcher> {
    // (weak: the watcher is kept in the slot itself)
    let weak = Arc::downgrade(slot);
    let made = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        let Ok(ev) = res else { return };
        if matches!(ev.kind, notify::EventKind::Access(_)) {
            return;
        }
        let Some(slot) = weak.upgrade() else { return };
        let mut d = slot.dirty.lock();
        for p in ev.paths {
            if p.starts_with(&slot.ignore) {
                continue;
            }
            if let Some(parent) = p.parent() {
                d.insert(parent.to_path_buf());
            }
        }
    });
    match made {
        Ok(mut w) => match w.watch(&slot.root, RecursiveMode::Recursive) {
            Ok(()) => Some(w),
            Err(e) => {
                log::info!("indexer: no watch on {}: {e}", slot.root.display());
                None
            }
        },
        Err(e) => {
            log::info!("indexer: watcher: {e}");
            None
        }
    }
}

/// Whether `root` is on drive `letter` (`D:\...`).
fn on_drive(root: &Path, letter: char) -> bool {
    let s = root.to_string_lossy();
    let mut c = s.chars();
    c.next().is_some_and(|l| l.eq_ignore_ascii_case(&letter)) && c.next() == Some(':')
}

/// Lets go of every indexed root on drive `letter`, for an eject: the watcher on it is closed and the root is left alone until it
/// has stayed for [`RELEASE_GRACE`] (then it is watched again and walked once the PC is idle, as what changed meanwhile was not
/// seen). Gives the number of roots let go of.
///
/// WHY (issue 622, measured on 2026-12-05 on an external SSD formatted exFAT: `holders_probe` and the log of a failed eject both
/// showed this process holding `\\?\D:\` as "a folder being watched"). A volume with no change journal (exFAT, FAT32) is followed
/// with a recursive watcher on its root, which keeps the root open for good. A tab on the drive goes Home when the drive is to be
/// removed; this watcher did not hear of it, so an indexed external disk without a journal could never be ejected while
/// rustyfiles ran, from its own sidebar or from Windows. Not covered: a walk of the drive that is running at that moment (it
/// holds folders open until it ends).
pub fn release_drive(letter: char) -> usize {
    let slots: Vec<Arc<Slot>> = service().lock().as_ref().map(|s| s.slots.clone()).unwrap_or_default();
    let mut n = 0;
    for slot in slots.iter().filter(|s| !s.journaled && !s.network && on_drive(&s.root, letter)) {
        release(slot);
        n += 1;
        log::info!("indexer: {} is let go of for an eject", slot.root.display());
    }
    n
}

fn release(slot: &Slot) {
    let watcher = {
        let mut h = slot.hold.lock();
        h.released = Some(Instant::now());
        h.watcher.take()
    };
    // (dropped outside the lock: closing it waits for its thread)
    drop(watcher);
}

/// How long nobody has touched the keyboard or mouse before a walk that can wait starts: a walk reads the whole drive (minutes and
/// audible on a hard drive, a burst on every core on an SSD). WHY (Discord, 2026-11-23: fans at full speed for days on an older PC
/// with hard drives, gone once rustyfiles was uninstalled).
const IDLE_BEFORE_WALK: Duration = Duration::from_secs(60);

/// How often a network root (SMB) is walked again whole: its change reports cannot be counted on
/// (a watcher on a share may report nothing at all), so this is what keeps its index honest.
const RESCAN_NETWORK: Duration = Duration::from_secs(30 * 60);

/// Time since the last keyboard or mouse input in this session.
fn idle_for() -> Duration {
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut li = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    if !unsafe { GetLastInputInfo(&mut li) }.as_bool() {
        return Duration::MAX;
    }
    Duration::from_millis(unsafe { GetTickCount() }.wrapping_sub(li.dwTime) as u64)
}

/// Waits until the PC has been idle for [`IDLE_BEFORE_WALK`]; false when cancelled meanwhile.
fn wait_until_idle(root: &Path, cancel: &AtomicBool) -> bool {
    // (tests walk temporary folders and must not wait for the person at the keyboard)
    if cfg!(test) {
        return true;
    }
    let mut said = false;
    while !cancel.load(Ordering::Relaxed) {
        if idle_for() >= IDLE_BEFORE_WALK {
            return true;
        }
        if !said {
            log::info!("indexer: {}: walking once the PC is idle", root.display());
            said = true;
        }
        std::thread::sleep(Duration::from_secs(5));
    }
    false
}

/// How long a first or prompted walk of a non-journaled root may run before it is given up.
/// On a spinning disk the walk can legitimately take minutes (one thread, background
/// priority, see `walk`), so this is not a deadline for honest walks: it is the bound past
/// which a walk is not making progress anyone can see, and stopping it costs little (nothing
/// is swapped in, and the saved index keeps answering searches) while walking on costs the
/// drive, the CPU and the fan for as long as it runs. A walk still running at the limit is
/// cancelled, marked stuck ([`STUCK_QUIET`]), and the root is left alone until it is quiet:
/// nothing is walked again inside that window, so a machine that is busy for its own reasons
/// is never whole-walked over and over by us.
///
/// WHY (issue 2839: rustyfiles burning CPU and metadata I/O for hours while sitting idle in
/// the dock, no file operation by the user, ~157k "other" I/O operations a second and
/// several cores). A non-journaled root is followed by a recursive watcher and refreshed
/// once a second from it, and a volume that is busy for its own reasons (a sync client's
/// backfill, a build, a backup writing under the root) reports thousands of changes a
/// second; listing those folders again, and our own saved index under the root, keeps the
/// reports coming. Nothing in that loop ever gives up: the refresh runs every second for as
/// long as the reports do, and a re-walk started from it finishes only when the reports
/// stop. The bound above and the quiet below are what breaks it: past the limit the walk is
/// cancelled and the root is not touched again until it has been quiet for a while, so an
/// idle process stops burning the machine even on a volume that never settles on its own.
const STUCK_WALK_LIMIT: Duration = Duration::from_secs(5 * 60);
/// How long a stuck root is left alone before it is walked again: the volume gets this long
/// quiet to settle down (its own storms end inside it), and a walk that starts while it is
/// still storming ends the same way, without the drive having been whole-walked in between.
/// The PC being idle for [`STUCK_IDLE`] brings the wait forward; the quiet is the floor.
const STUCK_QUIET: Duration = Duration::from_secs(10 * 60);
/// How long the PC must have been idle before a root given up as stuck is walked again
/// anyway: a machine nobody has touched for a while is the only time a whole walk that
/// might run long is wanted.
const STUCK_IDLE: Duration = Duration::from_secs(2 * 60);
/// When a root's walk was given up as stuck: [`STUCK_WALK_LIMIT`] on a walk that would not
/// finish. `None` when no root is stuck. Only one root is ever walked at a time here (see
/// [`quota`]), so one mark is enough.
static STUCK: parking_lot::Mutex<Option<(PathBuf, Instant)>> = parking_lot::Mutex::new(None);

/// What a walk of a non-journaled root is allowed to do, and for how long, before it is
/// given up as stuck and the root is left alone for [`STUCK_QUIET`] (see [`mark_stuck`]).
/// Pure: the turns of [`follow`] and the give-up in [`run`] read it, the tests walk both
/// sides without waiting for the person at the keyboard.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Quota {
    /// Walk now: no walk of this root is stuck, or the quiet has passed, or the PC has been
    /// idle long enough ([`STUCK_IDLE`]).
    Go,
    /// A walk of this root was given up; wait until the quiet passes (or the PC idles).
    Wait,
    /// Cancel the walk in progress: it has run past [`STUCK_WALK_LIMIT`].
    GiveUp,
}

/// Whether a walk of `root` may start, and whether one still running has run out of its
/// allowance. `started`: when the walk in progress began (`None` in [`follow`], where no
/// walk runs and only the start gate matters). `idle`: how long nobody has touched the
/// keyboard or mouse. `now`: the present instant.
fn quota(root: &Path, started: Option<Instant>, now: Instant, idle: Duration) -> Quota {
    if let Some(since) = started
        && now.duration_since(since) >= STUCK_WALK_LIMIT
    {
        return Quota::GiveUp;
    }
    let stuck = STUCK.lock();
    let Some((stuck_root, given_up)) = stuck.as_ref() else { return Quota::Go };
    if stuck_root != root {
        return Quota::Go;
    }
    if now.duration_since(*given_up) >= STUCK_QUIET || idle >= STUCK_IDLE {
        return Quota::Go;
    }
    Quota::Wait
}

/// Gives up a walk of `root` that has run past [`STUCK_WALK_LIMIT`]: marks it stuck now, so
/// nothing walks it again until [`quota`] says Go. The caller cancels the walk.
fn mark_stuck(root: &Path) {
    *STUCK.lock() = Some((root.to_path_buf(), Instant::now()));
    log::info!(
        "indexer: {} is not walked again for a while: a walk of it did not finish in {} s (issue 2839)",
        root.display(),
        STUCK_WALK_LIMIT.as_secs()
    );
}

/// Clears the stuck mark of `root` (a walk finished): the next walk is walked normally.
fn clear_stuck(root: &Path) {
    let mut g = STUCK.lock();
    if g.as_ref().is_some_and(|(r, _)| r == root) {
        *g = None;
    }
}

struct Service {
    slots: Vec<Arc<Slot>>,
    workers: Vec<Worker>,
}

/// The thread of one root, stopped on its own when the root's drive is plugged in again ([`drives_arrived`]).
struct Worker {
    root: PathBuf,
    cancel: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

static SERVICE: OnceLock<Mutex<Option<Service>>> = OnceLock::new();

fn service() -> &'static Mutex<Option<Service>> {
    SERVICE.get_or_init(|| Mutex::new(None))
}

fn file_for(dir: &Path, root: &Path) -> PathBuf {
    let tag: String = root.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect();
    dir.join(format!("{}.rfidx", tag.trim_matches('_')))
}

/// Indexes `roots`, saving the indexes in `dir`. Replaces a running set.
pub fn start(roots: Vec<PathBuf>, dir: PathBuf) {
    stop();
    let _ = std::fs::create_dir_all(&dir);
    wake();
    let slots: Vec<Arc<Slot>> = roots.into_iter().map(|root| new_slot(root, &dir)).collect();
    let workers = slots.iter().filter_map(work).collect();
    *service().lock() = Some(Service { slots, workers });
}

fn new_slot(root: PathBuf, dir: &Path) -> Arc<Slot> {
    let journaled = crate::usn::query(&root).is_some();
    let spinning = crate::drives::seek_penalty(&root) == Some(true);
    let network = crate::drives::is_network_path(&root);
    let cloud = !journaled && !network && is_cloud_drive(&root);
    let slot = Arc::new(Slot {
        file: file_for(dir, &root),
        root,
        index: RwLock::new(None),
        asleep: AtomicBool::new(false),
        slept_entries: AtomicUsize::new(0),
        state: AtomicU8::new(State::Building as u8),
        dirty: Mutex::new(HashSet::new()),
        changed_since_save: AtomicBool::new(false),
        journaled,
        spinning,
        network,
        cloud,
        rescanning: AtomicBool::new(false),
        ignore: dir.to_path_buf(),
        save_lock: Mutex::new(()),
        hold: Mutex::new(Hold::default()),
        progress: Arc::new(AtomicUsize::new(0)),
    });
    // NTFS: the change journal says which folders changed, once a second (cheaper than a
    // watcher on a whole drive, which a build floods with events, and it can't overflow)
    if slot.journaled {
        return slot;
    }
    // changed folders, collected from the start (a walk running meanwhile misses nothing:
    // the fresh index is refreshed with them once it's swapped in)
    slot.hold.lock().watcher = watch(&slot);
    slot
}

fn work(slot: &Arc<Slot>) -> Option<Worker> {
    let cancel = Arc::new(AtomicBool::new(false));
    let (root, slot, stop) = (slot.root.clone(), slot.clone(), cancel.clone());
    let thread = std::thread::Builder::new().name("rf-indexer".into()).spawn(move || run(slot, stop)).ok()?;
    Some(Worker { root, cancel, thread })
}

/// The drives `letters` were plugged in while the index runs: those of `roots` that are on them are indexed from now on, the
/// other roots are not touched. A root that was indexed before its drive went away starts over from its saved index, as at the
/// start of the program: its watcher ended with the drive, and another disk may have the letter now. (What the old one still had
/// in memory is not saved: the saved index is brought up to date anyway.) Blocks until the old threads have ended.
pub fn drives_arrived(letters: &[char], roots: Vec<PathBuf>, dir: &Path) {
    let on_them = |root: &Path| letters.iter().any(|&l| on_drive(root, l));
    let roots: Vec<PathBuf> = roots.into_iter().filter(|r| on_them(r)).collect();
    if roots.is_empty() {
        return;
    }
    let (slots, workers): (Vec<Arc<Slot>>, Vec<Worker>) = {
        let mut g = service().lock();
        let Some(s) = g.as_mut() else { return };
        let (slots, keep) = std::mem::take(&mut s.slots).into_iter().partition(|slot| on_them(&slot.root));
        s.slots = keep;
        let (workers, keep) = std::mem::take(&mut s.workers).into_iter().partition(|w| on_them(&w.root));
        s.workers = keep;
        (slots, workers)
    };
    end(&slots, workers);
    let slots: Vec<Arc<Slot>> = roots.into_iter().map(|root| new_slot(root, dir)).collect();
    let mut g = service().lock();
    // (stopped meanwhile: the program is closing)
    let Some(s) = g.as_mut() else { return };
    for slot in slots {
        log::info!("indexer: {} was plugged in", slot.root.display());
        s.workers.extend(work(&slot));
        s.slots.push(slot);
    }
}

/// Stops the threads of `slots` and waits for them.
fn end(slots: &[Arc<Slot>], workers: Vec<Worker>) {
    for w in &workers {
        w.cancel.store(true, Ordering::Relaxed);
    }
    for slot in slots {
        // (the watcher's callback only holds the slot weakly, but the slot holds the watcher: let it go here)
        let watcher = slot.hold.lock().watcher.take();
        drop(watcher);
    }
    for w in workers {
        let _ = w.thread.join();
    }
}

/// Throws away the saved indexes in `dir` that were made while other folders were left out than `left_out` (the user's choices:
/// paths, and names that count on every drive), so that the next [`start`] walks those roots anew. A saved index is only brought up to date with what changed on the disk:
/// it kept the contents of a folder left out since, and answered "nothing found" inside one let in again (issue 1230). The choices
/// are kept beside the indexes, so one made while rustyfiles did not run, or while the index was off, counts too. Stops a running
/// set when there is something to throw away: it would save its indexes again.
pub fn forget_made_otherwise(dir: &Path, left_out: &[String]) {
    let kept = dir.join("left-out.txt");
    let mut now: Vec<String> = left_out.iter().map(|f| f.trim_end_matches('\\').to_lowercase()).collect();
    now.sort();
    now.dedup();
    // (no file: a version before this one made the indexes, and may have missed every choice there is)
    let text = std::fs::read_to_string(&kept).unwrap_or_default();
    let before: Vec<&str> = text.lines().collect();
    let gone = before.iter().copied().filter(|b| !now.iter().any(|n| n == b));
    let changed: Vec<&str> = gone.chain(now.iter().map(String::as_str).filter(|n| !before.contains(n))).collect();
    if changed.is_empty() {
        return;
    }
    stop();
    // (by the files' names, not by the roots of today: a drive that is not indexed now can be again later)
    let mut files: HashSet<PathBuf> = changed.iter().flat_map(|c| Path::new(c).ancestors()).map(|root| file_for(dir, root)).collect();
    if changed.iter().any(|c| !Path::new(c).is_absolute()) {
        files.extend(std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|f| f.extension().is_some_and(|x| x == "rfidx")));
    }
    // (one that could not be removed: the choices are not noted, so the next start tries again)
    if !files.iter().map(|f| remove_saved(f)).fold(true, |all, gone| all & gone) {
        return;
    }
    let _ = std::fs::create_dir_all(dir);
    if let Err(e) = std::fs::write(&kept, now.join("\n")) {
        log::info!("indexer: writing {}: {e}", kept.display());
    }
}

/// Whether the index file is gone.
fn remove_saved(file: &Path) -> bool {
    let _ = std::fs::remove_file(Index::position_file(file));
    match std::fs::remove_file(file) {
        Ok(()) => log::info!("indexer: {} is made again: other folders are left out now", file.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            log::info!("indexer: removing {}: {e}", file.display());
            return false;
        }
    }
    true
}

/// Stops indexing (the indexes are dropped; saved files stay).
pub fn stop() {
    if let Some(s) = service().lock().take() {
        end(&s.slots, s.workers);
        for slot in &s.slots {
            save(slot);
        }
    }
}

fn save(slot: &Slot) {
    let _save_guard = slot.save_lock.lock();
    if !slot.changed_since_save.load(Ordering::Relaxed) {
        // unchanged: only the journal position moves on (16 bytes, not the whole file); a file
        // that doesn't match the index is written whole below
        match slot.index.read().as_ref().map(|ix| ix.save_position(&slot.file)) {
            None | Some(Ok(true)) => return,
            Some(_) => {}
        }
    }
    // compacting changes ids: the only step that needs the index to itself
    {
        let mut guard = slot.index.write();
        if let Some(ix) = guard.as_mut() {
            if ix.len() > 0 && ix.len() - ix.live() > ix.len() / 5 {
                ix.compact();
            }
        }
    }
    // writing the file only reads it: searches go on meanwhile
    if let Some(ix) = slot.index.read().as_ref() {
        // cleared before the write, so a change made while it runs is not forgotten
        slot.changed_since_save.store(false, Ordering::Relaxed);
        if let Err(e) = ix.save(&slot.file) {
            slot.changed_since_save.store(true, Ordering::Relaxed);
            log::info!("indexer: saving {}: {e}", slot.file.display());
        }
    }
}

fn run(slot: Arc<Slot>, cancel: Arc<AtomicBool>) {
    // 1. the saved index, searchable at once
    match Index::load(&slot.file) {
        Ok(ix) if ix.root() == slot.root => {
            log::info!("indexer: {} loaded, {} entries", slot.root.display(), ix.live());
            *slot.index.write() = Some(ix);
            slot.state.store(State::Ready as u8, Ordering::Relaxed);
        }
        _ => {}
    }
    // 2. what changed while the app was closed: from the change journal, else a fresh walk
    let t = Instant::now();
    // (the folders are listed with no lock held: searches use the loaded index meanwhile)
    // (the read guard must be gone before the catch-up: it ends by taking the write lock, and a guard kept to the end of the statement
    // made the thread wait for itself, holding every search of the drive behind the waiting writer: the C: index of a PC whose journal
    // still had the saved position was never searched nor saved again)
    let loaded = slot.index.read().is_some();
    let caught = loaded.then(|| crate::nameindex::catch_up_locked(&slot.index, &cancel));
    match caught {
        Some(Ok(n)) => {
            log::info!("indexer: {} caught up from the change journal in {:.2} s, {n} folders listed again", slot.root.display(), t.elapsed().as_secs_f32());
            slot.changed_since_save.store(true, Ordering::Relaxed);
            save(&slot);
            follow(slot, &cancel);
            return;
        }
        Some(Err(e)) => {
            let saved = slot.index.read().as_ref().and_then(|ix| ix.journal());
            log::info!("indexer: {}: the change journal can't tell ({e:?}; saved at {saved:?}, journal now {:?}), walking", slot.root.display(), crate::usn::query(&slot.root));
        }
        None => {}
    }
    // a walk again (the saved index stays searchable meanwhile) or any walk of a hard drive: once the PC is idle. Only an SSD's first
    // walk starts at once: until it is done there is nothing to search. A non-journaled root gets a bounded
    // first walk (issue 2839, see STUCK_WALK_LIMIT): the walk runs on its own thread with its own
    // cancel flag, so this one can give it up at the limit and go on to `follow` (which holds the
    // watcher and the quota for everything below) instead of walking the drive for ever. A
    // journaled root keeps the plain walk: its follow is through the journal, which never floods.
    if (loaded || slot.spinning) && !wait_until_idle(&slot.root, &cancel) {
        return;
    }
    if slot.journaled {
        slot.progress.store(0, Ordering::Relaxed);
        let fresh = Index::build_counting(&slot.root, &cancel, &slot.progress);
        slot.progress.store(0, Ordering::Relaxed);
        finish_walk(&slot, fresh);
        follow(slot, &cancel);
        return;
    }
    let walk_stop = Arc::new(AtomicBool::new(false));
    let started = Instant::now();
    let (s2, w2) = (slot.clone(), walk_stop.clone());
    let walk = std::thread::Builder::new().name("rf-indexer-walk".into()).spawn(move || {
        s2.progress.store(0, Ordering::Relaxed);
        // (the walk's own flag: the give-up below, or a cancel of the whole indexer, raises it)
        let fresh = Index::build_counting(&s2.root, &w2, &s2.progress);
        s2.progress.store(0, Ordering::Relaxed);
        let stopped = w2.load(Ordering::Relaxed);
        (fresh, stopped)
    });
    let fresh = match walk {
        Ok(handle) => {
            while !handle.is_finished() && quota(&slot.root, Some(started), Instant::now(), idle_for()) != Quota::GiveUp && !cancel.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_secs(1));
            }
            if cancel.load(Ordering::Relaxed) {
                walk_stop.store(true, Ordering::Relaxed);
            }
            if !handle.is_finished() && quota(&slot.root, Some(started), Instant::now(), idle_for()) == Quota::GiveUp {
                walk_stop.store(true, Ordering::Relaxed);
                mark_stuck(&slot.root);
                log::info!("indexer: {}: giving up a walk that did not finish in {} s (issue 2839)", slot.root.display(), started.elapsed().as_secs());
                // (joined below; the walk stops at its next folder)
            }
            match handle.join() {
                Ok((fresh, stopped)) => Some((fresh, stopped)),
                Err(_) => None,
            }
        }
        Err(_) => None,
    };
    match fresh {
        Some((fresh, stopped)) if !stopped && !cancel.load(Ordering::Relaxed) => {
            clear_stuck(&slot.root);
            finish_walk(&slot, fresh);
        }
        _ => {
            // given up (or cancelled): nothing is swapped in; the saved index, if any, keeps
            // answering searches and `follow` holds the root through its quota from here
        }
    }
    follow(slot, &cancel);
}

/// Swaps a finished walk in, or marks the root failed when there is nothing to search and
/// nothing was saved before. Journaled and bounded walks both end here (the fitted walk's
/// timing is logged by the caller, in the walk thread's own terms).
///
/// A drive that went away during the walk leaves only a part of its files in it, or none: that is not swapped in, and above all
/// not saved over the index on disk, which is right again once the drive is back.
fn finish_walk(slot: &Slot, fresh: Index) {
    if !slot.root.exists() {
        log::info!("indexer: {} went away during the walk, which is not used", slot.root.display());
        if slot.index.read().is_none() {
            slot.state.store(State::Failed as u8, Ordering::Relaxed);
        }
        return;
    }
    if fresh.is_empty() && slot.index.read().is_none() {
        slot.state.store(State::Failed as u8, Ordering::Relaxed);
    } else {
        *slot.index.write() = Some(fresh);
        slot.state.store(State::Ready as u8, Ordering::Relaxed);
        slot.changed_since_save.store(true, Ordering::Relaxed);
        save(slot);
    }
}

/// How often an unchanged index's journal position is saved (56 bytes in a file of its own, not the index file: issue 2145).
/// Every five minutes: a crash then re-reads at most that much of the change journal, and a quiet drive is written twelve times
/// an hour instead of sixty.
const POSITION_EVERY: Duration = Duration::from_secs(5 * 60);

/// How often a changed index is written whole (the whole file, MBs on a busy drive: issue 2145 saw it every ten minutes, about 860 MB
/// a day for a 6 MB index). A start brings an index that is older than that up to date from the change journal ([`Index::catch_up`]),
/// so a crash costs re-reading the half hour's changes; only a journal that no longer holds them, or more than 200 000 records, means
/// a walk again. A volume with no journal is walked at every start anyway, whatever was saved. A clean stop saves whole as before.
const WHOLE_SAVE_EVERY: Duration = Duration::from_secs(30 * 60);

/// 3. keeps up with changes until cancelled.
fn follow(slot: Arc<Slot>, cancel: &Arc<AtomicBool>) {
    if slot.journaled {
        return follow_journal(&slot, cancel);
    }
    let mut last_save = Instant::now();
    // A share's change reports are not to be trusted (many servers send few or none): once in
    // a while the root is walked again on a thread of its own, so a forgotten rename or a
    // dropped watch does not grow into a stale index. The index on hand keeps answering
    // searches meanwhile, and an empty walk (the share away) changes nothing.
    let rescan_period = (slot.network || slot.cloud).then_some(RESCAN_NETWORK);
    let mut last_rescan = Instant::now();
    // The journal position one round ago: by now the watcher has reported every change
    // before it and the folders were listed again, so the saved index is current up to there
    // (a start reads from it; reading a little twice costs nothing).
    let mut seen = crate::usn::query(&slot.root).map(|j| j.next);
    // A walk given up as stuck (issue 2839) holds the root quiet here: nothing is listed or
    // refreshed while the quota says wait, so a busy volume is not kept busy by us listing it
    // again every second. The dirty folders the watcher reports meanwhile are left in
    // `slot.dirty` for the turn that walks again; the index on hand keeps answering searches.
    let mut said_stuck = false;
    while !cancel.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_secs(1));
        if quota(&slot.root, None, Instant::now(), idle_for()) == Quota::Wait {
            if !said_stuck {
                log::info!("indexer: {} is left alone until it is quiet (issue 2839)", slot.root.display());
                said_stuck = true;
            }
            continue;
        }
        said_stuck = false;
        // let go of for an eject ([`release_drive`]): nothing on the drive is touched until it has stayed past the grace time; then
        // it is watched again, and walked again once the PC is idle (what changed meanwhile was not seen)
        let released = slot.hold.lock().released;
        if let Some(since) = released {
            if since.elapsed() < RELEASE_GRACE || !slot.root.exists() {
                continue;
            }
            let again = watch(&slot);
            let stayed = {
                let mut h = slot.hold.lock();
                // (let go of again while the watcher was being made: it stays let go of, and this watcher is dropped)
                let same = h.released == Some(since);
                if same {
                    h.released = None;
                    h.watcher = again;
                }
                same
            };
            if !stayed {
                continue;
            }
            log::info!("indexer: {} stayed: watched again", slot.root.display());
            if quota(&slot.root, None, Instant::now(), idle_for()) == Quota::Go && !slot.rescanning.swap(true, Ordering::Relaxed) {
                let (s2, c2) = (slot.clone(), cancel.clone());
                let _ = std::thread::Builder::new().name("rf-indexer".into()).spawn(move || {
                    if wait_until_idle(&s2.root, &c2) && s2.hold.lock().released.is_none() {
                        let fresh = Index::build(&s2.root, &c2);
                        if !c2.load(Ordering::Relaxed) && !fresh.is_empty() && s2.hold.lock().released.is_none() {
                            *s2.index.write() = Some(fresh);
                            s2.changed_since_save.store(true, Ordering::Relaxed);
                            save(&s2);
                        }
                    }
                    s2.rescanning.store(false, Ordering::Relaxed);
                });
            }
        }
        let now = crate::usn::query(&slot.root).map(|j| j.next);
        let dirs: Vec<PathBuf> = slot.dirty.lock().drain().collect();
        if !dirs.is_empty() {
            crate::nameindex::refresh_locked(&slot.index, &dirs, cancel);
            slot.changed_since_save.store(true, Ordering::Relaxed);
        }
        if let Some(next) = seen {
            if let Some(ix) = slot.index.write().as_mut() {
                ix.set_journal_next(next);
            }
        }
        seen = now;
        // (the time first: the flag is taken only for a re-walk that starts here. Taken before the time check, it was set on the first
        // round and never cleared, so a share or cloud drive was never walked again, nor walked after it came back from an eject)
        if let Some(period) = rescan_period
            && quota(&slot.root, None, Instant::now(), idle_for()) == Quota::Go
            && last_rescan.elapsed() >= period
            && !slot.rescanning.swap(true, Ordering::Relaxed)
        {
            last_rescan = Instant::now();
            let (s2, c2) = (slot.clone(), cancel.clone());
            let _ = std::thread::Builder::new().name("rf-indexer".into()).spawn(move || {
                s2.progress.store(0, Ordering::Relaxed);
                let fresh = Index::build_counting(&s2.root, &c2, &s2.progress);
                s2.progress.store(0, Ordering::Relaxed);
                if !c2.load(Ordering::Relaxed) && !fresh.is_empty() {
                    log::info!("indexer: {} re-walked, {} entries", s2.root.display(), fresh.live());
                    *s2.index.write() = Some(fresh);
                    s2.changed_since_save.store(true, Ordering::Relaxed);
                    save(&s2);
                }
                s2.rescanning.store(false, Ordering::Relaxed);
            });
        }
        // the position alone every few minutes (a crash or a shutdown then costs little re-reading),
        // the whole index at most every half hour when it changed
        if !slot.changed_since_save.load(Ordering::Relaxed) && last_save.elapsed() > POSITION_EVERY {
            save(slot.as_ref());
            last_save = Instant::now();
        } else if last_save.elapsed() > WHOLE_SAVE_EVERY {
            save(&slot);
            last_save = Instant::now();
        }
    }
}

/// How long a search waits for an index that is being changed (a refresh swaps it in within milliseconds). Longer means something holds
/// it far too long: the search then answers `None` (the disk is searched instead) rather than hang the search box with it.
const SEARCH_WAIT: Duration = Duration::from_secs(2);

/// How long an index stays in memory after the last search.
const SLEEP_AFTER: Duration = Duration::from_secs(5 * 60);

/// How often the change journal is looked at while the index is let go of.
const JOURNAL_LOOK: Duration = Duration::from_secs(60);

/// When the indexes were last asked for, and the bell that wakes the threads that let theirs go.
static LAST_USE: Mutex<Option<Instant>> = Mutex::new(None);
static BELL: Condvar = Condvar::new();

/// The indexes are about to be searched (HyperSearch opened): one that was let go of is read again now, so that the first letters
/// find it. Returns at once.
pub fn wake() {
    *LAST_USE.lock() = Some(Instant::now());
    BELL.notify_all();
}

/// Whether nobody has searched for `after`.
fn unused_for(after: Duration) -> bool {
    LAST_USE.lock().is_none_or(|t| t.elapsed() >= after)
}

/// The index of a slot for a search, read again first when it was let go of. `None`: there is none, or it did not come in time.
fn index_of(slot: &Slot) -> Option<RwLockReadGuard<'_, Option<Index>>> {
    wake();
    let until = Instant::now() + SEARCH_WAIT;
    loop {
        let g = slot.index.try_read_until(until)?;
        if g.is_some() {
            return Some(g);
        }
        drop(g);
        if !slot.asleep.load(Ordering::Acquire) || Instant::now() >= until {
            return None;
        }
        // (said again: it may have gone to sleep between the first call and now)
        wake();
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Saves the index and lets go of it. The journal position it is current with, or `None` when it could not be saved: then it stays.
fn doze(slot: &Slot) -> Option<(u64, i64)> {
    save(slot);
    if slot.changed_since_save.load(Ordering::Relaxed) {
        return None;
    }
    let mut g = slot.index.write();
    let ix = g.as_ref()?;
    let at = ix.journal()?;
    slot.slept_entries.store(ix.live(), Ordering::Relaxed);
    slot.asleep.store(true, Ordering::Release);
    *g = None;
    Some(at)
}

/// Whether a sleeping index saved at `at` has to be brought up to date now: half of what the journal holds has gone by since (once
/// Windows drops records the index has not seen, only a walk of the whole drive helps), or it is another journal.
fn journal_presses(j: Option<crate::usn::Journal>, at: (u64, i64)) -> bool {
    j.is_some_and(|j| j.id != at.0 || at.1 < j.first || j.next - at.1 > j.max / 2)
}

/// Which of `roots` holds `under`, the most specific one (the longest) winning: a cloud folder's own index (`D:\Cloud`) answers
/// for what is inside it, not the drive's (`D:\`), which may have been built while that folder was left out and so lacks it
/// (issue 3245: `.find` took the first root that matched, and the drives come before the cloud folders in the list).
fn most_specific_root<'a>(roots: impl Iterator<Item = &'a Path>, under: &Path) -> Option<usize> {
    // Compare whole folder names even when the case differs. CloudBackup is outside Cloud.
    let lower = PathBuf::from(under.to_string_lossy().to_lowercase());
    roots
        .enumerate()
        .filter(|(_, root)| under.starts_with(root) || lower.starts_with(&root.to_string_lossy().to_lowercase()))
        .max_by_key(|(_, root)| root.as_os_str().len())
        .map(|(i, _)| i)
}

/// Searches the index whose root holds `under`: `None` when no ready index covers it (search
/// the disk then).
pub fn search(pattern: &str, under: &Path, include_hidden: bool, max: usize) -> Option<Vec<PathBuf>> {
    let slot = {
        let g = service().lock();
        let s = g.as_ref()?;
        s.slots.get(most_specific_root(s.slots.iter().map(|s| s.root.as_path()), under)?)?.clone()
    };
    if slot.state.load(Ordering::Relaxed) != State::Ready as u8 {
        return None;
    }
    let ix = index_of(&slot)?;
    ix.as_ref()?.search(pattern, Some(under), include_hidden, max)
}

/// [`search`] with the best matches first ([`Index::search_ranked`]): `rank` scores a name.
pub fn search_ranked(pattern: &str, under: &Path, include_hidden: bool, max: usize, rank: &(dyn Fn(&str) -> Option<i32> + Sync)) -> Option<Vec<(i32, PathBuf)>> {
    let slot = {
        let g = service().lock();
        let s = g.as_ref()?;
        s.slots.get(most_specific_root(s.slots.iter().map(|s| s.root.as_path()), under)?)?.clone()
    };
    if slot.state.load(Ordering::Relaxed) != State::Ready as u8 {
        return None;
    }
    let ix = index_of(&slot)?;
    ix.as_ref()?.search_ranked(pattern, Some(under), include_hidden, max, rank)
}

/// Every different name of the index of `under`, best first by `rank` ([`Index::search_every_name`]).
pub fn search_every_name(under: &Path, include_hidden: bool, max: usize, rank: &(dyn Fn(&str) -> Option<i32> + Sync)) -> Option<Vec<(i32, PathBuf)>> {
    let slot = {
        let g = service().lock();
        let s = g.as_ref()?;
        s.slots.get(most_specific_root(s.slots.iter().map(|s| s.root.as_path()), under)?)?.clone()
    };
    if slot.state.load(Ordering::Relaxed) != State::Ready as u8 {
        return None;
    }
    let ix = index_of(&slot)?;
    ix.as_ref()?.search_every_name(Some(under), include_hidden, max, rank)
}

/// [`search_ranked`] with folder flags and optional folder-only filtering ([`Index::search_ranked_entries`]).
pub fn search_ranked_entries(
    pattern: &str,
    under: &Path,
    include_hidden: bool,
    dirs_only: bool,
    max: usize,
    rank: &(dyn Fn(&str) -> Option<i32> + Sync),
) -> Option<Vec<(i32, PathBuf, bool)>> {
    let slot = {
        let g = service().lock();
        let s = g.as_ref()?;
        s.slots.get(most_specific_root(s.slots.iter().map(|s| s.root.as_path()), under)?)?.clone()
    };
    if slot.state.load(Ordering::Relaxed) != State::Ready as u8 {
        return None;
    }
    let ix = index_of(&slot)?;
    ix.as_ref()?.search_ranked_entries(pattern, Some(under), include_hidden, dirs_only, max, rank)
}

/// (root, state, live entries, bytes in memory) per root.
pub fn status() -> Vec<(PathBuf, State, usize, usize)> {
    let g = service().lock();
    let Some(s) = g.as_ref() else { return Vec::new() };
    s.slots
        .iter()
        .map(|slot| {
            let state = match slot.state.load(Ordering::Relaxed) {
                x if x == State::Ready as u8 => State::Ready,
                x if x == State::Failed as u8 => State::Failed,
                _ => State::Building,
            };
            let asleep = if slot.asleep.load(Ordering::Acquire) { slot.slept_entries.load(Ordering::Relaxed) } else { 0 };
            let (live, mem) = slot.index.try_read().and_then(|i| i.as_ref().map(|i| (i.live(), i.memory()))).unwrap_or((asleep, 0));
            (slot.root.clone(), state, live, mem)
        })
        .collect()
}

/// The drives worth indexing: local, fixed, NTFS or ReFS. Cloud drives (Google Drive, a
/// mounted share) and removable disks stay out: walking them would download files or wake disks.
pub fn local_roots(hard_drives: bool) -> Vec<PathBuf> {
    crate::drives::list_drives()
        .into_iter()
        .filter(indexed_by_itself)
        // hard drives only when asked for (Settings): walking one is minutes of seeking that can be heard; unknown counts as an SSD
        .filter(|d| hard_drives || crate::drives::seek_penalty(&d.root) != Some(true))
        .map(|d| d.root)
        .collect()
}

/// The roots of the drive letters the user picked (Settings): every listed letter that is
/// mounted, whatever its kind — a letter asked for by name is indexed even when it is a USB
/// disk or a share. A letter that is not mounted now is left out (and comes in when it is: [`drives_arrived`]).
pub fn roots_for_letters(letters: &[String]) -> Vec<PathBuf> {
    let want: HashSet<String> = letters
        .iter()
        .filter_map(|s| s.trim().trim_end_matches(':').trim_end_matches('\\').chars().next())
        .map(|c| c.to_ascii_uppercase().to_string())
        .collect();
    if want.is_empty() {
        return Vec::new();
    }
    crate::drives::list_drives()
        .into_iter()
        .filter(|d| want.contains(&d.letter.to_ascii_uppercase().to_string()))
        .map(|d| d.root)
        .collect()
}

/// A fixed, internal drive that is neither NTFS nor ReFS: on a PC that is a virtual cloud drive
/// (Google Drive for desktop mounts as FAT32), not a disk. Listing its folders reads names only,
/// so a walk downloads no file.
fn is_cloud_drive(root: &Path) -> bool {
    crate::drives::list_drives().iter().any(|d| d.root == root && looks_like_cloud(d))
}

/// Whether a drive is indexed without being picked by its letter: an internal fixed disk with NTFS or ReFS.
///
/// NOT AN EXTERNAL DISK (issue 622: "the drive is in use" at every eject). Windows calls a USB hard disk fixed, so it was indexed
/// like an internal one, and the index keeps a handle on the root of every drive it follows (seen on this PC with a handle list:
/// one on each indexed drive's root for as long as rustyfiles runs). A drive with an open handle cannot be ejected. A disk picked
/// by its letter in Settings is still indexed, whatever it is.
fn indexed_by_itself(d: &crate::drives::Drive) -> bool {
    d.kind == crate::drives::DriveKind::Fixed && !d.external && matches!(d.fs.to_ascii_uppercase().as_str(), "NTFS" | "REFS")
}

fn looks_like_cloud(d: &crate::drives::Drive) -> bool {
    d.kind == crate::drives::DriveKind::Fixed && !d.external && !d.fs.is_empty() && !matches!(d.fs.to_ascii_uppercase().as_str(), "NTFS" | "REFS")
}

/// Entries listed so far by each running build (a root absent when its build is over): the
/// settings' status line shows "indexing… (N entries)" instead of a bare "indexing…".
pub fn entries_so_far() -> Vec<(PathBuf, usize)> {
    let g = service().lock();
    let Some(s) = g.as_ref() else { return Vec::new() };
    s.slots
        .iter()
        .map(|slot| (slot.root.clone(), slot.progress.load(Ordering::Relaxed)))
        .collect()
}

pub fn running() -> bool {
    service().lock().is_some()
}

/// [`follow`] for a volume with a change journal: once a second the folders it names are listed
/// again ([`Index::catch_up`]). When it can't tell (records dropped while the app was suspended,
/// a reset journal, a flood of changes), the root is walked again.
fn follow_journal(slot: &Slot, cancel: &AtomicBool) {
    follow_journal_with(slot, cancel, SLEEP_AFTER);
}

fn follow_journal_with(slot: &Slot, cancel: &AtomicBool, sleep_after: Duration) {
    let mut last_save = Instant::now();
    let mut unreadable = 0;
    // while the index is let go of: since when, the journal position it was saved at, and the last look at the journal
    let mut nap: Option<(Instant, (u64, i64), Instant)> = None;
    // (one that could not be saved is not tried again every second)
    let mut no_nap_before = Instant::now();
    while !cancel.load(Ordering::Relaxed) {
        if let Some((since, at, looked)) = &mut nap {
            let wanted = {
                let mut used = LAST_USE.lock();
                if used.is_none_or(|t| t <= *since) {
                    BELL.wait_for(&mut used, Duration::from_secs(1));
                }
                used.is_some_and(|t| t > *since)
            };
            if !wanted {
                if looked.elapsed() < JOURNAL_LOOK {
                    continue;
                }
                *looked = Instant::now();
                if !journal_presses(crate::usn::query(&slot.root), *at) {
                    continue;
                }
            }
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let t = Instant::now();
            match Index::load(&slot.file) {
                Ok(ix) if ix.root() == slot.root => {
                    log::info!("indexer: {} is back in {} ms", slot.root.display(), t.elapsed().as_millis());
                    // (searched as it was saved until the catch-up right below is done)
                    *slot.index.write() = Some(ix);
                }
                // the saved file is gone or damaged: the catch-up finds no index and walks the root again
                _ => slot.state.store(State::Building as u8, Ordering::Relaxed),
            }
            slot.asleep.store(false, Ordering::Release);
            nap = None;
            last_save = Instant::now();
        } else {
            std::thread::sleep(Duration::from_secs(1));
        }
        let r = crate::nameindex::catch_up_locked(&slot.index, cancel);
        let current = r.is_ok();
        match r {
            Ok(0) => unreadable = 0,
            Ok(_) => {
                unreadable = 0;
                slot.changed_since_save.store(true, Ordering::Relaxed);
            }
            // The drive is away (an external disk unplugged or ejected): the index and its place in the journal stay as they are,
            // and the journal tells what changed once the drive is back. It was walked after ten seconds of this: the walk of a
            // drive that is not there finds nothing, and that empty index replaced the good one, in memory and then on disk.
            Err(_) if !slot.root.exists() => unreadable = 0,
            Err(crate::usn::Gap::Unreadable) if unreadable < 10 => unreadable += 1,
            Err(e) => {
                log::info!("indexer: {}: lost the change journal ({e:?}), walking again", slot.root.display());
                // (the index we have keeps answering searches until then)
                if !wait_until_idle(&slot.root, cancel) {
                    return;
                }
                slot.progress.store(0, Ordering::Relaxed);
                let fresh = Index::build_counting(&slot.root, cancel, &slot.progress);
                slot.progress.store(0, Ordering::Relaxed);
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                // (gone while the walk waited or ran: what it found is not the drive)
                if !slot.root.exists() {
                    continue;
                }
                *slot.index.write() = Some(fresh);
                slot.state.store(State::Ready as u8, Ordering::Relaxed);
                slot.changed_since_save.store(true, Ordering::Relaxed);
                unreadable = 0;
            }
        }
        if current && unused_for(sleep_after) && Instant::now() >= no_nap_before {
            match doze(slot) {
                Some(at) => {
                    let now = Instant::now();
                    nap = Some((now, at, now));
                    log::info!("indexer: {} let go of until the next search", slot.root.display());
                }
                None => no_nap_before = Instant::now() + POSITION_EVERY,
            }
            continue;
        }
        if !slot.changed_since_save.load(Ordering::Relaxed) && last_save.elapsed() > POSITION_EVERY {
            save(slot);
            last_save = Instant::now();
        } else if last_save.elapsed() > WHOLE_SAVE_EVERY {
            save(slot);
            last_save = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_index_does_not_cover_a_sibling_with_a_similar_name() {
        let drive = Path::new(r"D:\");
        let cloud = Path::new(r"D:\Cloud");
        for sibling in [r"D:\CloudBackup\Models", r"d:\CLOUD Archive"] {
            let folder = Path::new(sibling);
            assert_eq!(most_specific_root([drive, cloud].into_iter(), folder), Some(0), "{sibling}");
            assert_eq!(most_specific_root([cloud].into_iter(), folder), None, "{sibling}");
        }
    }

    #[test]
    fn a_folder_index_matches_different_case_with_or_without_a_trailing_separator() {
        let roots = [Path::new(r"D:\"), Path::new(r"D:\Cloud\")];
        for folder in [r"d:\CLOUD", r"d:\cloud\", r"D:\cLoUd\Models", "d:/cloud/Models"] {
            assert_eq!(most_specific_root(roots.into_iter(), Path::new(folder)), Some(1), "{folder}");
        }
    }

    #[test]
    fn the_most_specific_root_answers_for_a_path() {
        // issue 3245: the drive is listed before the cloud folder on it
        let roots = [Path::new(r"C:\"), Path::new(r"D:\"), Path::new(r"D:\Dmitry Novikov")];
        let pick = |under: &str| most_specific_root(roots.iter().copied(), Path::new(under));
        assert_eq!(pick(r"D:\Dmitry Novikov\Docs\a.txt"), Some(2));
        assert_eq!(pick(r"D:\Dmitry Novikov"), Some(2));
        assert_eq!(pick(r"d:\dmitry novikov\x"), Some(2));
        assert_eq!(pick(r"D:\Other\a.txt"), Some(1));
        assert_eq!(pick(r"C:\Users"), Some(0));
        assert_eq!(pick(r"E:\none"), None);
        // the order of the list does not matter
        let reversed = [Path::new(r"D:\Dmitry Novikov"), Path::new(r"D:\")];
        assert_eq!(most_specific_root(reversed.iter().copied(), Path::new(r"D:\Dmitry Novikov\x")), Some(0));
    }

    /// Issue 2839 truth table for a non-journaled root's walk quota: a walk that has run past
    /// [`STUCK_WALK_LIMIT`] without finishing is given up, and a root given up as stuck is
    /// not walked again until the quiet passes or the PC has been idle long enough; a walk
    /// that finishes clears the mark and the next one walks normally. Fails with the give-up
    /// stubbed (the long walk never ends the quota) and with the quiet stubbed to zero (the
    /// root is walked again at once).
    #[test]
    fn a_walk_given_up_as_stuck_holds_the_quiet_and_a_finished_one_clears_it() {
        let root = Path::new(r"C:\rf2839-quota-root");
        let now = Instant::now();
        let started = now - STUCK_WALK_LIMIT;
        // a walk still running at the limit is given up; one just begun is not
        assert_eq!(quota(root, Some(started), now, Duration::ZERO), Quota::GiveUp);
        assert_eq!(quota(root, Some(now), now, Duration::ZERO), Quota::Go);
        // in `follow` no walk runs: with nothing stuck, the quota is Go
        {
            let mut g = STUCK.lock();
            *g = None;
        }
        assert_eq!(quota(root, None, now, Duration::ZERO), Quota::Go);
        // stuck now: wait, unless the PC has been idle long enough
        mark_stuck(root);
        assert_eq!(quota(root, None, Instant::now(), Duration::ZERO), Quota::Wait);
        assert_eq!(quota(root, None, Instant::now(), STUCK_IDLE), Quota::Go);
        assert_eq!(quota(root, None, Instant::now() + STUCK_QUIET, Duration::ZERO), Quota::Go);
        // another root is not held by this root's mark
        assert_eq!(quota(Path::new(r"D:\other"), None, Instant::now(), Duration::ZERO), Quota::Go);
        // a finished walk clears the mark
        clear_stuck(root);
        assert_eq!(quota(root, None, Instant::now(), Duration::ZERO), Quota::Go);
        // clearing another root's mark leaves this one alone
        mark_stuck(root);
        clear_stuck(Path::new(r"E:\elsewhere"));
        assert_eq!(quota(root, None, Instant::now(), Duration::ZERO), Quota::Wait);
        clear_stuck(root);
    }

    fn plain_slot(root: &Path, dir: &Path) -> Arc<Slot> {
        Arc::new(Slot {
            root: root.to_path_buf(),
            file: file_for(dir, root),
            index: RwLock::new(None),
            asleep: AtomicBool::new(false),
            slept_entries: AtomicUsize::new(0),
            state: AtomicU8::new(State::Ready as u8),
            dirty: Mutex::new(HashSet::new()),
            changed_since_save: AtomicBool::new(false),
            journaled: false,
            spinning: false,
            network: false,
            cloud: false,
            rescanning: AtomicBool::new(false),
            ignore: dir.to_path_buf(),
            hold: Mutex::new(Hold::default()),
            progress: Arc::new(AtomicUsize::new(0)),
            save_lock: Mutex::new(()),
        })
    }

    #[test]
    fn a_sleeping_index_is_brought_up_to_date_before_the_journal_drops_what_it_missed() {
        let j = |id, first, next| Some(crate::usn::Journal { id, first, next, max: 1000 });
        assert!(!journal_presses(j(7, 0, 600), (7, 100)), "exactly half went by");
        assert!(journal_presses(j(7, 0, 601), (7, 100)));
        assert!(journal_presses(j(7, 200, 300), (7, 100)), "records it has not seen are gone already");
        assert!(journal_presses(j(8, 0, 100), (7, 100)), "another journal");
        assert!(!journal_presses(None, (7, 100)), "cannot be read now: looked at again later");
    }

    /// An index nobody searches goes, its saved file and the journal bring it back at the next search, with what changed meanwhile.
    #[test]
    fn an_unused_index_is_let_go_of_and_the_next_search_finds_what_changed_meanwhile() {
        let base = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        let base = PathBuf::from(base.to_string_lossy().trim_start_matches(r"\\?\").to_string()).join(format!("rf-indexer-nap-{}", std::process::id()));
        let (root, dir) = (base.join("root"), base.join("saved"));
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(root.join("a").join("walnut.txt"), b"x").unwrap();
        if crate::usn::query(&root).is_none() {
            eprintln!("no change journal here, nothing to test");
            return;
        }
        let slot = plain_slot(&root, &dir);
        *slot.index.write() = Some(Index::build(&root, &AtomicBool::new(false)));
        slot.changed_since_save.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        let follower = {
            let (slot, cancel) = (slot.clone(), cancel.clone());
            std::thread::spawn(move || follow_journal_with(&slot, &cancel, Duration::from_millis(500)))
        };
        let within = |what: &str, ok: &dyn Fn() -> bool| {
            let t = Instant::now();
            while !ok() {
                assert!(t.elapsed() < Duration::from_secs(20), "{what}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        within("it is let go of", &|| slot.asleep.load(Ordering::Acquire));
        within("the memory is given back", &|| slot.index.read().is_none());
        assert_eq!(slot.slept_entries.load(Ordering::Relaxed), 3);
        std::fs::write(root.join("a").join("hazelnut.txt"), b"x").unwrap();
        // the first search waits for it and answers from what was saved
        let hits = index_of(&slot).expect("it comes back in time").as_ref().unwrap().search("walnut", None, false, 10).unwrap();
        assert_eq!(hits.len(), 1);
        within("the new file is found", &|| index_of(&slot).is_some_and(|g| g.as_ref().unwrap().search("hazelnut", None, false, 10).is_some_and(|h| h.len() == 1)));
        cancel.store(true, Ordering::Relaxed);
        wake();
        follower.join().unwrap();
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A drive unplugged during a walk or a refresh: the index made before stays, in memory and on disk.
    #[test]
    fn a_drive_that_went_away_keeps_its_index() {
        let base = std::env::temp_dir().join(format!("rf-indexer-away-{}", std::process::id()));
        let (root, dir) = (base.join("root"), base.join("saved"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(root.join("walnut.txt"), b"x").unwrap();
        let slot = plain_slot(&root, &dir);
        let cancel = AtomicBool::new(false);
        finish_walk(&slot, Index::build(&root, &cancel));
        let finds = |ix: &Index| ix.search("walnut", None, false, 10).is_some_and(|h| h.len() == 1);
        assert!(finds(&Index::load(&slot.file).unwrap()), "a walk of a drive that is there is saved");
        // the folder stands in for the drive
        std::fs::remove_dir_all(&root).unwrap();
        crate::nameindex::refresh_locked(&slot.index, std::slice::from_ref(&root), &cancel);
        assert!(finds(slot.index.read().as_ref().unwrap()), "a refresh of a drive that is away takes nothing out");
        finish_walk(&slot, Index::build(&root, &cancel));
        assert!(finds(slot.index.read().as_ref().unwrap()), "an empty walk does not replace the index");
        assert!(finds(&Index::load(&slot.file).unwrap()), "nor the saved one");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Issue 622: the watcher on a root without a change journal holds the root open; let go of for an eject, the handle is gone.
    #[test]
    fn a_root_let_go_of_for_an_eject_is_no_longer_held_open() {
        let base = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("rf-indexer-release-{}", std::process::id()));
        let (root, dir) = (base.join("root"), base.join("saved"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let slot = plain_slot(&root, &dir);
        slot.hold.lock().watcher = watch(&slot);
        assert!(slot.hold.lock().watcher.is_some(), "a folder of the temp folder can be watched");
        let me = [(std::process::id(), "this test".to_string())];
        let prefix = format!(r"\\?\{}", root.to_string_lossy().trim_start_matches(r"\\?\"));
        let held = || crate::holders::handles_of(&me, &prefix, None).0.iter().any(|l| l.contains("watched or listed"));
        assert!(held(), "the watcher holds the root: {:?}", crate::holders::handles_of(&me, &prefix, None).0);
        // a change is still collected (the watcher's callback reaches the slot)
        std::fs::write(root.join("new.txt"), b"x").unwrap();
        let until = Instant::now() + Duration::from_secs(3);
        while slot.dirty.lock().is_empty() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!slot.dirty.lock().is_empty(), "a new file marks its folder");
        release(&slot);
        assert!(slot.hold.lock().released.is_some() && slot.hold.lock().watcher.is_none());
        let until = Instant::now() + Duration::from_secs(3);
        while held() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!held(), "the root is let go of: {:?}", crate::holders::handles_of(&me, &prefix, None).0);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_root_is_told_from_its_drive_letter() {
        assert!(on_drive(Path::new(r"D:\"), 'd'));
        assert!(on_drive(Path::new(r"d:\photos"), 'D'));
        assert!(!on_drive(Path::new(r"E:\"), 'D'));
        assert!(!on_drive(Path::new(r"\\nas\share"), 'n'));
    }

    /// Issue 1230: a folder left out or let in again makes the saved indexes above it wrong, and only those.
    #[test]
    fn a_saved_index_is_kept_only_with_the_folders_it_was_made_with() {
        let dir = std::env::temp_dir().join(format!("rf-indexer-forget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let roots = [r"C:\", r"D:\", r"D:\Cloud", r"D:\Other"].map(|r| file_for(&dir, Path::new(r)));
        let save = || {
            for f in &roots {
                std::fs::write(f, b"x").unwrap();
                std::fs::write(Index::position_file(f), b"x").unwrap();
            }
        };
        let there = || {
            assert_eq!(roots.each_ref().map(|f| f.exists()), roots.each_ref().map(|f| Index::position_file(f).exists()));
            roots.each_ref().map(|f| f.exists())
        };
        let list = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        save();
        forget_made_otherwise(&dir, &[]);
        assert_eq!(there(), [true; 4], "nothing was ever left out");
        forget_made_otherwise(&dir, &list(&[r"D:\Cloud\Photos"]));
        assert_eq!(there(), [true, false, false, true]);
        save();
        forget_made_otherwise(&dir, &list(&[r"d:\cloud\photos\"]));
        assert_eq!(there(), [true; 4], "the same folder, written another way");
        forget_made_otherwise(&dir, &list(&[r"D:\Cloud\Photos", r"C:\Old"]));
        assert_eq!(there(), [false, true, true, true]);
        save();
        forget_made_otherwise(&dir, &[]);
        assert_eq!(there(), [false, false, false, true], "let in again");
        save();
        forget_made_otherwise(&dir, &list(&["AppData"]));
        assert_eq!(there(), [false; 4], "a name counts on every drive");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn drive(kind: crate::drives::DriveKind, fs: &str, external: bool) -> crate::drives::Drive {
        crate::drives::Drive { root: PathBuf::from("G:\\"), letter: 'G', label: String::new(), kind, total: 0, free: 0, fs: fs.into(), external, no_media: false }
    }

    /// Google Drive for desktop mounts as a fixed FAT32 volume: it is re-walked now and then. A disk (NTFS, ReFS), a USB stick or
    /// disk, and a share are not: a disk has its journal, and re-walking a USB disk would wake it for nothing.
    #[test]
    fn only_an_internal_fixed_volume_without_ntfs_counts_as_a_cloud_drive() {
        use crate::drives::DriveKind::*;
        assert!(looks_like_cloud(&drive(Fixed, "FAT32", false)));
        assert!(!looks_like_cloud(&drive(Fixed, "NTFS", false)));
        assert!(!looks_like_cloud(&drive(Fixed, "ReFS", false)));
        assert!(!looks_like_cloud(&drive(Fixed, "exFAT", true)));
        assert!(!looks_like_cloud(&drive(Removable, "FAT32", false)));
        assert!(!looks_like_cloud(&drive(Network, "NTFS", false)));
        assert!(!looks_like_cloud(&drive(Fixed, "", false)));
    }

    #[test]
    fn an_external_disk_is_not_indexed_unless_it_is_picked() {
        use crate::drives::DriveKind::*;
        assert!(indexed_by_itself(&drive(Fixed, "NTFS", false)));
        assert!(indexed_by_itself(&drive(Fixed, "ReFS", false)));
        // (issue 622) a USB hard disk: fixed to Windows, and ejected by its user
        assert!(!indexed_by_itself(&drive(Fixed, "NTFS", true)));
        assert!(!indexed_by_itself(&drive(Removable, "NTFS", false)));
        assert!(!indexed_by_itself(&drive(Fixed, "exFAT", false)));
        assert!(!indexed_by_itself(&drive(Network, "NTFS", false)));
    }

    /// A start whose saved index can be caught up from the change journal must get through: it caught up, saved the index and went on
    /// following the drive. (It used to wait for itself for ever.)
    #[test]
    fn a_start_that_catches_up_from_the_journal_saves_and_searches() {
        let dir = std::env::temp_dir().join(format!("rf-indexer-start-{}", std::process::id()));
        let root = dir.join("tree");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        if crate::usn::query(&root).is_none() {
            eprintln!("no change journal on this volume, skipped");
            return;
        }
        std::fs::write(root.join("sub").join("eski.txt"), b"x").unwrap();
        let file = dir.join("tree.rfidx");
        Index::build(&root, &AtomicBool::new(false)).save(&file).unwrap();
        let saved_at = std::fs::metadata(&file).unwrap().modified().unwrap();
        // a change after the save: the start catches up with it from the journal
        std::thread::sleep(Duration::from_millis(50));
        std::fs::write(root.join("sub").join("yeni.txt"), b"x").unwrap();
        let slot = Arc::new(Slot {
            root: root.clone(),
            file: file.clone(),
            index: RwLock::new(None),
            asleep: AtomicBool::new(false),
            slept_entries: AtomicUsize::new(0),
            state: AtomicU8::new(State::Building as u8),
            dirty: Mutex::new(HashSet::new()),
            changed_since_save: AtomicBool::new(false),
            journaled: true,
            spinning: false,
            network: false,
            cloud: false,
            rescanning: AtomicBool::new(false),
            ignore: dir.clone(),
            save_lock: Mutex::new(()),
            hold: Mutex::new(Hold::default()),
            progress: Arc::new(AtomicUsize::new(0)),
        });
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let (slot, cancel) = (slot.clone(), cancel.clone());
            std::thread::spawn(move || run(slot, cancel));
        }
        let start = Instant::now();
        loop {
            let saved = std::fs::metadata(&file).ok().and_then(|m| m.modified().ok()).is_some_and(|m| m > saved_at);
            let found = slot
                .index
                .try_read_for(Duration::from_millis(100))
                .and_then(|g| g.as_ref().and_then(|ix| ix.search("yeni", None, false, 10)))
                .is_some_and(|hits| !hits.is_empty());
            if saved && found {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "the start did not catch up, save and search in 20 s (saved {saved}, found {found})");
            std::thread::sleep(Duration::from_millis(100));
        }
        cancel.store(true, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(1200));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
