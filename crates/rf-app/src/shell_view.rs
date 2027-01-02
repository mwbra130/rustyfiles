//! Shell folders without a file-system path (an MTP phone, Phone Link's mobile devices):
//! copying items out and the notice for what a first, read-only version leaves out.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rf_win::shellfolder::ShellChild;

use crate::t;

/// A short message in the Status Center: what was asked for cannot be done in a shell folder.
pub fn read_only_notice(cx: &mut gpui::App) {
    crate::status_center::start(cx, t!("Bu klasör salt okunur").to_string(), |_| {
        Err(anyhow::anyhow!(t!("Telefon gibi cihazlardaki öğeler burada değiştirilemez; kopyalayıp başka bir klasöre yapıştırabilirsiniz.")))
    });
}

/// Ctrl+C on items of a shell folder: they are copied into a fresh temp folder with the shell's
/// copy engine (Status Center shows it), then those copies go on the clipboard. The clipboard is
/// emptied at once so a quick paste cannot paste what was there before, and what the user
/// copies meanwhile is left alone. Items that are real files go on the clipboard as they are.
///
/// `cut`: the copies go on the clipboard to be moved, and once a paste has moved them all away (within an hour, while nothing else
/// was copied) the items are deleted from the device: a move off a phone (issue 221: a cut was a copy and the files stayed there).
pub fn copy_items(cx: &mut gpui::App, items: Vec<ShellChild>, cut: bool) {
    if items.is_empty() {
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    rf_win::sta::run(move |owner| {
        if let Err(e) = rf_win::clipboard::clear(owner) {
            log::warn!("clipboard: {e:#}");
        }
        let _ = tx.send(rf_win::clipboard::sequence());
    });
    let names = items.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(", ");
    let title = format!("{} {}", t!("Cihazdan kopyalanıyor:"), names);
    let pending = crate::archive_view::Pending::begin();
    crate::status_center::start(cx, title, move |_| {
        // (held until the files are on the clipboard, or the copy gave up)
        let _pending = pending;
        let seq = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap_or(0);
        let real = copy_to_temp(&items)?;
        if real.is_empty() {
            return Ok(false);
        }
        if rf_win::clipboard::sequence() != seq {
            return Ok(true);
        }
        let kind = if cut { rf_win::fileops::Transfer::Move } else { rf_win::fileops::Transfer::Copy };
        let (tx, rx) = std::sync::mpsc::channel();
        let on_clip = real.clone();
        rf_win::sta::run_clipboard(move |owner| {
            let _ = tx.send(rf_win::clipboard::set_files(owner, &on_clip, kind).map(|()| {
                if kind == rf_win::fileops::Transfer::Copy {
                    crate::archive_view::mark_on_clipboard(&on_clip);
                }
                rf_win::clipboard::sequence()
            }));
        });
        let ours = rx.recv().map_err(|_| anyhow::anyhow!("clipboard"))??;
        if cut {
            // only the device's items (real files were put on the clipboard as they are, and a paste moves those itself)
            let originals: Vec<PathBuf> = items.iter().filter(|c| c.fs_path.is_none()).map(|c| PathBuf::from(&c.parsing)).collect();
            let copies: Vec<PathBuf> = real.into_iter().filter(|p| !items.iter().any(|c| c.fs_path.as_ref() == Some(p))).collect();
            if !originals.is_empty() {
                std::thread::spawn(move || {
                    delete_once_moved(copies, ours, move || {
                        rf_win::shell::ensure_com();
                        rf_win::fileops::delete(&originals, true).map(|_| ())
                    })
                });
            }
        }
        Ok(true)
    });
}

impl crate::folder_view::FolderView {
    /// Right-click in a shell folder (a phone, Libraries…): the shell's own menu for the selected
    /// items, found by their parsing names (they have no path), or for the folder's background.
    /// The shell carries out what is chosen (copy, delete on the device, properties…); the
    /// listing is read again afterwards.
    pub fn show_shell_folder_menu(&mut self, background: bool, cx: &mut gpui::Context<Self>) {
        let rf_core::history::Location::Shell { parsing, .. } = self.location().clone() else { return };
        let mut sel: Vec<u32> = self.selected.iter().copied().collect();
        sel.sort_unstable();
        let items: Vec<PathBuf> = if background { Vec::new() } else { sel.iter().filter_map(|&i| self.shell_items.get(i as usize)).map(|c| PathBuf::from(&c.parsing)).collect() };
        let hidden = crate::ctx_menu::native_hidden_filter(
            &cx.global::<crate::settings::Settings>().menu, &items, std::path::Path::new(&parsing),
        );
        let (tx, rx) = futures::channel::oneshot::channel();
        rf_win::sta::run(move |owner| {
            let mut pt = windows::Win32::Foundation::POINT::default();
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt);
            }
            let r = match items.as_slice() {
                [] => rf_win::ctxmenu::show_for_background(owner, std::path::Path::new(&parsing), (pt.x, pt.y), false, &[], hidden.as_deref()),
                [one] => rf_win::ctxmenu::show_for_one(owner, one, (pt.x, pt.y), false, &[], hidden.as_deref()),
                many => rf_win::ctxmenu::show_for_items(owner, many, (pt.x, pt.y), false, &[], hidden.as_deref()),
            };
            let _ = tx.send(r.map_err(|e| format!("{e:#}")));
        });
        cx.spawn(async move |this, cx| {
            match rx.await {
                Ok(Ok(rf_win::ctxmenu::MenuOutcome::Dismissed)) | Err(_) => {}
                Ok(Ok(_)) => {
                    // the device may have changed (a deletion, a new folder): list it again
                    let _ = this.update(cx, |v, cx| v.refresh(cx));
                }
                Ok(Err(e)) => log::info!("shell folder menu: {e}"),
            }
        })
        .detach();
    }
}

/// Ctrl+C / Ctrl+X on items of an FTP server, (address, is a folder): as a phone's, they are downloaded into a fresh temp folder
/// (by the server's own transfer, Windows' FTP folder cannot be asked for that through its engine) and those copies go on the
/// clipboard; a cut deletes them from the server once a paste has moved the copies away (issue 223: the clipboard got the `ftp://`
/// addresses, which no paste can use).
pub fn copy_ftp(cx: &mut gpui::App, items: Vec<(String, bool)>, cut: bool) {
    if items.is_empty() {
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    rf_win::sta::run(move |owner| {
        if let Err(e) = rf_win::clipboard::clear(owner) {
            log::warn!("clipboard: {e:#}");
        }
        let _ = tx.send(rf_win::clipboard::sequence());
    });
    let names = items.iter().map(|(u, _)| u.rsplit('/').next().unwrap_or_default()).collect::<Vec<_>>().join(", ");
    let title = format!("{} {}", t!("Cihazdan kopyalanıyor:"), names);
    let pending = crate::archive_view::Pending::begin();
    crate::status_center::start(cx, title, move |_| {
        // (held until the files are on the clipboard, or the copy gave up)
        let _pending = pending;
        let seq = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap_or(0);
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let dest = crate::archive_view::temp_root().join(format!("ftp-{stamp:x}"));
        std::fs::create_dir_all(&dest)?;
        // What did not come down stays where it is: a cut deletes on the server only the items that arrived whole (#1716: a folder
        // holding `File.txt` and `file.txt`, or a name Windows cannot use, was deleted though part of it never arrived).
        let mut real = Vec::new();
        let mut fetched = Vec::new();
        let mut whole = Vec::new();
        let mut not_here: Vec<String> = Vec::new();
        // An SFTP cut can be pasted on its own server before its items are all down: the paste moves them there at once and this
        // download stops (`take_pending_server_cut`; #1716: a large folder cut to be moved on the server came down whole first).
        let moved = Arc::new(AtomicBool::new(false));
        if cut && seq != 0 && items.iter().all(|(u, _)| rf_win::sftp::is_sftp(Path::new(u))) {
            let urls = items.iter().map(|(u, _)| u.clone()).collect();
            pending_cuts().lock().unwrap().push(PendingCut { urls, seq, moved: moved.clone() });
        }
        let stop = || moved.load(Ordering::SeqCst);
        let mut failed = None;
        for (url, is_dir) in &items {
            match rf_win::remote::download_checked(url, *is_dir, &dest, &stop) {
                Ok(f) => {
                    if f.left_out.is_empty() {
                        whole.push((url.clone(), *is_dir, f.seen));
                    }
                    not_here.extend(f.left_out);
                    fetched.push(url.clone());
                    real.push(f.path);
                }
                Err(e) if matches!(e.kind(), std::io::ErrorKind::InvalidInput | std::io::ErrorKind::AlreadyExists) => not_here.push(e.to_string()),
                Err(e) => {
                    failed = Some(e);
                    break;
                }
            }
        }
        pending_cuts().lock().unwrap().retain(|c| !Arc::ptr_eq(&c.moved, &moved));
        if stop() {
            // (moved on the server by a paste: what came down is not needed)
            let _ = std::fs::remove_dir_all(&dest);
            return Ok(true);
        }
        if let Some(e) = failed {
            return Err(e.into());
        }
        let left = (!not_here.is_empty()).then(|| {
            let what = if cut { t!("Not copied, left on the server:") } else { t!("Not copied:") };
            anyhow::anyhow!("{what} {}", not_here.join(", "))
        });
        if real.is_empty() {
            return Err(left.unwrap_or_else(|| anyhow::anyhow!("clipboard")));
        }
        // (a program they are pasted into may open them where they are, and save there)
        crate::archive_view::note_as_made(&dest);
        if rf_win::clipboard::sequence() != seq {
            return Ok(true);
        }
        let kind = if cut { rf_win::fileops::Transfer::Move } else { rf_win::fileops::Transfer::Copy };
        let (tx, rx) = std::sync::mpsc::channel();
        let on_clip = real.clone();
        rf_win::sta::run_clipboard(move |owner| {
            let _ = tx.send(rf_win::clipboard::set_files(owner, &on_clip, kind).map(|()| {
                if kind == rf_win::fileops::Transfer::Copy {
                    crate::archive_view::mark_on_clipboard(&on_clip);
                }
                rf_win::clipboard::sequence()
            }));
        });
        let ours = rx.recv().map_err(|_| anyhow::anyhow!("clipboard"))??;
        if cut {
            // (an SFTP cut pasted on the same server is moved there instead, `take_server_cut`: then nothing is deleted here)
            // (a move on the server takes each item whole, so all that was fetched may go; the copies on this PC may lack a part)
            if fetched.iter().all(|u| rf_win::sftp::is_sftp(Path::new(u))) {
                server_cuts().lock().unwrap().push(ServerCut { copies: real.clone(), urls: fetched, moved: moved.clone() });
            }
            std::thread::spawn(move || {
                let copies = real.clone();
                let flag = moved.clone();
                delete_once_moved(real, ours, move || {
                    if flag.load(Ordering::SeqCst) {
                        return Ok(());
                    }
                    // (only what came down goes: the paste can be an hour after the cut, and a file somebody put into the folder
                    // meanwhile was deleted without ever having been copied)
                    let mut stayed = Vec::new();
                    for (url, is_dir, seen) in &whole {
                        stayed.extend(rf_win::remote::delete_seen(url, *is_dir, seen)?);
                    }
                    anyhow::ensure!(stayed.is_empty(), "{} {}", t!("Not copied, left on the server:"), stayed.join(", "));
                    Ok(())
                });
                server_cuts().lock().unwrap().retain(|c| c.copies != copies);
            });
        }
        // (the rest is on the clipboard; the status line names what is not)
        left.map_or(Ok(true), Err)
    });
}

/// An SFTP cut whose items are still coming down: the addresses, the clipboard's sequence number once the cut emptied it (anything
/// copied since changes it, and the cut is not what a paste pastes any more), and whether a paste moved the items on the server.
struct PendingCut {
    urls: Vec<String>,
    seq: u32,
    moved: Arc<AtomicBool>,
}

fn pending_cuts() -> &'static Mutex<Vec<PendingCut>> {
    static CUTS: OnceLock<Mutex<Vec<PendingCut>>> = OnceLock::new();
    CUTS.get_or_init(Default::default)
}

/// A paste into the SFTP folder `dir_url` while the last thing cut, on that same server, is still coming down: the items' addresses,
/// and the cut is taken (its download stops and leaves nothing on the clipboard). The paste moves the items on the server.
pub fn take_pending_server_cut(dir_url: &str) -> Option<Vec<String>> {
    let now = rf_win::clipboard::sequence();
    let mut cuts = pending_cuts().lock().unwrap();
    let i = cuts.iter().position(|c| c.seq == now && !c.moved.load(Ordering::SeqCst) && c.urls.iter().all(|u| rf_win::sftp::same_server(u, dir_url)))?;
    let cut = cuts.remove(i);
    cut.moved.store(true, Ordering::SeqCst);
    Some(cut.urls)
}

/// An SFTP cut waiting for its paste: the temp `copies` on the clipboard, the items' addresses, and whether a paste on the same
/// server moved the items there itself (then the originals are not deleted).
struct ServerCut {
    copies: Vec<PathBuf>,
    urls: Vec<String>,
    moved: Arc<AtomicBool>,
}

fn server_cuts() -> &'static Mutex<Vec<ServerCut>> {
    static CUTS: OnceLock<Mutex<Vec<ServerCut>>> = OnceLock::new();
    CUTS.get_or_init(Default::default)
}

/// A paste of `pasted` (the clipboard's files) into the SFTP folder `dir_url`: when they are the copies of a cut made on that same
/// server, the items' addresses, and the cut is taken: from now on its originals are not deleted by the copies going away. The
/// paste then moves the items on the server (`rf_win::sftp::move_into`) and removes the copies.
pub fn take_server_cut(pasted: &[PathBuf], dir_url: &str) -> Option<Vec<String>> {
    let cuts = server_cuts().lock().unwrap();
    let cut = cuts.iter().find(|c| {
        c.copies.len() == pasted.len()
            && c.copies.iter().all(|p| pasted.contains(p))
            && c.urls.iter().all(|u| rf_win::sftp::same_server(u, dir_url))
            && !c.moved.load(Ordering::SeqCst)
    })?;
    cut.moved.store(true, Ordering::SeqCst);
    Some(cut.urls.clone())
}

/// Waits (up to an hour) for a paste to move the temp `copies` of a cut away, then deletes the originals (`delete_originals`). Gives up
/// when something that is no files was copied while the copies are still there.
///
/// Copies that are gone were not always pasted: a clean of the temp folder takes them too, and the originals were then deleted with
/// no copy left (issue 5263). So a mark is put beside them: a paste takes the copies and leaves the mark, a clean takes both.
/// Without the mark the originals stay.
fn delete_once_moved(copies: Vec<PathBuf>, ours: u32, delete_originals: impl FnOnce() -> anyhow::Result<()>) {
    let Some(mark) = copies.first().and_then(|p| p.parent()).map(|d| d.join(crate::archive_view::CUT_WAITS)) else { return };
    if let Err(e) = std::fs::OpenOptions::new().write(true).create_new(true).open(&mark) {
        log::warn!("move: the originals stay, the copies could not be marked: {e}");
        return;
    }
    wait_for_paste(&copies, ours, &mark, delete_originals);
    let _ = std::fs::remove_file(&mark);
}

/// The disk says there is nothing at `p`. An item that cannot be asked about (access refused, a drive that does not answer) is not
/// gone: taken for pasted, it had its original deleted.
fn is_gone(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

fn wait_for_paste(copies: &[PathBuf], ours: u32, mark: &Path, delete_originals: impl FnOnce() -> anyhow::Result<()>) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(3600);
    while std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_secs(2));
        if copies.iter().all(|p| is_gone(p)) {
            // (a clean still under way may not have come to the mark yet)
            std::thread::sleep(std::time::Duration::from_secs(1));
            if std::fs::symlink_metadata(mark).is_err() {
                log::warn!("move: the originals stay, the copies were cleaned up and not pasted");
                return;
            }
            if let Err(e) = delete_originals() {
                log::warn!("move: deleting the originals: {e:#}");
            }
            return;
        }
        let seq = rf_win::clipboard::sequence();
        if seq != ours && copies.iter().all(|p| p.exists()) && !rf_win::clipboard::has_files() {
            return;
        }
    }
}

/// Real files for the items: file-system items as they are, the others copied (blocking) into
/// a new folder under the temp root that `archive_view::clean_temp` clears after two days.
fn copy_to_temp(items: &[ShellChild]) -> anyhow::Result<Vec<PathBuf>> {
    let mut out: Vec<PathBuf> = items.iter().filter_map(|c| c.fs_path.clone()).collect();
    let virtual_items: Vec<String> = items.iter().filter(|c| c.fs_path.is_none()).map(|c| c.parsing.clone()).collect();
    if virtual_items.is_empty() {
        return Ok(out);
    }
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let dest = crate::archive_view::temp_root().join(format!("cihaz-{stamp:x}"));
    // earlier copies that are due go first: with the program running for days nothing else cleaned them (issue 8383)
    crate::archive_view::clean_temp();
    std::fs::create_dir_all(&dest)?;
    if !rf_win::shellfolder::copy_out(&virtual_items, &dest)? {
        return Ok(Vec::new());
    }
    // what arrived: the shell names the copies, so the folder is read rather than guessed at
    for e in std::fs::read_dir(&dest)? {
        out.push(e?.path());
    }
    crate::archive_view::note_as_made(&dest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A paste on the server where items were cut, while they still come down, takes the cut once; on another server, or after
    /// something else was copied, it does not (#1716).
    #[test]
    fn a_cut_still_coming_down_is_moved_by_a_paste_on_its_own_server_only() {
        let now = rf_win::clipboard::sequence();
        let moved = Arc::new(AtomicBool::new(false));
        let stale = Arc::new(AtomicBool::new(false));
        let urls = vec!["sftp://me@pending-test/a/big".to_string()];
        pending_cuts().lock().unwrap().push(PendingCut { urls: vec!["sftp://me@stale-test/x".into()], seq: now.wrapping_add(1), moved: stale.clone() });
        pending_cuts().lock().unwrap().push(PendingCut { urls: urls.clone(), seq: now, moved: moved.clone() });
        assert_eq!(take_pending_server_cut("sftp://me@stale-test/y"), None, "something was copied since that cut");
        assert_eq!(take_pending_server_cut("sftp://me@other-test/b"), None, "another server");
        assert!(!moved.load(Ordering::SeqCst));
        assert_eq!(take_pending_server_cut("sftp://me@pending-test/b"), Some(urls), "its own server");
        assert!(moved.load(Ordering::SeqCst), "the download is told to stop");
        assert_eq!(take_pending_server_cut("sftp://me@pending-test/b"), None, "taken once");
        pending_cuts().lock().unwrap().retain(|c| !Arc::ptr_eq(&c.moved, &stale));
        assert!(!stale.load(Ordering::SeqCst));
    }

    /// Issue 5263: the originals of a cut go when its copies were pasted, not when the temp folder was cleaned.
    #[test]
    fn only_a_paste_deletes_the_originals_of_a_cut() {
        let base = std::env::temp_dir().join(format!("rf-shellview-cut-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        // the copies are gone before the first look at them, so what other tests put on the clipboard does not matter
        let originals_deleted = |name: &str, take: &dyn Fn(&Path)| {
            let dir = base.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            let copies = vec![dir.join("one.bin"), dir.join("two.bin")];
            for c in &copies {
                std::fs::write(c, b"x").unwrap();
            }
            let deleted = AtomicBool::new(false);
            std::thread::scope(|s| {
                s.spawn(|| {
                    delete_once_moved(copies.clone(), 0, || {
                        deleted.store(true, Ordering::SeqCst);
                        Ok(())
                    })
                });
                while !dir.join(crate::archive_view::CUT_WAITS).exists() {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                take(&dir);
            });
            assert!(!dir.join(crate::archive_view::CUT_WAITS).exists(), "{name}: the mark goes with the wait");
            deleted.load(Ordering::SeqCst)
        };
        let paste = |dir: &Path| {
            for n in ["one.bin", "two.bin"] {
                std::fs::rename(dir.join(n), base.join(n)).unwrap();
            }
        };
        assert!(originals_deleted("pasted", &paste));
        assert!(!originals_deleted("folder cleaned", &|dir| std::fs::remove_dir_all(dir).unwrap()));
        // (some cleaners take the files and leave the folders)
        assert!(!originals_deleted("files cleaned", &|dir| {
            for e in std::fs::read_dir(dir).unwrap() {
                std::fs::remove_file(e.unwrap().path()).unwrap();
            }
        }));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Items inside a `.zip` have no file-system path, like a phone's: `copy_to_temp` pulls them
    /// out into a temp folder and returns real files; items with a path pass through.
    #[test]
    fn items_without_a_path_become_real_files() {
        if rf_win::engine_guard::not_run_without_shell("items_without_a_path_become_real_files") {
            return;
        }
        let dir = std::env::temp_dir().join(format!("rf-shellview-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("note.txt");
        std::fs::write(&src, b"abc").unwrap();
        let zip = dir.join("t.zip");
        let ok = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &format!("Compress-Archive -Path '{}' -DestinationPath '{}'", src.display(), zip.display())])
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let mut kids = Vec::new();
        rf_win::shellfolder::list(&zip.to_string_lossy(), &|| false, &mut |b| kids.extend(b)).unwrap();
        let on_disk = ShellChild { name: "x".into(), parsing: src.to_string_lossy().into(), is_folder: false, fs_path: Some(src.clone()), size: None, modified_ms: None, created_ms: None };
        kids.push(on_disk);
        let real = copy_to_temp(&kids).unwrap();
        assert_eq!(real.len(), 2, "{real:?}");
        assert!(real.iter().all(|p| p.is_file()), "{real:?}");
        assert!(real.contains(&src));
        let copy = real.iter().find(|p| **p != src).unwrap();
        assert_eq!(std::fs::read(copy).unwrap(), b"abc");
        let _ = std::fs::remove_dir_all(copy.parent().unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
