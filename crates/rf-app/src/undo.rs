//! Undo (Ctrl+Z) and redo (Ctrl+Y) for operations done in rustyfiles. The shell's own undo
//! stack is not scriptable, so we record what each operation did and run the inverse.

use crate::t;
use crate::status_center::DeleteHistory;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use gpui::*;
use parking_lot::Mutex;
use rf_win::fileinfo::Dates;
use rf_win::fileops::{Names, Transfer};

#[derive(Debug, Clone)]
pub enum UndoOp {
    Renamed { from: PathBuf, to: PathBuf },
    /// Several items of `dir` renamed by one command, as (old, new) names. One record: undone one by one, a new name could still be
    /// taken by the next item, and a large batch pushed everything else off the stack (issue 5265).
    RenamedAll { dir: PathBuf, pairs: Vec<(String, String)> },
    Created { path: PathBuf },
    /// Several items made by one command (the shortcuts of "Paste shortcut" or "Create shortcut"): one Ctrl+Z takes them all away.
    CreatedAll { paths: Vec<PathBuf> },
    /// (source, result) pairs reported by the shell.
    Transferred { kind: Transfer, pairs: Vec<(PathBuf, PathBuf)> },
    /// (original path, path inside the Recycle Bin)
    Recycled { pairs: Vec<(PathBuf, PathBuf)> },
    /// "Flatten folder" on `dir`.
    Flattened { dir: PathBuf, rec: crate::ops::Flattened },
    /// One run of the folder organizer (all its moves, renames and recycled files).
    Organized { rec: crate::organizer::Record },
    /// Created or modified dates changed in Properties: each item with what they were and what they became.
    Dated { items: Vec<(PathBuf, Dates, Dates)> },
}

static HISTORY: Mutex<History> = Mutex::new(History { undo: Vec::new(), redo: Vec::new(), pending: None, begun: Drives(None), begun_born: Born(None), begun_at: 0, stuck: None, asking: false, changes: 0 });
const MAX: usize = 50;

/// An operation as it stands in the history.
#[derive(Clone)]
struct Entry {
    op: UndoOp,
    drives: Drives,
    born: Born,
}

impl From<UndoOp> for Entry {
    fn from(op: UndoOp) -> Self {
        Entry { op, drives: Drives(None), born: Born(None) }
    }
}

#[derive(Default)]
struct History {
    undo: Vec<Entry>,
    redo: Vec<Entry>,
    pending: Option<Replay>,
    /// The drives of the operation `pending` is about.
    begun: Drives,
    /// The created dates of what it made.
    begun_born: Born,
    /// `changes` as it was when `pending` began.
    begun_at: usize,
    /// The last Undo (`true`) or Redo of a copy or a move failed and did nothing at all, with `changes` as it was then.
    stuck: Option<(bool, usize)>,
    /// The drives of the next operation are being asked ([`replay`]); no other Undo or Redo begins meanwhile.
    asking: bool,
    /// Counts what was recorded or taken off, so that [`replay`] sees that the history is another one than when it asked.
    changes: usize,
}

#[derive(Clone, Copy)]
enum Replay {
    Undo,
    Redo,
    Superseded,
}

impl History {
    fn push_undo(&mut self, entry: Entry) {
        self.undo.push(entry);
        if self.undo.len() > MAX {
            self.undo.remove(0);
        }
    }

    fn push(&mut self, entry: impl Into<Entry>) {
        self.changes += 1;
        self.redo.clear();
        // An undo finishing later must not bring back redo after a new edit.
        if matches!(self.pending, Some(Replay::Undo)) {
            self.pending = Some(Replay::Superseded);
        }
        self.push_undo(entry.into());
    }

    fn begin(&mut self, action: Replay) -> Option<UndoOp> {
        if self.pending.is_some() {
            return None;
        }
        let entry = match action {
            Replay::Undo => self.undo.pop()?,
            Replay::Redo => self.redo.pop()?,
            Replay::Superseded => return None,
        };
        // Only creation has no Redo. For every other operation the worker tells us what it did.
        if matches!(entry.op, UndoOp::Created { .. } | UndoOp::CreatedAll { .. }) {
            self.begun_born = entry.born;
        } else {
            self.pending = Some(action);
            self.begun = entry.drives;
            self.begun_born = entry.born;
            self.begun_at = self.changes;
        }
        Some(entry.op)
    }

    /// The operation an Undo or a Redo would begin now, with the drives it needs. It stays where it is.
    fn next(&self, action: Replay) -> Option<(&UndoOp, Vec<Drive>)> {
        if self.pending.is_some() || self.asking {
            return None;
        }
        let entry = match action {
            Replay::Undo => self.undo.last()?,
            Replay::Redo => self.redo.last()?,
            Replay::Superseded => return None,
        };
        Some((&entry.op, entry.drives.needed(&entry.op, action)))
    }

    fn finish(&mut self, pairs: Vec<(PathBuf, PathBuf)>) {
        self.publish((!pairs.is_empty()).then_some(UndoOp::Recycled { pairs }));
    }

    fn publish(&mut self, op: Option<UndoOp>) {
        let action = self.pending.take();
        let drives = std::mem::take(&mut self.begun);
        let born = std::mem::take(&mut self.begun_born);
        let Some(mut op) = op else { return };
        match action {
            Some(Replay::Undo) => {
                // Renames report the direction they ran. Redo needs the opposite direction,
                // and only for the names Undo really restored (issue 5265).
                match &mut op {
                    UndoOp::Renamed { from, to } => std::mem::swap(from, to),
                    UndoOp::RenamedAll { pairs, .. } => {
                        for (from, to) in pairs {
                            std::mem::swap(from, to);
                        }
                    }
                    _ => {}
                }
                self.redo.push(Entry { op, drives, born });
            }
            Some(Replay::Redo) => self.push_undo(Entry { op, drives, born: Born(None) }),
            _ => {}
        }
    }
}

impl History {
    /// The end of an Undo or a Redo of a copy or a move: what it did can be redone (or undone) now, and what it left stays the next one
    /// to undo (or redo).
    fn publish_transfer(&mut self, kind: Transfer, did: Did) {
        let action = self.pending.take();
        let drives = std::mem::take(&mut self.begun);
        let born = std::mem::take(&mut self.begun_born);
        // (what fails twice in a row without one item done, such as a file without rights, goes: it would be in the way for ever)
        let this = (matches!(action, Some(Replay::Undo)), self.changes);
        let stuck = did.failed && !did.waits && did.went.is_empty() && did.copied.is_empty();
        let again = stuck && self.stuck == Some(this);
        self.stuck = (stuck && !again).then_some(this);
        let done = of_transfer(kind, did.went, did.copied).into_iter().map(|op| {
            // (what an Undo took back is made anew by its Redo: only then it has a date)
            let born = if this.0 { Born(None) } else { Born::of(&op) };
            Entry { op, drives: drives.clone(), born }
        });
        // (a Redo that something new was done beside: there is nothing left to redo after a new edit)
        let left = (self.begun_at == self.changes && !again && !did.left.is_empty()).then(|| Entry { op: UndoOp::Transferred { kind, pairs: did.left }, drives: drives.clone(), born });
        match action {
            Some(Replay::Undo) => {
                self.redo.extend(done);
                left.into_iter().for_each(|e| self.push_undo(e));
            }
            Some(Replay::Redo) => {
                done.for_each(|e| self.push_undo(e));
                self.redo.extend(left);
            }
            _ => {}
        }
    }
}

/// The created dates of what an operation put in its place, by path. `None` inside: nothing to compare.
///
/// WHY: Undo goes by paths. When a copy was deleted and something else was saved under its name, Ctrl+Z threw that away, and Undo of a
/// move carried it off to where the moved item had come from. The created date tells the two apart: writing into a file does not change
/// it. (A file that takes the name within about 15 seconds gets the old one's date from Windows and still counts as the same.)
#[derive(Clone, Default)]
struct Born(Option<Arc<OnceLock<HashMap<PathBuf, SystemTime>>>>);

impl Born {
    /// The restore worker can read the dates now, before a question about another item gives a replacement time to arrive.
    fn restored(paths: &[PathBuf]) -> Born {
        if !cfg!(windows) || paths.is_empty() {
            return Born(None);
        }
        Born(Some(Arc::new(created_dates(paths).into())))
    }

    /// Read on a thread of its own, from the lists of the folders.
    fn of(op: &UndoOp) -> Born {
        // (on Linux most editors save by putting a new file in the place of the old one, which gives it a new date)
        if !cfg!(windows) {
            return Born(None);
        }
        let made: Vec<PathBuf> = match op {
            UndoOp::Transferred { pairs, .. } => pairs.iter().map(|(_, made)| made.clone()).collect(),
            UndoOp::Created { path } => vec![path.clone()],
            UndoOp::CreatedAll { paths } => paths.clone(),
            _ => return Born(None),
        };
        let known = Arc::new(OnceLock::new());
        let found = known.clone();
        std::thread::spawn(move || found.set(created_dates(&made)));
        Born(Some(known))
    }

    /// Those of `made` whose place something else has taken.
    fn others(&self, made: &[PathBuf]) -> Vec<PathBuf> {
        let Some(then) = self.0.as_ref().and_then(|b| b.get()) else { return Vec::new() };
        let other = |p: &PathBuf, now: SystemTime| then.get(p).is_some_and(|then| apart(*then, now) > Duration::from_secs(2));
        // (a list can be behind the file itself: before anything is called another one, the file is asked)
        let sure = |p: &PathBuf| std::fs::symlink_metadata(rf_win::wide::exact(p)).and_then(|m| m.created()).is_ok_and(|now| other(p, now));
        let now = created_dates(made);
        made.iter().filter(|p| now.get(*p).is_some_and(|now| other(p, *now)) && sure(p)).cloned().collect()
    }

    /// Keep replacements out of the operation and, for a copy or a move, out of its history too.
    fn leave_others(&self, items: &mut Vec<PathBuf>, pairs: Option<&mut Vec<(PathBuf, PathBuf)>>) -> Option<String> {
        let others = self.others(items);
        if others.is_empty() {
            return None;
        }
        let these: std::collections::HashSet<&PathBuf> = others.iter().collect();
        items.retain(|p| !these.contains(p));
        if let Some(pairs) = pairs {
            pairs.retain(|(_, made)| !these.contains(made));
        }
        Some(t!("Aynı adla artık başka bir öğe var. Ona dokunulmadı: {items}").replace("{items}", &crate::status_center::named(&others)))
    }
}

fn apart(a: SystemTime, b: SystemTime) -> Duration {
    a.duration_since(b).unwrap_or_else(|e| e.duration())
}

/// When each of `paths` was created. A folder is listed once: 10,000 files in one take 8 ms that way. Nothing on a network drive: a
/// server may make the date up from the last change.
fn created_dates(paths: &[PathBuf]) -> HashMap<PathBuf, SystemTime> {
    let mut folders: HashMap<&Path, HashMap<&std::ffi::OsStr, &PathBuf>> = HashMap::new();
    for p in paths {
        if let (Some(dir), Some(name)) = (p.parent(), p.file_name()) {
            folders.entry(dir).or_default().insert(name, p);
        }
    }
    let mut found = HashMap::new();
    for (dir, mut names) in folders {
        if rf_win::drives::is_network_path(dir) {
            continue;
        }
        // (a few are asked one by one, and so is a name that the list writes in another way)
        if names.len() > 8 {
            for e in std::fs::read_dir(rf_win::wide::exact(dir)).into_iter().flatten().flatten() {
                if let Some(p) = names.remove(e.file_name().as_os_str())
                    && let Ok(at) = e.metadata().and_then(|m| m.created())
                {
                    found.insert(p.clone(), at);
                }
            }
        }
        for p in names.into_values() {
            if let Ok(at) = std::fs::symlink_metadata(rf_win::wide::exact(p)).and_then(|m| m.created()) {
                found.insert(p.clone(), at);
            }
        }
    }
    found
}

/// A move into `dest` whose drive had been away was carried on ("Try again"). Undo knows it since the drive went.
///
/// WHY: when the originals go, their created dates are put on the copies. By the dates noted before that, Undo took every moved item for
/// something else and left it where it was.
pub(crate) fn carried_on(dest: &Path) {
    look_again(&HISTORY, dest);
}

fn look_again(history: &Mutex<History>, dest: &Path) {
    let into = |made: &Path| made.starts_with(dest);
    let known = |e: &Entry| match (&e.op, &e.born.0) {
        (UndoOp::Transferred { kind: Transfer::Move, pairs }, Some(born)) if pairs.iter().any(|(_, made)| into(made)) => Some((pairs.clone(), born.clone())),
        _ => None,
    };
    let moves: Vec<_> = history.lock().undo.iter().filter_map(known).collect();
    for (pairs, born) in moves {
        // (one whose original is still there was not moved: it keeps the date it had)
        let went: Vec<PathBuf> = pairs.into_iter().filter(|(from, made)| into(made) && gone(from)).map(|(_, made)| made).collect();
        let mut dates = born.get().cloned().unwrap_or_default();
        dates.extend(created_dates(&went));
        let dates = Arc::new(OnceLock::from(dates));
        for e in history.lock().undo.iter_mut().filter(|e| e.born.0.as_ref().is_some_and(|b| Arc::ptr_eq(b, &born))) {
            e.born = Born(Some(dates.clone()));
        }
    }
}

/// What an Undo or a Redo of a copy or a move did, as (source, result) of the operation itself.
#[derive(Debug, Default, PartialEq)]
struct Did {
    went: Vec<(PathBuf, PathBuf)>,
    /// A move to another drive that ended early has only copied these.
    copied: Vec<(PathBuf, PathBuf)>,
    left: Vec<(PathBuf, PathBuf)>,
    /// A job failed.
    failed: bool,
    /// A job was cancelled, or a drive is away: what is left is only waiting.
    waits: bool,
}

/// How a job of an Undo or a Redo ended.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum End {
    /// It says that everything is done.
    Whole,
    Cancelled,
    /// Also when Windows' own question was answered with No or Skip.
    Failed,
}

impl End {
    pub(crate) fn of(r: &anyhow::Result<bool>, t: &rf_win::fileops::Tracker) -> End {
        match r {
            Ok(true) => End::Whole,
            _ if t.cancel.load(std::sync::atomic::Ordering::Relaxed) => End::Cancelled,
            _ => End::Failed,
        }
    }
}

/// An Undo or a Redo of a copy or a move, which may run as several jobs, one for each folder. The last one to end publishes them all.
///
/// WHY: the whole operation used to count as undone the moment Ctrl+Z was pressed. When the Undo was cancelled, or failed for some
/// items, Ctrl+Z went on to the operation before it, the rest could not be undone any more, and Ctrl+Y did over what was still there.
struct Transferring {
    kind: Transfer,
    undo: bool,
    did: Mutex<Did>,
    born: Born,
    history: &'static Mutex<History>,
}

impl Transferring {
    fn new(kind: Transfer, undo: bool) -> Arc<Transferring> {
        // (a Redo makes its items anew)
        let born = if undo { HISTORY.lock().begun_born.clone() } else { Born(None) };
        Arc::new(Transferring { kind, undo, did: Mutex::default(), born, history: &HISTORY })
    }
}

impl Drop for Transferring {
    fn drop(&mut self) {
        let did = std::mem::take(self.did.get_mut());
        self.history.lock().publish_transfer(self.kind, did);
    }
}

/// One job of an Undo or a Redo of a copy or a move. Dropped without a word (a way that does not report, such as an upload to a server),
/// it counts as done.
pub(crate) struct ReplayJob {
    /// The names its items get, where these are not their own.
    pub(crate) names: Names,
    pairs: Vec<(PathBuf, PathBuf)>,
    all: Arc<Transferring>,
}

impl ReplayJob {
    /// Before it begins: takes out of `items` (where an Undo finds them) what something else has taken the place of, and says so.
    pub(crate) fn leave_others(&mut self, items: &mut Vec<PathBuf>) -> Option<String> {
        self.all.born.leave_others(items, Some(&mut self.pairs))
    }

    /// It copied or moved: `went` and `copied` as this job ran them.
    pub(crate) fn ended(self, went: Vec<(PathBuf, PathBuf)>, copied: Vec<(PathBuf, PathBuf)>, end: End) {
        // (copies left beside the items by an Undo that ended early are no operation of their own: those items are in `left`)
        let (went, copied) = if self.all.undo { (went.into_iter().map(|(from, to)| (to, from)).collect(), Vec::new()) } else { (went, copied) };
        self.tell(went, copied, end);
    }

    /// It took copies away.
    pub(crate) fn deleted(self, end: End) {
        let went = self.pairs.iter().filter(|(_, made)| gone(made)).cloned().collect();
        self.tell(went, Vec::new(), end);
    }

    /// It was cancelled before it began.
    pub(crate) fn not_begun(mut self) {
        let pairs = std::mem::take(&mut self.pairs);
        let mut did = self.all.did.lock();
        did.left.extend(pairs);
        did.waits = true;
    }

    fn tell(mut self, went: Vec<(PathBuf, PathBuf)>, copied: Vec<(PathBuf, PathBuf)>, end: End) {
        let mut left = std::mem::take(&mut self.pairs);
        // (an item skipped at a question stays by choice: the job says that everything is done)
        left.retain(|(from, made)| {
            end != End::Whole
                && match (self.all.undo, self.all.kind) {
                    (true, _) => !gone(made),
                    (false, Transfer::Copy) => !gone(from) && !there(made),
                    (false, Transfer::Move) => !gone(from),
                }
        });
        // (an Undo of a copy needs only the drive the copies are on)
        let copies = self.all.undo && self.all.kind == Transfer::Copy;
        let roots: std::collections::HashSet<PathBuf> = left.iter().flat_map(|(from, made)| [if copies { made } else { from }, made]).filter_map(|p| drive_of(p)).collect();
        let mut did = self.all.did.lock();
        did.failed |= end == End::Failed;
        did.waits |= end == End::Cancelled || roots.iter().any(|root| !root.exists());
        did.went.extend(went);
        did.copied.extend(copied);
        did.left.extend(left);
    }
}

impl Drop for ReplayJob {
    fn drop(&mut self) {
        let silent = std::mem::take(&mut self.pairs);
        self.all.did.lock().went.extend(silent);
    }
}

fn there(p: &Path) -> bool {
    std::fs::symlink_metadata(rf_win::wide::exact(p)).is_ok()
}

/// Not there any more, on a drive that is: of a drive that was taken out in the middle nothing is known.
fn gone(p: &Path) -> bool {
    std::fs::symlink_metadata(rf_win::wide::exact(p)).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) && drive_of(p).is_none_or(|root| root.exists())
}

/// The drives an operation's items were on, as they were then. `None` inside: nothing to ask about.
///
/// WHY: Undo and Redo go by paths alone, and another memory stick gets the letter of the one before it. Undo of a copy then deleted
/// the files of the same names on that stick, and Undo of a move put the files on it. With no stick at all the record was spent on an
/// Undo that could do nothing, and the next Ctrl+Z, with the stick back, undid what had been done before it.
#[derive(Clone, Default)]
struct Drives(Option<Arc<OnceLock<Vec<Drive>>>>);

#[derive(Debug, Clone)]
struct Drive {
    root: PathBuf,
    /// What the operation made is here. (Undo of a copy needs only this drive: the one it was copied from may be gone.)
    made: bool,
    label: String,
    /// 0: unknown, or a network drive, whose server may give it another number.
    serial: u32,
}

/// How long the drives may take to answer. A dead share can keep a call waiting for minutes.
const ANSWER: Duration = Duration::from_secs(10);

/// `E:\` or `\\server\share\`. None for what is on no drive: a phone, a server, a cloud.
fn drive_of(p: &Path) -> Option<PathBuf> {
    use std::path::{Component, Prefix};
    let Some(Component::Prefix(prefix)) = p.components().next() else { return None };
    match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) if p.is_absolute() => Some(format!("{}:\\", letter.to_ascii_uppercase() as char).into()),
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => Some(format!("\\\\{}\\{}\\", server.display(), share.display()).into()),
        _ => None,
    }
}

impl Drives {
    /// Asked on a thread of its own: some operations are recorded on the interface thread.
    fn of(op: &UndoOp) -> Drives {
        let mut roots: Vec<(PathBuf, bool)> = Vec::new();
        let mut add = |p: &Path, made: bool| {
            let Some(root) = drive_of(p) else { return };
            match roots.iter_mut().find(|(r, _)| *r == root) {
                Some((_, m)) => *m |= made,
                None => roots.push((root, made)),
            }
        };
        match op {
            UndoOp::Renamed { from: p, .. } | UndoOp::RenamedAll { dir: p, .. } | UndoOp::Created { path: p } | UndoOp::Flattened { dir: p, .. } => add(p, true),
            UndoOp::CreatedAll { paths } => paths.iter().for_each(|p| add(p, true)),
            UndoOp::Dated { items } => items.iter().for_each(|(p, ..)| add(p, true)),
            UndoOp::Transferred { pairs, .. } => pairs.iter().for_each(|(from, to)| {
                add(from, false);
                add(to, true);
            }),
            UndoOp::Recycled { pairs } => pairs.iter().for_each(|(from, _)| add(from, true)),
            UndoOp::Organized { rec } => {
                rec.moves.iter().for_each(|(from, to)| {
                    add(from, true);
                    add(to, true);
                });
                rec.recycled.iter().for_each(|(from, _)| add(from, true));
            }
        }
        if roots.is_empty() {
            return Drives(None);
        }
        let known = Arc::new(OnceLock::new());
        let found = known.clone();
        std::thread::spawn(move || found.set(roots.into_iter().map(|(root, made)| Drive::at(root, made)).collect()));
        Drives(Some(known))
    }

    fn needed(&self, op: &UndoOp, action: Replay) -> Vec<Drive> {
        let made_only = matches!((op, action), (UndoOp::Transferred { kind: Transfer::Copy, .. }, Replay::Undo));
        let known = self.0.as_ref().and_then(|d| d.get());
        known.into_iter().flatten().filter(|d| d.made || !made_only).cloned().collect()
    }
}

impl Drive {
    fn at(root: PathBuf, made: bool) -> Drive {
        let info = (!rf_win::drives::is_network_path(&root)).then(|| rf_win::volume::volume_info(&root).ok()).flatten();
        let (label, serial) = info.map(|i| (i.label, i.serial)).unwrap_or_default();
        Drive { root, made, label, serial }
    }

    /// Why nothing can be done on this drive now.
    fn trouble(&self) -> Option<String> {
        // (no right to read it still means that it is there)
        if std::fs::metadata(&self.root).is_err_and(|e| e.kind() != std::io::ErrorKind::PermissionDenied) {
            return Some(self.say(t!("{drive} bağlı değil. Hiçbir şey değiştirilmedi. Sürücüyü bağlayıp yeniden deneyin."), true));
        }
        let now = if self.serial == 0 { 0 } else { Drive::at(self.root.clone(), self.made).serial };
        let other = now != 0 && now != self.serial;
        // (by its letter: the name is the one of the drive that is not there)
        other.then(|| self.say(t!("{drive} artık başka bir sürücü. Hiçbir şey değiştirilmedi. Önceki sürücüyü takıp yeniden deneyin."), false))
    }

    fn say(&self, text: &str, by_name: bool) -> String {
        let root = self.root.to_string_lossy();
        let root = root.trim_end_matches('\\');
        let name = if by_name && !self.label.is_empty() { format!("{} ({root})", self.label) } else { root.to_string() };
        text.replace("{drive}", &name)
    }
}

/// Why `drives` cannot be worked on now: one of them is away, or is another one. None: go on.
fn trouble(drives: Vec<Drive>) -> Option<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let asked = drives.clone();
    std::thread::spawn(move || asked.iter().try_for_each(|d| tx.send(d.trouble())));
    let end = Instant::now() + ANSWER;
    drives.iter().find_map(|d| {
        let silent = |_| Some(d.say(t!("{drive} yanıt vermiyor. Hiçbir şey değiştirilmedi. Biraz sonra yeniden deneyin."), true));
        rx.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap_or_else(silent)
    })
}

// The worker can return early or be dropped before it starts. Either way, release
// the history and publish only the items it actually moved.
#[derive(Default)]
pub(crate) struct RecycleReplay {
    pairs: Vec<(PathBuf, PathBuf)>,
}

impl RecycleReplay {
    pub(crate) fn moved(&mut self, pairs: Vec<(PathBuf, PathBuf)>) {
        self.pairs = pairs;
    }
}

impl Drop for RecycleReplay {
    fn drop(&mut self) {
        HISTORY.lock().finish(std::mem::take(&mut self.pairs));
    }
}

#[derive(Default)]
struct RenameReplay(Option<UndoOp>);

impl RenameReplay {
    fn renamed(&mut self, op: UndoOp) {
        self.0 = Some(op);
    }
}

impl Drop for RenameReplay {
    fn drop(&mut self) {
        HISTORY.lock().publish(self.0.take());
    }
}

pub fn push(op: UndoOp) {
    let drives = Drives::of(&op);
    let born = Born::of(&op);
    HISTORY.lock().push(Entry { op, drives, born });
}

/// A short name for what an operation did, for a menu entry that says what it would undo ("Geri al: Silme").
fn label(op: &UndoOp) -> &'static str {
    match op {
        UndoOp::Renamed { .. } | UndoOp::RenamedAll { .. } => t!("Yeniden adlandırma"),
        UndoOp::Created { .. } | UndoOp::CreatedAll { .. } => t!("Oluşturma"),
        UndoOp::Transferred { kind: Transfer::Copy, .. } => t!("Kopyalama"),
        UndoOp::Transferred { kind: Transfer::Move, .. } => t!("Taşıma"),
        UndoOp::Recycled { .. } => t!("Silme"),
        UndoOp::Flattened { .. } => t!("Klasörü düzleştirme"),
        UndoOp::Organized { .. } => t!("Düzenleme"),
        UndoOp::Dated { .. } => t!("Tarih değişikliği"),
    }
}

/// What Ctrl+Z would undo now and what Ctrl+Y would redo (`None`: nothing).
pub fn next_labels() -> (Option<&'static str>, Option<&'static str>) {
    let h = HISTORY.lock();
    if h.pending.is_some() { return (None, None); }
    (h.undo.last().map(|e| label(&e.op)), h.redo.last().map(|e| label(&e.op)))
}

/// Whether nothing of `op` is left that its Undo could work on: every item is out of the Recycle Bin, or what was created is no
/// longer there. The folder it was in has to be there, or its drive is only away. Blocks.
fn nothing_left(op: &UndoOp) -> bool {
    let gone = |p: &Path| std::fs::symlink_metadata(p).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) && p.parent().is_some_and(Path::is_dir);
    match op {
        UndoOp::Recycled { pairs } => pairs.iter().all(|(_, bin)| gone(bin)),
        UndoOp::Created { path } => gone(path),
        UndoOp::CreatedAll { paths } => paths.iter().all(|p| gone(p)),
        _ => false,
    }
}

/// Takes the operations off the top of the undo stack that `spent` finds nothing left of. The disk is asked without the lock; when the
/// history became another one meanwhile, nothing is taken.
fn drop_spent(history: &Mutex<History>, spent: impl Fn(&Entry) -> bool) {
    let (stack, changes) = {
        let h = history.lock();
        if h.pending.is_some() || h.asking { return }
        (h.undo.clone(), h.changes)
    };
    let left = stack.iter().rposition(|e| !spent(e)).map_or(0, |i| i + 1);
    let mut h = history.lock();
    if left < stack.len() && h.pending.is_none() && !h.asking && h.changes == changes && h.undo.len() == stack.len() {
        h.undo.truncate(left);
        h.changes += 1;
    }
}

/// Forgets a delete whose items are gone from the Recycle Bin, and the creation of what was deleted that way.
///
/// WHY (issue 7819): the bin can be emptied on its page, from the sidebar, the Dock, the desktop or by Windows, and nobody told the
/// history. The menus still offered to undo the delete, and it failed with "not found". Asked when a window comes to the front and
/// after the emptying in this process; nothing is asked while the last operation is no delete.
pub fn forget_emptied(cx: &App) {
    if let Some(look) = forgetting_emptied(cx) {
        look.detach();
    }
}

/// [`forget_emptied`] for a caller that waits until it is done. `None` when there is nothing to ask the disk about.
pub fn forgetting_emptied(cx: &App) -> Option<Task<()>> {
    if !HISTORY.lock().undo.last().is_some_and(|e| matches!(e.op, UndoOp::Recycled { .. })) {
        return None;
    }
    Some(cx.background_spawn(async { drop_spent(&HISTORY, |e| nothing_left(&e.op) && trouble(e.drives.needed(&e.op, Replay::Undo)).is_none()) }))
}

/// Reverses the most recent operation (in the background, through the Status Center).
pub fn undo(cx: &mut App) {
    replay(Replay::Undo, cx);
}

/// Repeats the last undone operation.
pub fn redo(cx: &mut App) {
    replay(Replay::Redo, cx);
}

/// Begins the next Undo or Redo once the drives it needs are known to be there. Until then the history is not touched: what cannot be
/// done now is still the next one when its drive is back.
fn replay(action: Replay, cx: &mut App) {
    let (drives, title, changes) = {
        let mut h = HISTORY.lock();
        let Some((op, drives)) = h.next(action) else { return };
        let title = format!("{}: {}", if matches!(action, Replay::Undo) { t!("Geri al") } else { t!("Yinele") }, label(op));
        h.asking = !drives.is_empty();
        (drives, title, h.changes)
    };
    if drives.is_empty() {
        return begin(action, cx);
    }
    cx.spawn(async move |cx| {
        let trouble = cx.background_executor().spawn(async move { trouble(drives) }).await;
        cx.update(|cx| {
            let same = {
                let mut h = HISTORY.lock();
                h.asking = false;
                h.changes == changes
            };
            match trouble {
                Some(why) => crate::status_center::start_with(cx, title, move |_| Err(anyhow::anyhow!(why)), None),
                // (something was done meanwhile: the next one is no longer the one that was asked for)
                None if same => begin(action, cx),
                None => {}
            }
        });
    })
    .detach();
}

fn begin(action: Replay, cx: &mut App) {
    let Some(op) = HISTORY.lock().begin(action) else { return };
    match action {
        Replay::Undo => undo_op(op, cx),
        _ => redo_op(op, cx),
    }
}

/// Whether the most recent operation is a copy, move or recycle that made `path` (a copy or
/// move's new item, or the item's place in the Recycle Bin). The cards that offer "Geri al" ask
/// this: the button undoes the top of the stack, so it must be their own operation's record.
pub fn last_made(path: &std::path::Path) -> bool {
    let h = HISTORY.lock();
    h.pending.is_none() && h.undo.last().is_some_and(|e| top_made(std::slice::from_ref(&e.op), path))
}

fn top_made(stack: &[UndoOp], path: &std::path::Path) -> bool {
    match stack.last() {
        Some(UndoOp::Transferred { pairs, .. } | UndoOp::Recycled { pairs }) => pairs.iter().any(|(_, made)| made == path),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    // (not `use super::*`: the toolkit's glob brings an attribute named `test` that shadows the real one)
    use super::{Did, End, History, PathBuf, Replay, ReplayJob, Transfer, Transferring, UndoOp, by_folder, top_made};
    #[cfg(windows)]
    use super::{Drive, Drives, Entry, Path, trouble};

    fn recycled(name: &str, bin: &str) -> (PathBuf, PathBuf) {
        (name.into(), bin.into())
    }

    #[test]
    fn a_second_undo_uses_the_new_bin_entry_and_only_items_actually_moved() {
        let mut h = History::default();
        let a = recycled("one", "$RA");
        let b = recycled("two", "$RB");
        let c = recycled("one", "$RC");
        h.push(UndoOp::Recycled { pairs: vec![a.clone(), b] });
        h.begin(Replay::Undo).unwrap();
        assert!(h.begin(Replay::Redo).is_none());
        // The second path was occupied. The shell cannot tell us where it went.
        h.finish(vec![a.clone()]);
        let Some(UndoOp::Recycled { pairs }) = h.begin(Replay::Redo) else { panic!() };
        assert_eq!(pairs, vec![a]);
        assert!(h.begin(Replay::Undo).is_none());
        h.finish(vec![c.clone()]);
        let Some(UndoOp::Recycled { pairs }) = h.begin(Replay::Undo) else { panic!() };
        assert_eq!(pairs, vec![c]);
        h.finish(Vec::new());
        assert!(h.begin(Replay::Redo).is_none(), "a failed restore cannot delete a replacement");
    }

    #[test]
    fn the_organizer_can_only_recycle_restored_files_and_undo_uses_the_new_bin_names() {
        use crate::organizer::Record;
        let mut h = History::default();
        let item = recycled("one", "$RA");
        let mut row = Record { token: 7, recycled: vec![item.clone(), recycled("two", "$RB")], ..Default::default() };
        h.push(UndoOp::Organized { rec: row.clone() });
        h.begin(Replay::Undo).unwrap();
        assert!(h.begin(Replay::Redo).is_none(), "wait for the restore");
        h.publish(Some(UndoOp::Organized { rec: Record { token: 7, recycled: vec![item.clone()], ..Default::default() } }));
        let Some(UndoOp::Organized { rec }) = h.begin(Replay::Redo) else { panic!() };
        assert_eq!(rec.recycled, vec![item]);
        let again = recycled("one", "$RC");
        h.publish(Some(UndoOp::Organized { rec: Record { token: 7, recycled: vec![again.clone()], ..Default::default() } }));
        assert_eq!(h.organizer_row(&mut row), Some(true));
        assert_eq!(row.recycled, vec![again]);
        h.publish(None);
        assert!(h.begin(Replay::Redo).is_none(), "a failed restore cannot delete a replacement");
    }

    #[test]
    fn a_failed_redelete_does_not_undo_a_consumed_bin_entry() {
        let mut h = History::default();
        let a = recycled("one", "$RA");
        h.push(UndoOp::Recycled { pairs: vec![a.clone()] });
        h.begin(Replay::Undo).unwrap();
        h.finish(vec![a]);
        h.begin(Replay::Redo).unwrap();
        h.finish(Vec::new());
        assert!(h.begin(Replay::Undo).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn redo_delete_leaves_a_replacement_alone_after_a_successful_restore() {
        use std::os::windows::fs::FileTimesExt;
        let dir = std::env::temp_dir().join(format!("rf-redo-delete-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let (one, two) = (dir.join("one.txt"), dir.join("two.txt"));
        let pairs = vec![(one.clone(), dir.join("$RA")), (two.clone(), dir.join("$RB"))];
        let mut h = History::default();
        h.push(UndoOp::Recycled { pairs: pairs.clone() });
        h.begin(Replay::Undo).unwrap();
        std::fs::write(&one, "restored").unwrap();
        std::fs::write(&two, "restored").unwrap();
        h.begun_born = super::Born::restored(&[one.clone(), two.clone()]);
        h.finish(pairs);

        std::fs::rename(&one, dir.join("old.txt")).unwrap();
        std::fs::write(&one, "different").unwrap();
        // Windows can give a new file the creation date of the one that just left.
        let later = super::SystemTime::now() + super::Duration::from_secs(60);
        std::fs::File::options().write(true).open(&one).unwrap().set_times(std::fs::FileTimes::new().set_created(later)).unwrap();
        std::fs::write(&two, "edited").unwrap();
        let Some(UndoOp::Recycled { pairs }) = h.begin(Replay::Redo) else { panic!() };
        let mut paths = pairs.into_iter().map(|(orig, _)| orig).collect();
        assert!(h.begun_born.leave_others(&mut paths, None).unwrap().contains("one.txt"));
        assert_eq!(paths, vec![two.clone()]);
        let again = (two, dir.join("$RC"));
        h.finish(vec![again.clone()]);
        let Some(UndoOp::Recycled { pairs }) = h.begin(Replay::Undo) else { panic!() };
        assert_eq!(pairs, vec![again]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_new_edit_during_restore_still_clears_redo() {
        let mut h = History::default();
        let a = recycled("one", "$RA");
        h.push(UndoOp::Recycled { pairs: vec![a.clone()] });
        h.begin(Replay::Undo).unwrap();
        h.push(UndoOp::Created { path: "another".into() });
        h.finish(vec![a]);
        assert!(h.begin(Replay::Redo).is_none());
        assert!(matches!(h.begin(Replay::Undo), Some(UndoOp::Created { .. })));
    }

    #[test]
    fn redo_leaves_a_replacement_alone_after_a_partial_rename_undo() {
        let mut h = History::default();
        let batch = |pairs| UndoOp::RenamedAll { dir: "folder".into(), pairs };
        let a = ("a.txt".to_string(), "1.txt".to_string());
        let b = ("b.txt".to_string(), "2.txt".to_string());
        h.push(batch(vec![a.clone(), b]));
        h.begin(Replay::Undo).unwrap();
        assert!(h.begin(Replay::Redo).is_none());
        // 2.txt was moved elsewhere and a different file now has the name b.txt.
        h.publish(Some(batch(vec![("1.txt".into(), "a.txt".into())])));
        let Some(UndoOp::RenamedAll { pairs, .. }) = h.begin(Replay::Redo) else { panic!() };
        assert_eq!(pairs, vec![a.clone()]);
        h.publish(Some(batch(pairs)));
        let Some(UndoOp::RenamedAll { pairs, .. }) = h.begin(Replay::Undo) else { panic!() };
        assert_eq!(pairs, vec![a]);
        h.publish(None);
        assert!(h.begin(Replay::Redo).is_none());
    }

    #[test]
    fn flatten_history_waits_for_the_files_and_folders_that_came_back() {
        let mut h = History::default();
        let mut rec = crate::ops::Flattened::default();
        rec.removed.push("sub".into());
        h.push(UndoOp::Flattened { dir: "root".into(), rec });
        let op = h.begin(Replay::Undo).unwrap();
        assert!(h.begin(Replay::Redo).is_none());
        h.publish(Some(op));
        assert!(matches!(h.begin(Replay::Redo), Some(UndoOp::Flattened { .. })));
        h.publish(None);
        assert!(h.begin(Replay::Undo).is_none());
    }

    #[test]
    fn a_failed_single_rename_does_not_offer_the_inverse() {
        let mut h = History::default();
        h.push(UndoOp::Renamed { from: "a".into(), to: "b".into() });
        h.begin(Replay::Undo).unwrap();
        h.publish(Some(UndoOp::Renamed { from: "b".into(), to: "a".into() }));
        let Some(UndoOp::Renamed { from, to }) = h.begin(Replay::Redo) else { panic!() };
        assert_eq!((from, to), ("a".into(), "b".into()));
        h.publish(None);
        assert!(h.begin(Replay::Undo).is_none());
    }

    /// `op` as recorded when its drives were these.
    #[cfg(windows)]
    fn with_drives(op: UndoOp, drives: Vec<Drive>) -> Entry {
        Entry { op, drives: Drives(Some(std::sync::Arc::new(drives.into()))), born: Default::default() }
    }

    /// Another stick at the letter of the first one, with a file of the same name: Undo of a copy deleted that file.
    #[cfg(windows)]
    #[test]
    fn undo_asks_whether_it_is_the_same_drive() {
        let here = super::drive_of(&std::env::temp_dir()).unwrap();
        let this = Drive::at(here.clone(), true);
        assert!(this.serial != 0);
        let first = Drive { serial: this.serial ^ 1, label: "STICK".into(), ..this.clone() };
        let copy = |from: &str| UndoOp::Transferred { kind: Transfer::Copy, pairs: vec![(from.into(), here.join("a.jpg"))] };
        let mut h = History::default();
        h.push(UndoOp::Created { path: here.join("earlier") });
        h.push(with_drives(copy(r"C:\a.jpg"), vec![first]));
        let why = trouble(h.next(Replay::Undo).unwrap().1).expect("it is another drive");
        let letter = here.to_str().unwrap().trim_end_matches('\\');
        assert!(why.starts_with(letter) && !why.contains("STICK") && !why.contains('{'), "{why}");
        // nothing was taken off: with the first stick back it is still the copy that is undone
        assert!(matches!(h.next(Replay::Undo), Some((UndoOp::Transferred { .. }, _))) && h.redo.is_empty());
        h.undo.pop();
        h.push(with_drives(copy(r"C:\a.jpg"), vec![this]));
        assert_eq!(trouble(h.next(Replay::Undo).unwrap().1), None);
    }

    #[cfg(windows)]
    #[test]
    fn a_drive_that_is_away_is_named_and_only_asked_when_needed() {
        let free = ('D'..='Z').rev().map(|l| PathBuf::from(format!("{l}:\\"))).find(|r| std::fs::metadata(r).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound));
        let Some(free) = free else { return };
        let away = Drive { root: free.clone(), made: false, label: "STICK".into(), serial: 7 };
        let here = Drive::at(super::drive_of(&std::env::temp_dir()).unwrap(), true);
        let op = |kind| UndoOp::Transferred { kind, pairs: vec![(free.join("a"), here.root.join("a"))] };
        let asked = |kind, action| {
            let mut h = History::default();
            h.push(with_drives(op(kind), vec![away.clone(), here.clone()]));
            h.redo = h.undo.clone();
            trouble(h.next(action).unwrap().1)
        };
        // copied from a stick that is gone: the copies can still be taken away
        assert_eq!(asked(Transfer::Copy, Replay::Undo), None);
        for (kind, action) in [(Transfer::Move, Replay::Undo), (Transfer::Move, Replay::Redo), (Transfer::Copy, Replay::Redo)] {
            let why = asked(kind, action).expect("the stick is away");
            assert!(why.starts_with(&format!("STICK ({}) ", free.to_str().unwrap().trim_end_matches('\\'))), "{why}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn an_operation_knows_the_drives_of_its_items() {
        let root = |p: &str| super::drive_of(Path::new(p)).map(|r| r.display().to_string());
        assert_eq!(root(r"e:\Photos\1.jpg").as_deref(), Some(r"E:\"));
        assert_eq!(root(r"\\?\E:\Photos").as_deref(), Some(r"E:\"));
        assert_eq!(root(r"\\nas\photos\2026").as_deref(), Some(r"\\nas\photos\"));
        for none in [r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\x", "ftp://host/x", "x", "E:x"] {
            assert_eq!(root(none), None, "{none}");
        }
        let here = std::env::temp_dir();
        let made = Drives::of(&UndoOp::CreatedAll { paths: vec![here.join("a"), here.join("b")] });
        let list = made.0.unwrap().wait().clone();
        assert!(list.len() == 1 && list[0].made && list[0].serial != 0, "{list:?}");
        assert!(Drives::of(&UndoOp::Created { path: "x".into() }).0.is_none());
        // the drives go along when Undo turns the record into the one for Redo
        let mut h = History::default();
        h.push(with_drives(UndoOp::Renamed { from: here.join("a"), to: here.join("b") }, list));
        h.begin(Replay::Undo).unwrap();
        h.publish(Some(UndoOp::Renamed { from: here.join("b"), to: here.join("a") }));
        assert_eq!(h.next(Replay::Redo).unwrap().1.len(), 1);
    }

    /// Of an Undo that was cancelled, only what was undone can be redone, and Ctrl+Z goes on with the rest.
    #[test]
    fn an_undo_or_redo_that_ends_early_leaves_the_rest_to_do() {
        let pair = |n: &str| (PathBuf::from(format!("from/{n}")), PathBuf::from(format!("to/{n}")));
        let names = |e: &[super::Entry]| -> Vec<Vec<String>> {
            let of = |e: &super::Entry| match &e.op {
                UndoOp::Transferred { pairs, .. } => pairs.iter().map(|(_, to)| to.file_name().unwrap().to_string_lossy().into_owned()).collect(),
                _ => unreachable!(),
            };
            e.iter().map(of).collect()
        };
        let did = |went: &[&str], left: &[&str]| Did { went: went.iter().map(|n| pair(n)).collect(), left: left.iter().map(|n| pair(n)).collect(), ..Did::default() };
        for kind in [Transfer::Copy, Transfer::Move] {
            let mut h = History::default();
            h.push(UndoOp::Transferred { kind, pairs: vec![pair("a"), pair("b")] });
            h.begin(Replay::Undo).unwrap();
            assert!(h.redo.is_empty() && h.begin(Replay::Undo).is_none(), "nothing is known yet, and nothing else begins");
            h.publish_transfer(kind, did(&["a"], &["b"]));
            assert_eq!((names(&h.undo), names(&h.redo)), (vec![vec!["b".to_string()]], vec![vec!["a".to_string()]]));
            h.begin(Replay::Undo).unwrap();
            h.publish_transfer(kind, did(&["b"], &[]));
            assert_eq!((names(&h.undo).len(), names(&h.redo)), (0, vec![vec!["a".to_string()], vec!["b".to_string()]]));
            // the same for Redo
            h.begin(Replay::Redo).unwrap();
            h.publish_transfer(kind, did(&[], &["b"]));
            assert_eq!((h.undo.len(), h.redo.len()), (0, 2));
            // something new is done while it runs: then there is nothing left to redo
            h.begin(Replay::Redo).unwrap();
            h.push(UndoOp::Transferred { kind, pairs: vec![pair("new")] });
            h.publish_transfer(kind, did(&[], &["b"]));
            assert_eq!((names(&h.undo), h.redo.len()), (vec![vec!["new".to_string()]], 0));
        }
    }

    /// An item that can never be undone is not in the way of what was done before it for ever: the second try that does nothing takes it
    /// off. A cancelled one, and one whose drive is away, stays.
    #[test]
    fn what_fails_twice_without_one_item_done_leaves_the_history() {
        let pair = |n: &str| (PathBuf::from(format!("from/{n}")), PathBuf::from(format!("to/{n}")));
        let left = |went: &[&str], waits| Did { went: went.iter().map(|n| pair(n)).collect(), left: vec![pair("b")], failed: true, waits, ..Did::default() };
        let mut h = History::default();
        h.push(UndoOp::Created { path: "earlier".into() });
        h.push(UndoOp::Transferred { kind: Transfer::Move, pairs: vec![pair("a"), pair("b")] });
        // the number of records after each try: one item done, two that wait, the first that does nothing, and the second one
        let tries: [(&[&str], bool, usize); 5] = [(&["a"], false, 2), (&[], true, 2), (&[], true, 2), (&[], false, 2), (&[], false, 1)];
        for (went, waits, records) in tries {
            assert!(matches!(h.begin(Replay::Undo), Some(UndoOp::Transferred { .. })));
            h.publish_transfer(Transfer::Move, left(went, waits));
            assert_eq!(h.undo.len(), records, "{went:?} {waits}");
        }
        assert!(matches!(h.begin(Replay::Undo), Some(UndoOp::Created { .. })));
    }

    /// A copy was deleted and something else was saved under its name: Undo leaves that alone. The same file written into is still the copy.
    #[cfg(windows)]
    #[test]
    fn undo_leaves_what_took_the_place_of_its_item() {
        use std::os::windows::fs::FileTimesExt;
        let dir = std::env::temp_dir().join(format!("rf-born-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let history: &'static super::Mutex<History> = Box::leak(Box::default());
        // (many files, so that the folder is listed; and two that are asked one by one)
        for count in [2, 20] {
            let made: Vec<PathBuf> = (0..count).map(|i| dir.join(format!("{count}-{i}.txt"))).collect();
            made.iter().for_each(|p| std::fs::write(p, "copy").unwrap());
            let pairs: Vec<(PathBuf, PathBuf)> = made.iter().map(|p| (dir.join("from").join(p.file_name().unwrap()), p.clone())).collect();
            let born = super::Born::of(&UndoOp::Transferred { kind: Transfer::Copy, pairs: pairs.clone() });
            assert_eq!(born.0.as_ref().unwrap().wait().len(), count);
            assert!(born.others(&made).is_empty(), "nothing has changed");
            std::fs::write(&made[0], "written into").unwrap();
            // (a new file at once would get the old one's date: see `Born`)
            let later = super::SystemTime::now() + super::Duration::from_secs(60);
            std::fs::File::options().write(true).open(&made[1]).unwrap().set_times(std::fs::FileTimes::new().set_created(later)).unwrap();
            for kind in [Transfer::Copy, Transfer::Move] {
                let all = std::sync::Arc::new(Transferring { kind, undo: true, did: Default::default(), born: born.clone(), history });
                let mut job = ReplayJob { names: Default::default(), pairs: pairs.clone(), all: all.clone() };
                let mut items = made.clone();
                let said = job.leave_others(&mut items).expect("one is another file");
                assert!(said.contains(&format!("{count}-1.txt")) && !said.contains('{'), "{said}");
                assert!(items.len() == count - 1 && !items.contains(&made[1]) && items.contains(&made[0]));
                job.ended(Vec::new(), Vec::new(), End::Cancelled);
                let did = std::mem::take(&mut *all.did.lock());
                assert!(did.left.len() == count - 1 && !did.left.contains(&pairs[1]), "it is not this operation's any more");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A move that was carried on after its drive had been away put the created dates of the originals on its files. They are still the
    /// ones Undo knows; one that was not moved, as its original is still there, is compared as before.
    #[cfg(windows)]
    #[test]
    fn undo_knows_the_files_of_a_move_that_was_carried_on() {
        use std::os::windows::fs::FileTimesExt;
        let dir = std::env::temp_dir().join(format!("rf-carried-on-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (card, dest) = (dir.join("card"), dir.join("Photos"));
        std::fs::create_dir_all(&card).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(card.join("stays.jpg"), "original").unwrap();
        let pairs: Vec<_> = ["moved.jpg", "stays.jpg"].iter().map(|n| (card.join(n), dest.join(n))).collect();
        let made: Vec<PathBuf> = pairs.iter().map(|p| p.1.clone()).collect();
        made.iter().for_each(|p| std::fs::write(p, "copy").unwrap());
        let op = UndoOp::Transferred { kind: Transfer::Move, pairs };
        let born = super::Born::of(&op);
        born.0.as_ref().unwrap().wait();
        let history = super::Mutex::new(History::default());
        history.lock().undo.push(super::Entry { op, drives: Default::default(), born });
        let years_ago = super::SystemTime::UNIX_EPOCH + super::Duration::from_secs(1_400_000_000);
        for p in &made {
            std::fs::File::options().write(true).open(p).unwrap().set_times(std::fs::FileTimes::new().set_created(years_ago)).unwrap();
        }
        let others = || history.lock().undo[0].born.others(&made);
        assert_eq!(others(), made);
        super::look_again(&history, &dir.join("Elsewhere"));
        assert_eq!(others(), made, "a move to another folder");
        super::look_again(&history, &dest);
        assert_eq!(others(), made[1..]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn undo_create_leaves_a_replacement_in_place_even_in_a_batch() {
        use std::os::windows::fs::FileTimesExt;
        let dir = std::env::temp_dir().join(format!("rf-undo-create-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for batch in [false, true] {
            let (one, two) = (dir.join(format!("{batch}-one.txt")), dir.join("two.txt"));
            std::fs::write(&one, "new").unwrap();
            std::fs::write(&two, "new").unwrap();
            let mut items = if batch { vec![one.clone(), two.clone()] } else { vec![one.clone()] };
            let op = if batch { UndoOp::CreatedAll { paths: items.clone() } } else { UndoOp::Created { path: one.clone() } };
            let born = super::Born::of(&op);
            assert_eq!(born.0.as_ref().unwrap().wait().len(), items.len());
            std::fs::rename(&one, dir.join(format!("old-{batch}.txt"))).unwrap();
            std::fs::write(&one, "different").unwrap();
            std::fs::write(&two, "edited").unwrap();
            // Give the replacement a different date even if Windows would reuse the old one.
            let later = super::SystemTime::now() + super::Duration::from_secs(60);
            std::fs::File::options().write(true).open(&one).unwrap().set_times(std::fs::FileTimes::new().set_created(later)).unwrap();
            let said = born.leave_others(&mut items, None).unwrap();
            assert!(said.contains("one.txt"));
            assert_eq!(items, if batch { vec![two.clone()] } else { Vec::new() });
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A Redo in several jobs, one for each folder, and something new is done between them: nothing is left to redo.
    #[test]
    fn a_redo_in_several_folders_is_published_by_its_last_job() {
        let pair = |n: &str| (PathBuf::from(format!("from/{n}")), PathBuf::from(format!("to/{n}")));
        for edit in [false, true] {
            let history: &'static super::Mutex<History> = Box::leak(Box::default());
            history.lock().redo.push(UndoOp::Transferred { kind: Transfer::Move, pairs: vec![pair("a/1"), pair("b/2")] }.into());
            history.lock().begin(Replay::Redo).unwrap();
            let all = std::sync::Arc::new(Transferring { kind: Transfer::Move, undo: false, did: Default::default(), born: Default::default(), history });
            let job = |n: &str| ReplayJob { names: Default::default(), pairs: vec![pair(n)], all: all.clone() };
            let (one, two) = (job("a/1"), job("b/2"));
            drop(all);
            one.not_begun();
            let running = history.lock().pending.is_some();
            assert!(running && history.lock().redo.is_empty(), "the other folder is still at work");
            if edit {
                history.lock().push(UndoOp::Created { path: "new".into() });
            }
            two.not_begun();
            let h = history.lock();
            assert!(h.pending.is_none());
            assert_eq!((h.undo.len(), h.redo.len()), if edit { (1, 0) } else { (0, 1) });
            if let Some(super::Entry { op: UndoOp::Transferred { pairs, .. }, .. }) = h.redo.last() {
                assert_eq!(*pairs, [pair("a/1"), pair("b/2")]);
            }
        }
    }

    /// What such an Undo or Redo did is read from the disk and from what the engine reports.
    #[test]
    fn an_undo_or_redo_knows_what_it_did() {
        let dir = std::env::temp_dir().join(format!("rf-replay-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let pair = |n: &str| (dir.join("from").join(n), dir.join("to").join(n));
        // `a` is where the job takes it, `b` is still where it was
        let run = |kind, undo: bool, end: &dyn Fn(ReplayJob)| {
            let all = Transferring::new(kind, undo);
            end(ReplayJob { names: Default::default(), pairs: vec![pair("a"), pair("b")], all: all.clone() });
            let did = std::mem::take(&mut *all.did.lock());
            did
        };
        let put = |list: &[PathBuf]| {
            let _ = std::fs::remove_dir_all(&dir);
            for p in list {
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(p, "x").unwrap();
            }
        };
        let (a, b) = (pair("a"), pair("b"));
        let back = |p: &(PathBuf, PathBuf)| (p.1.clone(), p.0.clone());
        let half = || Did { went: vec![a.clone()], left: vec![b.clone()], waits: true, ..Did::default() };
        // undo of a move
        put(&[a.0.clone(), b.1.clone()]);
        assert_eq!(run(Transfer::Move, true, &|j| j.ended(vec![back(&a)], vec![], End::Cancelled)), half());
        assert_eq!(run(Transfer::Move, true, &|j| j.ended(vec![back(&a)], vec![], End::Whole)), Did { left: vec![], waits: false, ..half() }, "`b` was skipped by choice");
        // redo of a move, `b` only copied when it ended
        put(&[b.0.clone(), a.1.clone(), b.1.clone()]);
        assert_eq!(run(Transfer::Move, false, &|j| j.ended(vec![a.clone()], vec![b.clone()], End::Cancelled)), Did { copied: vec![b.clone()], ..half() });
        // undo and redo of a copy
        put(&[a.0.clone(), b.0.clone(), b.1.clone()]);
        assert_eq!(run(Transfer::Copy, true, &|j| j.deleted(End::Failed)), Did { failed: true, waits: false, ..half() });
        put(&[a.0.clone(), b.0.clone(), a.1.clone()]);
        assert_eq!(run(Transfer::Copy, false, &|j| j.ended(vec![a.clone()], vec![], End::Cancelled)), half());
        // the drive was taken out in the middle: the rest is still to do when it is back
        #[cfg(windows)]
        if let Some(free) = ('D'..='Z').rev().map(|l| PathBuf::from(format!("{l}:\\"))).find(|r| !r.exists()) {
            let away = (a.0.clone(), free.join("a"));
            let all = Transferring::new(Transfer::Move, true);
            ReplayJob { names: Default::default(), pairs: vec![away.clone()], all: all.clone() }.ended(vec![], vec![], End::Failed);
            let did = std::mem::take(&mut *all.did.lock());
            assert!(did.left == [away] && did.waits, "{did:?}");
        }
        // cancelled while it waited for its turn, and a way that does not report
        assert_eq!(run(Transfer::Copy, false, &|j| j.not_begun()), Did { left: vec![a.clone(), b.clone()], waits: true, ..Did::default() });
        assert_eq!(run(Transfer::Copy, false, &|j| drop(j)), Did { went: vec![a.clone(), b.clone()], ..Did::default() });
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Copies of a move that ended early are taken away by Undo only while their originals are there.
    #[test]
    fn copies_whose_originals_are_away_are_no_plain_copies() {
        let dir = std::env::temp_dir().join(format!("rf-undo-only-copied-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("card")).unwrap();
        for f in ["here.jpg", "card/a.jpg"] {
            std::fs::write(dir.join(f), f).unwrap();
        }
        let pair = |from: &str| (dir.join(from), PathBuf::from("D:/").join(from));
        let pairs = vec![pair("here.jpg"), pair("card/a.jpg"), pair("removed.jpg"), pair("moved.jpg")];
        let copies = pairs[..3].iter().map(|(_, to)| to.clone()).collect();
        let run = || super::only_copied(pairs.clone(), &copies);
        assert_eq!(run(), (vec![pair("here.jpg"), pair("card/a.jpg")], vec![pair("removed.jpg"), pair("moved.jpg")]));
        std::fs::rename(dir.join("card"), dir.join("pulled out")).unwrap();
        assert_eq!(run(), (vec![pair("here.jpg")], vec![pair("card/a.jpg"), pair("removed.jpg"), pair("moved.jpg")]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A move to another drive that was cancelled has left copies beside their originals: Undo takes the copies away. Taken for moved
    /// items they went back onto the originals, with a question about each.
    #[test]
    fn a_cancelled_move_is_undone_as_the_copy_it_was() {
        let pair = |n: &str| (PathBuf::from(format!("C:/{n}")), PathBuf::from(format!("D:/{n}")));
        let kinds = |ops: Vec<UndoOp>| -> Vec<(bool, usize)> {
            let one = |op: UndoOp| match op {
                UndoOp::Transferred { kind, pairs } => (kind == Transfer::Copy, pairs.len()),
                _ => unreachable!(),
            };
            ops.into_iter().map(one).collect()
        };
        assert_eq!(kinds(super::of_transfer(Transfer::Move, vec![], vec![pair("a"), pair("b")])), [(true, 2)]);
        assert_eq!(kinds(super::of_transfer(Transfer::Move, vec![pair("a")], vec![pair("b")])), [(false, 1), (true, 1)]);
        assert_eq!(kinds(super::of_transfer(Transfer::Move, vec![pair("a")], vec![])), [(false, 1)]);
        assert!(super::of_transfer(Transfer::Copy, vec![], vec![]).is_empty());
    }

    #[test]
    fn a_moved_item_goes_back_under_its_own_name() {
        let p = |s: &str| PathBuf::from(s);
        let pairs = [("a/photo.jpg", "b/photo (2).jpg"), ("a/kept.jpg", "b/kept.jpg"), ("c/note.txt", "b/note as asked.txt"), ("::{phone}/id1", "b/IMG.jpg")];
        let groups = by_folder(pairs.iter().map(|(was, is)| (p(is), p(was))));
        let (items, names) = &groups[&p("a")];
        assert_eq!(*items, vec![p("b/photo (2).jpg"), p("b/kept.jpg")]);
        assert_eq!(names.len(), 1, "only an item whose name changed gets one");
        assert_eq!(names[&p("b/photo (2).jpg")], "photo.jpg");
        assert_eq!(groups[&p("c")].1[&p("b/note as asked.txt")], "note.txt");
        assert!(groups[&p("::{phone}")].1.is_empty(), "a phone's id is not a name");
        // and Redo takes it to the name it was given there
        let again = by_folder(pairs.iter().map(|(was, is)| (p(was), p(is))));
        assert_eq!(again[&p("b")].1[&p("a/photo.jpg")], "photo (2).jpg");
        assert_eq!(again[&p("b")].1.len(), 2);
    }

    #[test]
    fn only_items_that_moved_take_their_tags_along() {
        let dir = std::env::temp_dir().join(format!("rf-undo-arrived-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pair = |a: &str, b: &str| (dir.join(a), dir.join(b));
        for name in ["moved to", "stayed", "taken", "taken to"] {
            std::fs::write(dir.join(name), name).unwrap();
        }
        let pairs = vec![pair("moved", "moved to"), pair("stayed", "stayed to"), pair("taken", "taken to"), pair("gone", "gone to")];
        assert_eq!(super::arrived(pairs), [pair("moved", "moved to")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Issue 7819: the bin was emptied, and the menu still offered to undo the delete and the creation before it.
    #[test]
    fn a_delete_whose_items_left_the_bin_is_forgotten() {
        let dir = std::env::temp_dir().join(format!("rf-undo-emptied-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        let item = |n: &str| (dir.join(n), dir.join("bin").join(n));
        let older = UndoOp::Renamed { from: "a".into(), to: "b".into() };
        let after = |ops: Vec<UndoOp>| {
            let h = super::Mutex::new(History::default());
            ops.into_iter().for_each(|op| h.lock().push(op));
            super::drop_spent(&h, |e| super::nothing_left(&e.op));
            h.into_inner().undo.len()
        };
        let made = UndoOp::Created { path: dir.join("one") };
        let deleted = UndoOp::Recycled { pairs: vec![item("one"), item("two")] };
        // one of the two is still in the bin
        std::fs::write(dir.join("bin").join("two"), "").unwrap();
        assert_eq!(after(vec![older.clone(), made.clone(), deleted.clone()]), 3);
        // emptied: the delete goes, and so does the creation of what it deleted
        std::fs::remove_file(dir.join("bin").join("two")).unwrap();
        assert_eq!(after(vec![older.clone(), made.clone(), deleted.clone()]), 1);
        // something newer on top is not passed over
        assert_eq!(after(vec![deleted, older.clone()]), 2);
        // a drive that is away is no emptied bin
        let away = UndoOp::Recycled { pairs: vec![(dir.join("x"), dir.join("no such bin").join("x"))] };
        assert_eq!(after(vec![older, away]), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_undo_button_of_a_card_needs_its_own_record_on_top_of_the_stack() {
        let made = PathBuf::from(r"C:\rf-test-card\made.bin");
        let copy = UndoOp::Transferred { kind: Transfer::Copy, pairs: vec![(PathBuf::from(r"C:\rf-test-card\src.bin"), made.clone())] };
        let bin = UndoOp::Recycled { pairs: vec![(PathBuf::from(r"C:\rf-test-card\gone.bin"), PathBuf::from(r"C:\$Recycle.Bin\S-1\$R123.bin"))] };
        assert!(!top_made(&[], &made), "an empty stack");
        assert!(top_made(&[copy.clone()], &made));
        assert!(!top_made(&[copy.clone()], std::path::Path::new(r"C:\rf-test-card\src.bin")), "the source is not what the copy made");
        assert!(top_made(std::slice::from_ref(&bin), std::path::Path::new(r"C:\$Recycle.Bin\S-1\$R123.bin")));
        // a newer operation on top: the button would undo that one instead
        assert!(!top_made(&[copy.clone(), UndoOp::Created { path: PathBuf::from(r"C:\rf-test-card\other") }], &made));
        assert!(top_made(&[bin, copy], &made));
    }
}

impl History {
    /// The Status Center row still has the first run. After Redo its files can have new names in the Recycle Bin.
    fn organizer_row(&mut self, row: &mut crate::organizer::Record) -> Option<bool> {
        let Some(i) = self.undo.iter().rposition(|e| matches!(&e.op, UndoOp::Organized { rec } if rec.token == row.token)) else {
            return Some(false);
        };
        if self.pending.is_some() || self.asking {
            return None;
        }
        let entry = self.undo.remove(i);
        self.undo.push(entry);
        self.changes += 1;
        let UndoOp::Organized { rec } = self.begin(Replay::Undo)? else { unreachable!() };
        *row = rec;
        Some(true)
    }
}

/// A run started by a rule has a row but no entry in the keyboard history.
pub(crate) struct OrganizerReplay {
    pub tracked: bool,
    pub done: crate::organizer::Record,
    born: Born,
}

impl OrganizerReplay {
    pub(crate) fn keyboard() -> Self {
        Self { tracked: true, done: Default::default(), born: std::mem::take(&mut HISTORY.lock().begun_born) }
    }

    pub(crate) fn row(rec: &mut crate::organizer::Record) -> Option<Self> {
        let tracked = HISTORY.lock().organizer_row(rec)?;
        Some(Self { tracked, done: Default::default(), born: Born(None) })
    }

    pub(crate) fn restored(&mut self, pairs: Vec<(PathBuf, PathBuf)>) {
        self.born = Born::restored(&pairs.iter().map(|(orig, _)| orig.clone()).collect::<Vec<_>>());
        self.done.recycled = pairs;
    }

    pub(crate) fn leave_others(&self, paths: &mut Vec<PathBuf>) -> Option<String> {
        self.born.leave_others(paths, None)
    }
}

impl Drop for OrganizerReplay {
    fn drop(&mut self) {
        if self.tracked {
            let mut h = HISTORY.lock();
            h.begun_born = std::mem::take(&mut self.born);
            h.publish((self.done.count() > 0).then(|| UndoOp::Organized { rec: std::mem::take(&mut self.done) }));
        }
    }
}

/// (where an item is, where it goes) pairs by the folder they go to, with the new name of each item that does not go there under
/// the one it has now. WHY (issue 5266): "Keep both" and "Copy as…" name the arriving item, and a transfer told only the folder
/// left that name on it.
fn by_folder(pairs: impl Iterator<Item = (PathBuf, PathBuf)>) -> std::collections::BTreeMap<PathBuf, (Vec<PathBuf>, Names)> {
    let mut groups: std::collections::BTreeMap<PathBuf, (Vec<PathBuf>, Names)> = Default::default();
    for (now, to) in pairs {
        let Some(parent) = to.parent() else { continue };
        let (items, names) = groups.entry(parent.to_path_buf()).or_default();
        // (a phone's paths end in an id, not in a name)
        if to.file_name() != now.file_name() && !crate::status_center::is_shell_name(&now) && !crate::status_center::is_shell_name(&to) {
            if let Some(name) = to.file_name() {
                names.insert(now.clone(), name.into());
            }
        }
        items.push(now);
    }
    groups
}

/// The renames that take a batch back.
pub(crate) fn reversed(pairs: &[(String, String)]) -> Vec<(String, String)> {
    pairs.iter().map(|(old, new)| (new.clone(), old.clone())).collect()
}

fn rename_batch(title: &str, dir: PathBuf, pairs: Vec<(String, String)>, cx: &mut App) {
    let mut replay = RenameReplay::default();
    start_rename(cx, format!("{title} {}", crate::i18n::items(pairs.len())), move |_| {
        let (done, errors) = crate::bulk_rename::rename_all(&dir, &pairs);
        let r = if errors.is_empty() { Ok(true) } else { Err(anyhow::anyhow!(errors.join("\n"))) };
        let paths = crate::bulk_rename::in_folder(&dir, &done);
        if !done.is_empty() {
            replay.renamed(UndoOp::RenamedAll { dir, pairs: done });
        }
        (paths, r)
    });
}

/// Which of a transfer's `pairs` are plain copies, for a move that ended early and has said so in `copies`, and which went.
///
/// WHY: with the camera card pulled out in the middle of a move, the copies are all there is to be had. Undo of a copy would delete them
/// without the card. Taken for moved, Undo asks for the card first.
pub(crate) fn only_copied(pairs: Vec<(PathBuf, PathBuf)>, copies: &std::collections::HashSet<PathBuf>) -> (Vec<(PathBuf, PathBuf)>, Vec<(PathBuf, PathBuf)>) {
    // (each folder is looked for once: a drive or a share that is away can take long to say so)
    let mut folders = std::collections::HashMap::new();
    pairs.into_iter().partition(|(from, to)| {
        copies.contains(to) && from.parent().is_none_or(|dir| *folders.entry(dir.to_path_buf()).or_insert_with(|| there(dir))) && there(from)
    })
}

/// What to record of a transfer: what `went`, and what a move that ended early has only `copied`. Undo removes those copies; the
/// originals never left.
pub(crate) fn of_transfer(kind: Transfer, went: Vec<(PathBuf, PathBuf)>, copied: Vec<(PathBuf, PathBuf)>) -> Vec<UndoOp> {
    let op = |(kind, pairs): (Transfer, Vec<_>)| (!pairs.is_empty()).then_some(UndoOp::Transferred { kind, pairs });
    [(kind, went), (Transfer::Copy, copied)].into_iter().filter_map(op).collect()
}

/// The pairs whose item is at its new place on the disk and no longer at its old one: what an Undo or a Redo that skips some of its
/// items did move.
pub(crate) fn arrived(pairs: Vec<(PathBuf, PathBuf)>) -> Vec<(PathBuf, PathBuf)> {
    pairs.into_iter().filter(|(from, to)| there(to) && !there(from)).collect()
}

/// Runs renames and moves, the first time or by an Undo or a Redo. `work` gives back the (old, new) paths of what it renamed or moved:
/// the tags follow those.
pub(crate) fn start_rename(cx: &mut App, title: String, work: impl FnOnce(&rf_win::fileops::Tracker) -> (Vec<(PathBuf, PathBuf)>, anyhow::Result<bool>) + Send + 'static) {
    let renamed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let done = renamed.clone();
    crate::status_center::start_with(
        cx,
        title,
        move |t| {
            let (pairs, r) = work(&t);
            *done.lock().unwrap() = pairs;
            r
        },
        Some(Box::new(move |_, cx| {
            let pairs = renamed.lock().unwrap();
            crate::tags::renamed(cx, &pairs);
            crate::places::pins_follow_batch(cx, &pairs);
        })),
    );
}

fn rename_one(title: &str, from: PathBuf, to: PathBuf, cx: &mut App) {
    let name = to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut replay = RenameReplay::default();
    start_rename(cx, format!("{title} {name}"), move |_| {
        let r = rf_win::fileops::rename_back(&from, &name);
        if matches!(r, Ok(true)) {
            replay.renamed(UndoOp::Renamed { from: from.clone(), to: to.clone() });
            (vec![(from, to)], r)
        } else {
            (Vec::new(), r)
        }
    });
}

fn replay_flatten(title: &str, dir: PathBuf, mut rec: crate::ops::Flattened, undo: bool, cx: &mut App) {
    let name = rf_core::history::display_name(&dir);
    let mut replay = RenameReplay::default();
    start_rename(cx, format!("{title} {name}"), move |_| {
        let r = if undo { crate::ops::unflatten(&mut rec) } else { crate::ops::reflatten(&mut rec) };
        // Like a bulk rename, a partial Flatten folder needs the same successful moves for tags and for the next Ctrl+Y or Ctrl+Z.
        let paths = if undo { rec.moves.iter().map(|(old, new)| (new.clone(), old.clone())).collect() } else { rec.moves.clone() };
        if !rec.moves.is_empty() || !rec.removed.is_empty() {
            replay.renamed(UndoOp::Flattened { dir, rec });
        }
        (paths, r)
    });
}

/// Check before delete_ex releases folders or removes their pins. A new folder with the same name may now have files of its own.
fn recycle_again(mut paths: Vec<PathBuf>, history: DeleteHistory, cx: &mut App) {
    let born = std::mem::take(&mut HISTORY.lock().begun_born);
    if born.0.is_none() {
        return crate::status_center::delete_ex(cx, paths, false, history);
    }
    cx.spawn(async move |cx| {
        let (paths, others) = cx.background_executor().spawn(async move {
            let others = born.leave_others(&mut paths, None);
            (paths, others)
        }).await;
        cx.update(|cx| {
            if let Some(why) = others {
                let title = if matches!(history, DeleteHistory::Redo(_)) {
                    format!("{}: {}", t!("Yinele"), t!("Silme"))
                } else {
                    format!("{}: {}", t!("Geri al"), t!("Oluşturma"))
                };
                crate::status_center::start_with(cx, title, move |_| Err(anyhow::anyhow!(why)), None);
            }
            if !paths.is_empty() {
                crate::status_center::delete_ex(cx, paths, false, history);
            }
        });
    })
    .detach();
}

/// Puts the dates back (`undo`), or changes them once more. What cannot be reached any more is left out of the next Redo or Undo.
fn date_again(items: Vec<(PathBuf, Dates, Dates)>, undo: bool, cx: &mut App) {
    let mut replay = RenameReplay::default();
    let title = format!("{}: {}", if undo { t!("Geri al") } else { t!("Yinele") }, t!("Tarih değişikliği"));
    crate::status_center::start_with(cx, title, move |_| {
        let (mut done, mut errors) = (Vec::new(), Vec::new());
        for (path, was, now) in items {
            match rf_win::fileinfo::set_dates(&path, if undo { was } else { now }) {
                Ok(_) => done.push((path, was, now)),
                Err(e) => errors.push(format!("{}: {e}", path.display())),
            }
        }
        if !done.is_empty() {
            replay.renamed(UndoOp::Dated { items: done });
        }
        anyhow::ensure!(errors.is_empty(), errors.join("\n"));
        Ok(true)
    }, None);
}

fn undo_op(op: UndoOp, cx: &mut App) {
    match op {
        UndoOp::RenamedAll { dir, pairs } => rename_batch(t!("Geri alınıyor: yeniden adlandırma →"), dir, reversed(&pairs), cx),
        UndoOp::Renamed { from, to } => rename_one(t!("Geri alınıyor: yeniden adlandırma →"), to, from, cx),
        UndoOp::Created { path } => recycle_again(vec![path], DeleteHistory::Ignore, cx),
        UndoOp::CreatedAll { paths } => recycle_again(paths, DeleteHistory::Ignore, cx),
        UndoOp::Transferred { kind: Transfer::Copy, pairs } => {
            let made = pairs.iter().map(|(_, dst)| dst.clone()).collect();
            let all = Transferring::new(Transfer::Copy, true);
            crate::status_center::delete_ex(cx, made, false, DeleteHistory::Undo(ReplayJob { names: Names::new(), pairs, all }))
        }
        // Move everything back, grouped by original folder.
        UndoOp::Transferred { kind: Transfer::Move, pairs } => transfer_again(Transfer::Move, pairs, true, cx),
        UndoOp::Recycled { pairs } => {
            let mut replay = RecycleReplay::default();
            let n = pairs.len();
            let back = std::sync::Arc::new(Mutex::new(Vec::<PathBuf>::new()));
            let came = back.clone();
            crate::status_center::start_with(cx, format!("{} {}", t!("Geri dönüşüm kutusundan geri yükleniyor:"), crate::i18n::items(n)), move |t| {
                // each item moved back by us, one at a time and cancellable (issue 571: the shell's verb could wait for ever)
                let cancel = t.cancel.clone();
                let r = rf_win::recycle::restore_moved(&pairs, &|| cancel.load(std::sync::atomic::Ordering::Relaxed));
                // The shell can skip or rename a conflict without reporting the destination.
                // Never redo a delete against the unrelated file occupying its old name.
                let restored = !r.done.is_empty();
                let paths: Vec<_> = r.done.iter().map(|(orig, _)| orig.clone()).collect();
                let born = Born::restored(&paths);
                HISTORY.lock().begun_born = born;
                *came.lock() = paths;
                replay.moved(r.done);
                // an item whose old place is taken goes to the shell's restore, which asks what to do
                if !r.taken.is_empty() {
                    let wanted: Vec<String> = r.taken.iter().map(|(_, bin)| bin.to_string_lossy().into_owned()).collect();
                    // (the items are found from the paths themselves; listing the whole bin asked the file system for every item, issue 2113)
                    let items = rf_win::recycle::items_by_keys(&wanted)?;
                    anyhow::ensure!(items.len() == wanted.len(), t!("öğeler geri dönüşüm kutusunda bulunamadı"));
                    rf_win::recycle::restore(&items)?;
                    came.lock().extend(crate::places::back_from_bin(&items));
                }
                anyhow::ensure!(restored || !r.taken.is_empty() || r.gone == 0, t!("öğeler geri dönüşüm kutusunda bulunamadı"));
                Ok(true)
            }, Some(Box::new(move |_, cx| crate::places::pins_return(cx, &back.lock()))));
        }
        UndoOp::Flattened { dir, rec } => replay_flatten(t!("Geri alınıyor: düzleştirme →"), dir, rec, true, cx),
        UndoOp::Organized { rec } => crate::organizer::undo_run(rec, OrganizerReplay::keyboard(), None, cx),
        UndoOp::Dated { items } => date_again(items, true, cx),
    }
}

/// Moves the items of a move back (`undo`), or copies or moves them once more.
fn transfer_again(kind: Transfer, pairs: Vec<(PathBuf, PathBuf)>, undo: bool, cx: &mut App) {
    let all = Transferring::new(kind, undo);
    let mut of: HashMap<PathBuf, (PathBuf, PathBuf)> = pairs.iter().map(|p| (if undo { p.1.clone() } else { p.0.clone() }, p.clone())).collect();
    for (dir, (items, names)) in by_folder(pairs.into_iter().map(|(from, to)| if undo { (to, from) } else { (from, to) })) {
        let pairs = items.iter().filter_map(|item| of.remove(item)).collect();
        crate::status_center::transfer_replayed(cx, kind, items, dir, ReplayJob { names, pairs, all: all.clone() });
    }
}

fn redo_op(op: UndoOp, cx: &mut App) {
    match op {
        UndoOp::RenamedAll { dir, pairs } => rename_batch(t!("Yineleniyor: yeniden adlandırma →"), dir, pairs, cx),
        UndoOp::Renamed { from, to } => rename_one(t!("Yineleniyor: yeniden adlandırma →"), from, to, cx),
        UndoOp::Created { .. } | UndoOp::CreatedAll { .. } => {}
        // (under the names they had there: asked again, another answer would leave this record naming an item that is not there)
        UndoOp::Transferred { kind, pairs } => transfer_again(kind, pairs, false, cx),
        UndoOp::Recycled { pairs } => {
            recycle_again(pairs.into_iter().map(|(orig, _)| orig).collect(), DeleteHistory::Redo(RecycleReplay::default()), cx)
        }
        UndoOp::Flattened { dir, rec } => replay_flatten(t!("Yineleniyor: düzleştirme →"), dir, rec, false, cx),
        UndoOp::Organized { rec } => crate::organizer::redo_run(rec, cx),
        UndoOp::Dated { items } => date_again(items, false, cx),
    }
}
