//! The one switch for the jobs that need administrator rights (Settings › Advanced, off by default). On: Windows asks once and the
//! helper (`rf_elevate`) is set up; the features that need the rights ask the helper from then on, without a prompt. Off: everything
//! is removed and rustyfiles never asks for the rights. Design and the reasons: notes/design/2026-12-05-yonetici-anahtari.md.
//!
//! The switch shows what is true (the helper's task is there), not a setting: a task removed from outside reads as off.

use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{App, AppContext, SharedString};
use parking_lot::Mutex;

use crate::t;

/// Whether the switch is shown in Settings: not before a feature uses the helper (an on switch that unlocks nothing would only
/// ask for administrator rights for nothing). Debug builds show it all the same, for trying the set-up itself. True since Disk usage
/// reads a hard disk's file table through the helper (#1155).
pub const OFFERED: bool = true;

/// Whether the helper's task is there for this user.
pub static ON: AtomicBool = AtomicBool::new(false);

/// Disk usage walked a hard disk whose file table the helper would have read, the switch being off: the tips' strip offers the
/// switch once (`suggest::Tip::Admin`).
pub static WOULD_HELP: AtomicBool = AtomicBool::new(false);

/// What the last turn of the switch came to, shown under it until the app is closed.
static NOTE: Mutex<Option<SharedString>> = Mutex::new(None);

/// While Windows' prompt is open or the helper is being set up (the switch is not turned again meanwhile).
static BUSY: AtomicBool = AtomicBool::new(false);

/// The helper set up for this user is older than this build's: the window's notice strip asks to update it (`notices`).
///
/// WHY: the helper is a copy in Program Files that a scheduled task runs; an update of rustyfiles does not touch it. A helper with a
/// fault fixed in a newer build (version 4: a shortcut's command changed without asking, a file table sent whole to any program of
/// the user, reported privately) stays registered and answers any program of the user until it is set up again, which takes
/// Windows' prompt. So the app asks, once per start, and says so until it is done or the switch is turned off.
pub static OUTDATED: AtomicBool = AtomicBool::new(false);

/// Asks the helper its version when the switch is on (blocking: it starts the helper's task; not on the interface's thread).
pub fn check_version() {
    refresh_state();
    if !ON.load(Ordering::Relaxed) {
        OUTDATED.store(false, Ordering::Relaxed);
        return;
    }
    match rf_elevate::win::call(&rf_elevate::Request::Version).map(|a| rf_elevate::parse_version_answer(&a)) {
        Ok(Some((v, _))) if v < rf_elevate::HELPER_VERSION => {
            log::warn!("admin helper: version {v} is set up, this build needs {}; the window asks to update it", rf_elevate::HELPER_VERSION);
            OUTDATED.store(true, Ordering::Relaxed);
        }
        // (a helper too old to answer a version at all is older still)
        Ok(None) => OUTDATED.store(true, Ordering::Relaxed),
        Ok(Some(_)) => OUTDATED.store(false, Ordering::Relaxed),
        Err(e) => log::info!("admin helper: no answer to the version question ({e:?})"),
    }
}

/// Reads whether the switch is on (off the interface's thread: it asks the task service).
pub fn refresh_state() {
    let on = rf_elevate::win::user_sid().is_some_and(|sid| rf_elevate::win::task_exists(&sid));
    ON.store(on, Ordering::Relaxed);
}

pub fn note() -> Option<SharedString> {
    NOTE.lock().clone()
}

pub fn busy() -> bool {
    BUSY.load(Ordering::Relaxed)
}

/// The outcome of a turn of the switch, as words for the note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Ready,
    Limited,
    Declined,
    Missing,
    Failed,
    Unreached,
    Removed,
}

fn words(o: Outcome) -> SharedString {
    match o {
        Outcome::Ready => t!("Hazır: yardımcı yönetici izniyle çalışıyor."),
        Outcome::Limited => t!("Bu hesap yönetici değil: yardımcı kuruldu ama yönetici izni olmadan çalışıyor."),
        Outcome::Declined => t!("Windows izin vermedi; hiçbir şey değişmedi."),
        Outcome::Missing => t!("Yardımcı program uygulamanın yanında bulunamadı."),
        Outcome::Failed => t!("Yardımcı kurulamadı ya da kaldırılamadı."),
        Outcome::Unreached => t!("Yardımcı kuruldu ama ona ulaşılamadı."),
        Outcome::Removed => t!("Kapatıldı; yardımcı ve görevi kaldırıldı."),
    }
    .into()
}

/// The blocking part of a turn: Windows' prompt, the helper's set-up or removal, then a question to the helper.
fn turn(on: bool) -> Outcome {
    let Some(sid) = rf_elevate::win::user_sid() else { return Outcome::Failed };
    let Some(helper) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join(rf_elevate::EXE_NAME))).filter(|p| p.is_file())
    else {
        return Outcome::Missing;
    };
    let args = format!("{} --user {sid}", if on { "install" } else { "uninstall" });
    match rf_elevate::win::run_elevated(&helper, &args) {
        rf_elevate::win::PromptResult::Declined => return Outcome::Declined,
        rf_elevate::win::PromptResult::NotStarted => return Outcome::Missing,
        rf_elevate::win::PromptResult::Ran(code) if code != rf_elevate::exit::OK => {
            log::warn!("admin helper: {} ended with {code}", if on { "install" } else { "uninstall" });
            return Outcome::Failed;
        }
        rf_elevate::win::PromptResult::Ran(_) => {}
    }
    if !on {
        return Outcome::Removed;
    }
    match rf_elevate::win::call(&rf_elevate::Request::Version).map(|a| rf_elevate::parse_version_answer(&a)) {
        Ok(Some((_, true))) => Outcome::Ready,
        Ok(Some((_, false))) => Outcome::Limited,
        Ok(None) | Err(_) => {
            log::warn!("admin helper: set up, but no answer");
            Outcome::Unreached
        }
    }
}

/// The biggest record number taken from the helper's answer: a table of this many records is some 2.4 GB in memory already (a C: drive
/// has about five million). A larger number is a damaged answer, not a volume.
const MAX_RECORD: u32 = 100_000_000;

/// Disk usage's first try (#1155): the folder's tree from the volume's file table, asked of the helper. `None` whenever it is not
/// to be used or does not work, and the caller walks the folders as it always did: the switch is off, the folder is not on a fixed
/// local NTFS drive on a spinning disk (an SSD walks faster than the table is read), no task, an old helper that does not know the
/// request, a wrong or slow or cut answer, a cancel. Blocks: runs on the scan's own thread.
///
/// Only the drive letter goes to the helper; it answers names, sizes and folders of that volume, and the tree is cut from it here.
pub fn fast_tree(root: &std::path::Path, cancel: &AtomicBool, progress: &rf_win::diskusage::Progress) -> Option<rf_win::diskusage::DiskTree> {
    use rf_win::mft::{Name, Record, Table};
    if !ON.load(Ordering::Relaxed) {
        // (on the scan's thread: the same question the walk would have asked the helper first)
        if rf_win::diskusage::mft_volume(root).is_some() {
            WOULD_HELP.store(true, Ordering::Relaxed);
        }
        return None;
    }
    let letter = rf_win::diskusage::mft_volume(root)?;
    let started = std::time::Instant::now();
    let mut table = Table::default();
    let answer = rf_elevate::win::call_mft(
        letter,
        cancel,
        |l| {
            if l.record > MAX_RECORD {
                return;
            }
            table.add(Record {
                number: l.record as u64,
                dir: l.dir,
                names: vec![Name { parent: l.parent as u64, name: l.name.to_string() }],
                size: l.size,
                alloc: l.alloc,
                has_size: !l.dir,
                attrs: if l.dir { 0x10 } else { 0x20 },
                ..Default::default()
            });
        },
        |n| progress.entries.store(n, Ordering::Relaxed),
    );
    if let Err(e) = answer {
        // (a helper that does not know the request answers a text line: BadMagic. Quiet, it is the expected old-helper case.)
        log::info!("disk usage: the file table of {letter}: was not used ({e:?}), walking");
        return None;
    }
    let read = started.elapsed();
    progress.entries.store(0, Ordering::Relaxed);
    let tree = rf_win::diskusage::DiskTree::from_mft(root, &table, cancel, progress);
    log::info!("disk usage: {letter}: from the file table, {} entries, helper {read:?}, tree {:?}", table.links.len(), started.elapsed());
    tree
}

/// Saves an all-users `.lnk` shortcut through the administrator helper when the switch is on.
/// Asked only when `ON` is true; returns a user-facing error message when declined, off, or failed.
pub fn save_shortcut(path: &std::path::Path, d: &rf_win::shortcut::Details) -> Result<(), String> {
    if !ON.load(Ordering::Relaxed) {
        return Err(t!("Bu kısayolu değiştirmek yönetici izni ister").to_string());
    }
    let req = rf_elevate::Request::Shortcut(rf_elevate::ShortcutSave {
        path: path.to_string_lossy().into_owned(),
        details: rf_elevate::ShortcutDetails {
            target: d.target.clone(),
            args: d.args.clone(),
            working_dir: d.working_dir.clone(),
            comment: d.comment.clone(),
            show: d.show,
            hotkey: d.hotkey,
            icon: d.icon.clone(),
            icon_index: d.icon_index,
            run_as_admin: d.run_as_admin,
        },
    });
    match rf_elevate::win::call(&req) {
        Ok(ans) if ans == "ok" => {
            // (the folder that holds it: `notify_updated` tells a folder's contents changed)
            if let Some(dir) = path.parent() {
                rf_win::shell::notify_updated(dir);
            }
            Ok(())
        }
        Ok(ans) if ans.starts_with("err ") => {
            log::warn!("admin helper: shortcut save failed: {ans}");
            Err(t!("Bu kısayolu değiştirmek yönetici izni ister").to_string())
        }
        Ok(other) => {
            log::warn!("admin helper: shortcut save unexpected answer: {other}");
            Err(t!("Bu kısayolu değiştirmek yönetici izni ister").to_string())
        }
        Err(e) => {
            log::warn!("admin helper: shortcut save call failed: {e:?}");
            Err(t!("Bu kısayolu değiştirmek yönetici izni ister").to_string())
        }
    }
}

/// How a delete of Public Desktop items through the helper ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharedDelete {
    Done,
    /// The user said no in the helper's own question.
    Declined,
    /// The helper refused the items or left some.
    Failed,
    /// No helper to ask (the switch is off, the helper is older than version 6, or it did not answer): the caller asks Windows instead.
    Unavailable,
}

/// Deletes items of the Public Desktop through the helper when the switch is on: the helper asks the user itself (any program of the
/// user can reach it, so the yes is never the caller's to give) and Windows asks nothing. Blocking: not on the interface's thread.
pub fn delete_shared(paths: &[std::path::PathBuf]) -> SharedDelete {
    if !ON.load(Ordering::Relaxed) {
        return SharedDelete::Unavailable;
    }
    let req = rf_elevate::Request::DeleteShared(paths.iter().map(|p| p.to_string_lossy().into_owned()).collect());
    match rf_elevate::win::call(&req) {
        Ok(ans) if ans == "ok" => SharedDelete::Done,
        Ok(ans) if ans == "declined" => SharedDelete::Declined,
        // (a helper older than version 6 does not know the request)
        Ok(ans) if ans == "refused" => SharedDelete::Unavailable,
        Ok(ans) => {
            log::warn!("admin helper: shared delete answered {ans}");
            SharedDelete::Failed
        }
        Err(e) => {
            log::info!("admin helper: no answer to a shared delete ({e:?})");
            SharedDelete::Unavailable
        }
    }
}

/// Whether the demo hook is on (`RUSTYFILES_EJECT_FAKE=1`): a made-up removable `Z:` drive stands in for a USB drive, so the
/// force-stop and reconnect paths can be tried without real hardware. One place for the switch, so every caller agrees.
pub(crate) fn eject_fake() -> bool {
    std::env::var_os("RUSTYFILES_EJECT_FAKE").is_some()
}

/// Force-stops the USB device behind drive `letter` through the administrator helper (#3065): the helper asks the user, then disables the disk's
/// USB parent node, only after checking that its id starts with `USB\`. Returns that parent's device id, which
/// [`usb_resume`] later enables again. Blocking: not on the interface's thread.
pub fn usb_stop(letter: char) -> Result<String, String> {
    if eject_fake() {
        std::thread::sleep(std::time::Duration::from_millis(200));
        return Ok("USB\\VID_FAKE\\RF3020".to_string());
    }
    if !ON.load(Ordering::Relaxed) {
        return Err(t!("Zorla durdurmak için yönetici yardımcısı gerekli: Ayarlar → Gelişmiş").to_string());
    }
    let req = rf_elevate::Request::UsbStop(letter.to_ascii_uppercase());
    match rf_elevate::win::call(&req) {
        Ok(ans) => match ans.strip_prefix("ok ") {
            Some(id) if !id.is_empty() => Ok(id.to_string()),
            // (the user said no to the helper's own question: nothing failed, nothing to tell; an empty error is not shown)
            _ if ans == "declined" => Err(String::new()),
            _ => {
                log::warn!("admin helper: usb stop failed: {ans}");
                Err(t!("Aygıt zorla durdurulamadı").to_string())
            }
        },
        Err(e) => {
            log::warn!("admin helper: usb stop call failed: {e:?}");
            Err(t!("Aygıt zorla durdurulamadı").to_string())
        }
    }
}

/// Enables again the USB device node with `device_id` (as returned by [`usb_stop`]) through the administrator helper. Blocking:
/// not on the interface's thread.
pub fn usb_resume(device_id: &str) -> Result<(), String> {
    if eject_fake() {
        std::thread::sleep(std::time::Duration::from_millis(200));
        return Ok(());
    }
    if !ON.load(Ordering::Relaxed) {
        return Err(t!("Zorla durdurmak için yönetici yardımcısı gerekli: Ayarlar → Gelişmiş").to_string());
    }
    let req = rf_elevate::Request::UsbResume(device_id.to_string());
    match rf_elevate::win::call(&req) {
        Ok(ans) if ans == "ok" => Ok(()),
        Ok(ans) if ans == "declined" => Err(String::new()),
        Ok(ans) => {
            log::warn!("admin helper: usb resume failed: {ans}");
            Err(t!("Aygıt yeniden bağlanamadı").to_string())
        }
        Err(e) => {
            log::warn!("admin helper: usb resume call failed: {e:?}");
            Err(t!("Aygıt yeniden bağlanamadı").to_string())
        }
    }
}

/// Turns the switch: `on` is what the user asked for.
pub fn toggle(on: bool, cx: &mut App) {
    if BUSY.swap(true, Ordering::Relaxed) {
        return;
    }
    let work = cx.background_spawn(async move {
        let o = turn(on);
        refresh_state();
        o
    });
    cx.spawn(async move |cx| {
        let o = work.await;
        // set up again (or removed): whatever was old is gone; a prompt that was declined leaves it for the next start to ask again
        if matches!(o, Outcome::Ready | Outcome::Limited | Outcome::Removed) {
            OUTDATED.store(false, Ordering::Relaxed);
        }
        *NOTE.lock() = Some(words(o));
        BUSY.store(false, Ordering::Relaxed);
        cx.update(|cx| cx.refresh_windows());
    })
    .detach();
}
