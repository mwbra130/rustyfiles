//! Undo (Ctrl+Z) and redo (Ctrl+Y) for operations done in rustyfiles. The shell's own undo
//! stack is not scriptable, so we record what each operation did and run the inverse.

use crate::t;
use crate::status_center::DeleteHistory;
use std::path::PathBuf;

use gpui::*;
use parking_lot::Mutex;
use rf_win::fileops::Transfer;

#[derive(Debug, Clone)]
pub enum UndoOp {
    Renamed { from: PathBuf, to: PathBuf },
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
}

static HISTORY: Mutex<History> = Mutex::new(History { undo: Vec::new(), redo: Vec::new(), pending: None });
const MAX: usize = 50;

#[derive(Default)]
struct History {
    undo: Vec<UndoOp>,
    redo: Vec<UndoOp>,
    pending: Option<Replay>,
}

#[derive(Clone, Copy)]
enum Replay {
    Undo,
    Redo,
    Superseded,
}

impl History {
    fn push_undo(&mut self, op: UndoOp) {
        self.undo.push(op);
        if self.undo.len() > MAX {
            self.undo.remove(0);
        }
    }

    fn push(&mut self, op: UndoOp) {
        self.redo.clear();
        // A restore finishing later must not bring back redo after a new edit.
        if matches!(self.pending, Some(Replay::Undo)) {
            self.pending = Some(Replay::Superseded);
        }
        self.push_undo(op);
    }

    fn begin(&mut self, action: Replay) -> Option<UndoOp> {
        if self.pending.is_some() {
            return None;
        }
        let op = match action {
            Replay::Undo => self.undo.pop()?,
            Replay::Redo => self.redo.pop()?,
            Replay::Superseded => return None,
        };
        if matches!(op, UndoOp::Recycled { .. }) {
            self.pending = Some(action);
        } else if matches!(action, Replay::Redo) {
            self.push_undo(op.clone());
        } else if !matches!(op, UndoOp::Created { .. } | UndoOp::CreatedAll { .. }) {
            self.redo.push(op.clone());
        }
        Some(op)
    }

    fn finish(&mut self, pairs: Vec<(PathBuf, PathBuf)>) {
        let action = self.pending.take();
        if pairs.is_empty() {
            return;
        }
        let op = UndoOp::Recycled { pairs };
        match action {
            Some(Replay::Undo) => self.redo.push(op),
            Some(Replay::Redo) => self.push_undo(op),
            _ => {}
        }
    }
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

pub fn push(op: UndoOp) {
    HISTORY.lock().push(op);
}

/// A short name for what an operation did, for a menu entry that says what it would undo ("Geri al: Silme").
fn label(op: &UndoOp) -> &'static str {
    match op {
        UndoOp::Renamed { .. } => t!("Yeniden adlandırma"),
        UndoOp::Created { .. } | UndoOp::CreatedAll { .. } => t!("Oluşturma"),
        UndoOp::Transferred { kind: Transfer::Copy, .. } => t!("Kopyalama"),
        UndoOp::Transferred { kind: Transfer::Move, .. } => t!("Taşıma"),
        UndoOp::Recycled { .. } => t!("Silme"),
        UndoOp::Flattened { .. } => t!("Klasörü düzleştirme"),
        UndoOp::Organized { .. } => t!("Düzenleme"),
    }
}

/// What Ctrl+Z would undo now and what Ctrl+Y would redo (`None`: nothing).
pub fn next_labels() -> (Option<&'static str>, Option<&'static str>) {
    let h = HISTORY.lock();
    if h.pending.is_some() { return (None, None); }
    (h.undo.last().map(label), h.redo.last().map(label))
}

/// Reverses the most recent operation (in the background, through the Status Center).
pub fn undo(cx: &mut App) {
    let Some(op) = HISTORY.lock().begin(Replay::Undo) else { return };
    undo_op(op, cx);
}

/// Whether the most recent operation is a copy, move or recycle that made `path` (a copy or
/// move's new item, or the item's place in the Recycle Bin). The cards that offer "Geri al" ask
/// this: the button undoes the top of the stack, so it must be their own operation's record.
pub fn last_made(path: &std::path::Path) -> bool {
    let h = HISTORY.lock();
    h.pending.is_none() && top_made(&h.undo, path)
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
    use super::{History, PathBuf, Replay, Transfer, UndoOp, top_made};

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

/// Takes one folder organizer run off the undo stack (the "Geri al" button of its Status Center row
/// undoes it itself) and keeps it for Ctrl+Y. False when it is not on the stack: it ran by itself, or
/// 50 newer operations have pushed it off, or it was undone already.
pub fn forget_organized(token: u64) -> bool {
    let mut h = HISTORY.lock();
    let Some(i) = h.undo.iter().rposition(|op| matches!(op, UndoOp::Organized { rec } if rec.token == token)) else { return false };
    let op = h.undo.remove(i);
    h.redo.push(op);
    true
}

fn undo_op(op: UndoOp, cx: &mut App) {
    match op {
        UndoOp::Renamed { from, to } => {
            let name = from.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            crate::status_center::start(cx, format!("{} {name}", t!("Geri alınıyor: yeniden adlandırma →")), move |_| {
                rf_win::fileops::rename(&to, &name)
            });
        }
        UndoOp::Created { path } => crate::status_center::delete_ex(cx, vec![path], false, DeleteHistory::Ignore),
        UndoOp::CreatedAll { paths } => crate::status_center::delete_ex(cx, paths, false, DeleteHistory::Ignore),
        UndoOp::Transferred { kind: Transfer::Copy, pairs } => {
            crate::status_center::delete_ex(cx, pairs.into_iter().map(|(_, dst)| dst).collect(), false, DeleteHistory::Ignore)
        }
        UndoOp::Transferred { kind: Transfer::Move, pairs } => {
            // Move everything back, grouped by original folder.
            let mut groups: std::collections::BTreeMap<PathBuf, Vec<PathBuf>> = Default::default();
            for (src, dst) in pairs {
                if let Some(parent) = src.parent() {
                    groups.entry(parent.to_path_buf()).or_default().push(dst);
                }
            }
            for (dir, items) in groups {
                crate::status_center::transfer_ex(cx, Transfer::Move, items, dir, false);
            }
        }
        UndoOp::Recycled { pairs } => {
            let mut replay = RecycleReplay::default();
            let n = pairs.len();
            crate::status_center::start(cx, format!("{} {}", t!("Geri dönüşüm kutusundan geri yükleniyor:"), crate::i18n::items(n)), move |t| {
                // each item moved back by us, one at a time and cancellable (issue 571: the shell's verb could wait for ever)
                let cancel = t.cancel.clone();
                let r = rf_win::recycle::restore_moved(&pairs, &|| cancel.load(std::sync::atomic::Ordering::Relaxed));
                // The shell can skip or rename a conflict without reporting the destination.
                // Never redo a delete against the unrelated file occupying its old name.
                let restored = !r.done.is_empty();
                replay.moved(r.done);
                // an item whose old place is taken goes to the shell's restore, which asks what to do
                if !r.taken.is_empty() {
                    let wanted: Vec<String> = r.taken.iter().map(|(_, bin)| bin.to_string_lossy().into_owned()).collect();
                    // (the items are found from the paths themselves; listing the whole bin asked the file system for every item, issue 2113)
                    let items = rf_win::recycle::items_by_keys(&wanted)?;
                    anyhow::ensure!(items.len() == wanted.len(), t!("öğeler geri dönüşüm kutusunda bulunamadı"));
                    rf_win::recycle::restore(&items)?;
                }
                anyhow::ensure!(restored || !r.taken.is_empty() || r.gone == 0, t!("öğeler geri dönüşüm kutusunda bulunamadı"));
                Ok(true)
            });
        }
        UndoOp::Flattened { dir, rec } => {
            let name = rf_core::history::display_name(&dir);
            crate::status_center::start(cx, format!("{} {name}", t!("Geri alınıyor: düzleştirme →")), move |_| crate::ops::unflatten(&rec));
        }
        UndoOp::Organized { rec } => crate::organizer::undo_run(rec, None, cx),
    }
}

/// Repeats the last undone operation.
pub fn redo(cx: &mut App) {
    let Some(op) = HISTORY.lock().begin(Replay::Redo) else { return };
    match op {
        UndoOp::Renamed { from, to } => {
            let name = to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            crate::status_center::start(cx, format!("{} {name}", t!("Yineleniyor: yeniden adlandırma →")), move |_| {
                rf_win::fileops::rename(&from, &name)
            });
        }
        UndoOp::Created { .. } | UndoOp::CreatedAll { .. } => {}
        UndoOp::Transferred { kind, pairs } => {
            let mut groups: std::collections::BTreeMap<PathBuf, Vec<PathBuf>> = Default::default();
            for (src, dst) in pairs {
                if let Some(parent) = dst.parent() {
                    groups.entry(parent.to_path_buf()).or_default().push(src);
                }
            }
            for (dir, items) in groups {
                crate::status_center::transfer_ex(cx, kind, items, dir, false);
            }
        }
        UndoOp::Recycled { pairs } => {
            crate::status_center::delete_ex(cx, pairs.into_iter().map(|(orig, _)| orig).collect(), false, DeleteHistory::Redo(RecycleReplay::default()))
        }
        UndoOp::Flattened { dir, rec } => {
            let name = rf_core::history::display_name(&dir);
            crate::status_center::start(cx, format!("{} {name}", t!("Yineleniyor: düzleştirme →")), move |_| crate::ops::reflatten(&rec));
        }
        UndoOp::Organized { rec } => crate::organizer::redo_run(rec, cx),
    }
}
