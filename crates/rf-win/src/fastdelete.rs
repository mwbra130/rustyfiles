//! Our own parallel permanent delete (Shift+Delete). The shell engine removes one file at a
//! time with a lot of bookkeeping per item; deleting the files of a tree in parallel and then
//! the emptied folders (deepest first) is much faster on SSDs.
//!
//! Only for permanent deletes: the recycle bin stays with the shell engine. Links and
//! junctions are removed as links (their targets are never entered). Whatever fails here
//! (in use, access denied, …) is handed to the shell engine at the end, which can retry or
//! ask for elevation.
//!
//! Blocking: call from a worker thread.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::fileops::Tracker;
use crate::wide::exact;

fn is_reparse(m: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    m.file_attributes() & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
}

/// A link's own directory bit: std reports junctions and folder symlinks as `is_dir() == false`
/// (they are "symlinks"), but they must be removed with RemoveDirectory.
fn dir_attr(m: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    m.file_attributes() & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY.0 != 0
}

/// Removes a file, clearing the read-only attribute if that is what stops it.
fn remove_file(p: &Path) -> std::io::Result<()> {
    let p = &*exact(p);
    match std::fs::remove_file(p) {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            let mut perm = std::fs::symlink_metadata(p)?.permissions();
            if !perm.readonly() {
                return Err(e);
            }
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            std::fs::set_permissions(p, perm)?;
            std::fs::remove_file(p)
        }
        r => r,
    }
}

/// A folder entry: links / junctions to folders are removed with `remove_dir` (the link only).
fn remove_link_or_dir(p: &Path) -> std::io::Result<()> {
    let p = &*exact(p);
    std::fs::remove_dir(p).or_else(|e| {
        // a read-only folder can't be removed either
        let mut perm = std::fs::symlink_metadata(p)?.permissions();
        if !perm.readonly() {
            return Err(e);
        }
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        std::fs::set_permissions(p, perm)?;
        std::fs::remove_dir(p)
    })
}

/// Walks `root` without following links: files (including links to files), folder links,
/// and real folders in walk order (parents before children).
/// Lists all under `root`. Pause and Cancel count here too, and the card names the folder being read (issue 6814: on a busy hard disk
/// the list took minutes, with neither); after a cancel the list is not whole.
fn walk(
    root: &Path, files: &mut Vec<PathBuf>, links: &mut Vec<PathBuf>, dirs: &mut Vec<PathBuf>,
    tracker: &Tracker, found: &mut impl FnMut(&Path),
) -> std::io::Result<()> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        if tracker.stopped() {
            return Ok(());
        }
        for e in std::fs::read_dir(exact(&d))? {
            // A single folder may have thousands of files and no subfolders to check (#6814).
            if tracker.stopped() {
                return Ok(());
            }
            let e = e?;
            let m = e.metadata()?;
            let p = d.join(e.file_name());
            found(&d);
            if is_reparse(&m) {
                if dir_attr(&m) { links.push(p) } else { files.push(p) }
            } else if m.is_dir() {
                stack.push(p);
            } else {
                files.push(p);
            }
        }
        dirs.push(d);
    }
    Ok(())
}

/// Permanently deletes `paths`. Returns like `fileops::delete_tracked`.
pub fn delete_permanent(paths: &[PathBuf], tracker: Arc<Tracker>, threads: usize) -> anyhow::Result<bool> {
    delete_inner(paths, tracker, threads, true)
}

/// [`delete_permanent`] for a machine with no shell window (`engine_guard`): the same parallel delete, but what it cannot remove is
/// not handed to the shell, it stays where it is and the answer is `Ok(false)` (or `Ok(false)` after a cancel; the caller looks at the
/// tracker to tell them apart). An item that is already gone counts as deleted.
pub fn delete_without_shell(paths: &[PathBuf], tracker: Arc<Tracker>, threads: usize) -> anyhow::Result<bool> {
    delete_inner(paths, tracker, threads, false)
}

/// Removes the source of a finished move: exactly the `files` that were verified at the
/// destination, then `dirs` (parents before children in the list) deepest first, and only when
/// empty. Something added to the source meanwhile is never touched; its folder then stays. Neither is a file `changed` says is not
/// the one that was verified any more.
/// No shell fallback. `true` when everything listed is gone.
///
/// The copy card still owns the move while its originals are being removed: `stopped` is asked between them.
pub(crate) fn remove_verified_until(files: &[PathBuf], dirs: &[PathBuf], changed: impl Fn(&Path) -> bool + Sync, stopped: impl Fn() -> bool + Sync) -> bool {
    let next = AtomicUsize::new(0);
    let failed = AtomicUsize::new(0);
    let threads = threads_for(dirs.first().map(std::slice::from_ref).unwrap_or(files)).min(files.len().max(1));
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                while let Some(f) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if stopped() {
                        return;
                    }
                    if changed(f) {
                        log::warn!("move: source {} kept, it was changed after it was copied", f.display());
                        failed.fetch_add(1, Ordering::Relaxed);
                    } else if let Err(e) = remove_file(f) {
                        log::info!("move: source {} kept ({e})", f.display());
                        failed.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
        }
    });
    for d in dirs.iter().rev() {
        if stopped() {
            return false;
        }
        // remove_dir refuses a folder that isn't empty: whatever appeared there stays
        if remove_link_or_dir(d).is_err() {
            failed.fetch_add(1, Ordering::Relaxed);
        }
    }
    failed.load(Ordering::Relaxed) == 0 && !stopped()
}

fn delete_inner(paths: &[PathBuf], tracker: Arc<Tracker>, threads: usize, shell_fallback: bool) -> anyhow::Result<bool> {
    let mut files = Vec::new();
    let mut links = Vec::new();
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut to_shell = Vec::new();
    // One count across the selection. Show the first item right away, then at most twice a second.
    let mut count = 0usize;
    let mut told: Option<Instant> = None;
    let mut found = |p: &Path| {
        count += 1;
        if told.is_none_or(|t| t.elapsed() >= Duration::from_millis(500)) {
            told = Some(Instant::now());
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            (tracker.on_progress)(0, 0, Some(format!("{} {count}  {name}", crate::tr::tr("Listeleniyor…"))));
        }
    };
    for p in paths {
        if tracker.stopped() {
            return Ok(false);
        }
        let m = match std::fs::symlink_metadata(exact(p)) {
            Ok(m) => m,
            // with no shell to hand it to, an item that is already gone is simply done
            Err(e) if !shell_fallback && e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                to_shell.push(p.clone());
                continue;
            }
        };
        found(p);
        if is_reparse(&m) {
            if dir_attr(&m) { links.push(p.clone()) } else { files.push(p.clone()) }
        } else if m.is_dir() {
            let (mut f, mut l, mut d) = (Vec::new(), Vec::new(), Vec::new());
            let listed = walk(p, &mut f, &mut l, &mut d, &tracker, &mut found);
            if tracker.cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }
            if listed.is_err() {
                // can't list it all (access denied somewhere): the shell handles the whole item
                to_shell.push(p.clone());
                continue;
            }
            files.extend(f);
            links.extend(l);
            dirs.extend(d);
        } else {
            files.push(p.clone());
        }
    }
    let total = (files.len() + links.len() + dirs.len()).max(1);
    let done = AtomicUsize::new(0);
    let next = AtomicUsize::new(0);
    let report = |name: Option<String>| {
        let d = done.load(Ordering::Relaxed).min(total);
        (tracker.on_progress)(1000, (d * 1000 / total) as u32, name);
    };
    std::thread::scope(|s| {
        for _ in 0..threads.clamp(1, files.len().max(1)) {
            s.spawn(|| {
                // WHY (issue 5533): this delete never read the paused flag, so the card said "Paused" and the files went on going
                while !tracker.stopped() {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(f) = files.get(i) else { return };
                    if let Err(e) = remove_file(f) {
                        log::info!("fastdelete: {} ({e})", f.display());
                    }
                    let n = done.fetch_add(1, Ordering::Relaxed);
                    if n % 128 == 0 {
                        report(f.file_name().map(|n| n.to_string_lossy().into_owned()));
                    }
                }
            });
        }
    });
    if tracker.cancel.load(Ordering::Relaxed) {
        return Ok(false);
    }
    // Empty folders have no file progress to replace the listing count.
    if files.is_empty() {
        report(links.first().or_else(|| dirs.last()).and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()));
    }
    for l in &links {
        if tracker.stopped() {
            return Ok(false);
        }
        if let Err(e) = remove_link_or_dir(l) {
            log::info!("fastdelete: link {} ({e})", l.display());
        }
        done.fetch_add(1, Ordering::Relaxed);
    }
    // deepest first: walk order puts parents before their children
    for d in dirs.iter().rev() {
        if tracker.stopped() {
            return Ok(false);
        }
        if let Err(e) = remove_link_or_dir(d) {
            log::info!("fastdelete: dir {} ({e})", d.display());
        }
        done.fetch_add(1, Ordering::Relaxed);
    }
    report(None);
    // whatever is still there goes to the shell (it shows what is wrong, offers elevation)
    let left: Vec<PathBuf> = paths.iter().filter(|p| std::fs::symlink_metadata(exact(p)).is_ok() && !to_shell.contains(p)).cloned().collect();
    to_shell.extend(left);
    let mut ok = true;
    if !shell_fallback {
        return Ok(to_shell.is_empty());
    }
    #[cfg(test)]
    if !to_shell.is_empty() {
        panic!("would hand to the shell: {to_shell:?}");
    }
    if !to_shell.is_empty() {
        ok = crate::fileops::delete_tracked(&to_shell, true, tracker)?;
    }
    let mut parents: Vec<&Path> = paths.iter().filter_map(|p| p.parent()).collect();
    parents.dedup();
    for p in parents {
        crate::shell::notify_updated(p);
    }
    Ok(ok)
}

/// Thread count for deleting under `paths`: SSDs like many at once, spinning disks don't.
pub fn threads_for(paths: &[PathBuf]) -> usize {
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    match paths.first().and_then(|p| crate::drives::seek_penalty(p)) {
        Some(true) => 2,
        Some(false) => cores.clamp(2, 16),
        None => cores.clamp(2, 8),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    fn tracker() -> Arc<Tracker> {
        Arc::new(Tracker::new(Box::new(|_, _, _| {}), Arc::new(AtomicBool::new(false))))
    }

    #[test]
    fn deletes_tree_but_not_link_targets() {
        let base = std::env::temp_dir().join(format!("rf-fastdel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let victim = base.join("silinecek");
        let keep = base.join("korunacak");
        std::fs::create_dir_all(victim.join("a/b/c")).unwrap();
        std::fs::create_dir_all(&keep).unwrap();
        std::fs::write(keep.join("önemli.txt"), b"dokunma").unwrap();
        for i in 0..500 {
            std::fs::write(victim.join(format!("a/b/c/f{i}.txt")), b"x").unwrap();
        }
        let ro = victim.join("a/salt-okunur.txt");
        std::fs::write(&ro, b"ro").unwrap();
        let mut perm = std::fs::metadata(&ro).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&ro, perm).unwrap();
        // a junction inside the victim pointing at the folder we must keep (no admin needed)
        let j = victim.join("bağlantı");
        let st = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&j)
            .arg(&keep)
            .output()
            .unwrap();
        assert!(st.status.success(), "{}", String::from_utf8_lossy(&st.stderr));
        let lone = base.join("tek.txt");
        std::fs::write(&lone, b"1").unwrap();
        assert!(delete_permanent(&[victim.clone(), lone.clone()], tracker(), 8).unwrap());
        assert!(!victim.exists() && !lone.exists());
        assert_eq!(std::fs::read(keep.join("önemli.txt")).unwrap(), b"dokunma");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Shift+Delete of `Studio Inc.` deleted the folder `Studio Inc` beside it, with everything in it.
    #[test]
    fn a_name_with_a_dot_or_a_space_at_its_end_is_deleted_and_not_the_one_beside_it() {
        use crate::wide::twins::{Twins, content};
        Twins::each("delete", |t| {
            assert!(delete_permanent(&[t.picked.clone()], tracker(), 2).unwrap());
            assert_eq!(content(&t.picked), "");
        });
        // (inside a folder that is deleted whole nothing is left behind either)
        Twins::each("delete-in", |t| {
            let whole = t.dir.join("whole");
            std::fs::create_dir(&whole).unwrap();
            crate::fileops::rename_no_replace(&t.picked, &whole.join("Studio Inc.")).unwrap();
            assert!(delete_permanent(&[whole.clone()], tracker(), 2).unwrap());
            assert!(!whole.exists());
        });
    }

    #[test]
    fn a_cancel_ends_the_listing_and_nothing_is_deleted() {
        let base = std::env::temp_dir().join(format!("rf-fastdel-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("a/b")).unwrap();
        std::fs::write(base.join("a/b/f.txt"), b"x").unwrap();
        let t = tracker();
        t.cancel.store(true, Ordering::Relaxed);
        let (mut files, mut links, mut dirs) = (Vec::new(), Vec::new(), Vec::new());
        walk(&base, &mut files, &mut links, &mut dirs, &t, &mut |_| panic!("already cancelled")).unwrap();
        assert!(files.is_empty() && dirs.is_empty(), "no folder is read after the cancel");
        assert!(!delete_permanent(&[base.clone()], t, 2).unwrap());
        assert!(base.join("a/b/f.txt").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn cancelling_inside_a_flat_folder_stops_listing_before_the_second_file() {
        let root = std::env::temp_dir().join(format!("rf-fastdel-flat-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        for name in ["a", "b", "c"] {
            std::fs::write(root.join(name), b"keep").unwrap();
        }
        let t = tracker();
        let mut files = Vec::new();
        walk(&root, &mut files, &mut Vec::new(), &mut Vec::new(), &t, &mut |_| {
            t.cancel.store(true, Ordering::Relaxed);
        }).unwrap();
        assert_eq!(files.len(), 1);

        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let folder = root.file_name().unwrap().to_string_lossy().into_owned();
        let t = Tracker::new(Box::new(move |total, _, name| {
            if total == 0 && name.is_some_and(|n| n.ends_with(&folder) && n.split_whitespace().any(|s| s == "1")) {
                stop.store(true, Ordering::Relaxed);
            }
        }), cancel);
        assert!(!delete_without_shell(std::slice::from_ref(&root), Arc::new(t), 1).unwrap());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 3);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_paused_delete_waits_until_it_is_resumed_or_cancelled() {
        let base = std::env::temp_dir().join(format!("rf-fastdel-pause-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        // paused from the start: not even an empty folder goes
        let folders = base.join("folders");
        std::fs::create_dir_all(folders.join("a/b")).unwrap();
        let t = tracker();
        t.paused.store(true, Ordering::Relaxed);
        let (t2, p) = (t.clone(), folders.clone());
        let work = std::thread::spawn(move || delete_permanent(&[p], t2, 2));
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert!(folders.join("a/b").exists(), "nothing is deleted while paused");
        assert!(!work.is_finished());
        t.paused.store(false, Ordering::Relaxed);
        assert!(work.join().unwrap().unwrap());
        assert!(!folders.exists());

        // paused at the first removal report, after one file
        let files = base.join("files");
        std::fs::create_dir_all(&files).unwrap();
        for i in 0..200 {
            std::fs::write(files.join(format!("f{i}.txt")), b"x").unwrap();
        }
        let paused = Arc::new(AtomicBool::new(false));
        let pause = paused.clone();
        let mut t = Tracker::new(Box::new(move |total, _, _| {
            if total > 0 {
                pause.store(true, Ordering::Relaxed);
            }
        }), Arc::new(AtomicBool::new(false)));
        t.paused = paused;
        let t = Arc::new(t);
        let (t2, p) = (t.clone(), files.clone());
        let work = std::thread::spawn(move || delete_permanent(&[p], t2, 1));
        // (a slow machine may take a while to get to the first file)
        while !t.paused.load(Ordering::Relaxed) && !work.is_finished() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(std::fs::read_dir(&files).unwrap().count(), 199);
        t.cancel.store(true, Ordering::Relaxed);
        assert!(!work.join().unwrap().unwrap(), "cancel ends the wait");
        assert_eq!(std::fs::read_dir(&files).unwrap().count(), 199);
        let _ = std::fs::remove_dir_all(&base);
    }
}
