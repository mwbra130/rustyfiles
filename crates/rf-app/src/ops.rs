//! File operations, clipboard, inline rename and the native context menu for a FolderView.
//! Everything that can block runs on worker threads or the shell STA thread.

#[cfg(target_os = "linux")]
use crate::gpui_platform_windows;
use crate::t;
use std::path::{Path, PathBuf};

use futures::channel::oneshot;
use rf_ui::input::{InputEvent, InputState};
use gpui::*;
use rf_win::ctxmenu::MenuOutcome;
use rf_win::fileops::{self, Transfer};
use rf_win::wide::exact;
#[cfg(windows)]
use windows::Win32::Foundation::POINT;
#[cfg(windows)]
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

use crate::folder_view::{FolderView, RenameInput};
use rf_win::ctxmenu::{ExtraItem, MENU_NEW_FOLDER, MENU_NEW_TEXT};

#[cfg(windows)]
use crate::hyperdrive::transfer::edit::{self, Edit};

#[cfg(windows)]
fn cloud_edit(
    view: WeakEntity<FolderView>, (generation, folder): (u64, rf_core::hyperdrive::CloudPath), edit: Edit, cx: &mut App,
) {
    use crate::status_center;
    let address = folder.address();
    let mut folders = std::collections::HashSet::from([address.clone()]);
    let mut listed = Vec::new();
    let title = match &edit {
        Edit::Create { base, .. } => format!("{base} — {}", folder.name()),
        Edit::Rename { old, new, dir } => {
            if *dir {
                folders.extend(folder.child(old).map(|p| p.address()));
                folders.extend(folder.child(new).map(|p| p.address()));
            }
            format!("{} — {old} → {new}", t!("Yeniden adlandır"))
        }
        Edit::Delete(items) => {
            for (name, dir) in items {
                if let Some(p) = folder.child(name) {
                    if *dir { folders.insert(p.address()); }
                    listed.push(p.address());
                }
            }
            let what = if items.len() == 1 { items[0].0.clone() } else { crate::i18n::items(items.len()) };
            format!("{} — {what}", t!("Siliniyor"))
        }
    };
    let title = format!("hyperdrive · {title}");
    let rename = matches!(&edit, Edit::Create { .. }) && crate::settings::starts_rename_after_create(cx.global::<crate::settings::Settings>());
    let (tx, rx) = std::sync::mpsc::channel();
    let id = status_center::start_with_id(cx, title, move |tracker| {
        let mut selected = None;
        let result = edit::run(generation, folder, edit, &tracker, &mut selected);
        if let Some(name) = selected { let _ = tx.send(name); }
        result
    }, Some(Box::new(move |ok, cx| {
        if ok && crate::hyperdrive::is_current(generation) && let Ok(name) = rx.try_recv() {
            let _ = view.update(cx, |v, _| {
                if v.location().cloud_address() == Some(address.as_path()) {
                    v.expect_new_item_listed(name, rename);
                }
            });
        }
        // A cancelled move or purge can already have changed part of the tree.
        crate::workspace::reread_cloud(&folders, cx);
    })));
    status_center::mark_cloud(cx, id);
    status_center::set_names(cx, id, &listed);
}

// A cloud copy is private to this process. The clipboard thread orders it
// with ordinary cuts and pastes, including a Ctrl+V immediately after Ctrl+X.
#[cfg(windows)]
struct CloudClip {
    sequence: u32,
    generation: u64,
    paths: Vec<PathBuf>,
    kind: Transfer,
}

#[cfg(windows)]
static CLOUD_CLIP: parking_lot::Mutex<Option<CloudClip>> = parking_lot::Mutex::new(None);

#[cfg(windows)]
fn current_clip() -> parking_lot::MutexGuard<'static, Option<CloudClip>> {
    let mut clip = CLOUD_CLIP.lock();
    if clip.as_ref().is_some_and(|c| c.sequence != rf_win::clipboard::sequence() || !crate::hyperdrive::is_current(c.generation)) {
        *clip = None;
    }
    clip
}

pub(crate) fn cloud_clipboard() -> bool {
    #[cfg(windows)]
    { current_clip().is_some() }
    #[cfg(not(windows))]
    { false }
}

pub(crate) fn cancel_cloud_cut() -> bool {
    #[cfg(windows)]
    {
        let mut clip = current_clip();
        if clip.as_ref().is_some_and(|c| c.kind == Transfer::Move) {
            *clip = None;
            return true;
        }
    }
    false
}

fn cloud_paste() -> Option<(Vec<PathBuf>, Transfer)> {
    #[cfg(windows)]
    {
        let mut clip = current_clip();
        let c = clip.as_ref()?;
        if c.kind == Transfer::Move {
            return Some((clip.take()?.paths, Transfer::Move));
        }
        Some((c.paths.clone(), c.kind))
    }
    #[cfg(not(windows))]
    { None }
}

const MENU_NEW_TAB: u32 = 1;
const MENU_PIN: u32 = 2;
const MENU_COPY_PATH: u32 = 3;
const MENU_TERMINAL: u32 = 4;
const MENU_PASTE: u32 = 7;
const MENU_TAG_BASE: u32 = 100;
const MENU_EXTRACT_HERE: u32 = 10;
const MENU_EXTRACT_TO: u32 = 11;
const MENU_ZIP: u32 = 12;
const MENU_7Z: u32 = 13;
const MENU_TAGS: u32 = 14;
const MENU_OPEN_LOCATION: u32 = 15;
const MENU_BULK_RENAME: u32 = 16;
const MENU_SHELF: u32 = 17;
const MENU_OTHER_OPEN: u32 = 18;
const MENU_OTHER_COPY: u32 = 19;
const MENU_OTHER_MOVE: u32 = 20;
const MENU_EXTRACT_SMART: u32 = 21;
const MENU_EXTRACT_PICK: u32 = 22;
const MENU_TERMINAL_ADMIN: u32 = 23;
const MENU_HYPERDOWNLOAD: u32 = 24;
const MENU_FERRY: u32 = 25;
const MENU_COPY_NAME: u32 = 26;
const MENU_COPY_STEM: u32 = 27;
const MENU_REMOVE_TAG: u32 = 28;
const MENU_REFRESH: u32 = 29;
const MENU_CLEAR_TAGS: u32 = 30;
/// The rows of the classic menu's second menu for Ferry: a device nearby each, then the settings.
const MENU_FERRY_BASE: u32 = 10_000;

/// Whether one of our own rows in the classic menu ([`FolderView::show_native_menu`]) is shown under Settings › Context menu, by
/// the same switches as in our right-click menu (`ctx_menu`): issue 620, with "Always the classic Windows menu" on the rows switched
/// off there were still added. The background's copy-path row has no switch in our menu either, so it stays; its terminal rows
/// follow the terminal switch as in our menu (issue 2335).
pub(crate) fn classic_extra_shown(id: u32, background: bool, mp: &crate::settings::MenuPrefs) -> bool {
    match id {
        MENU_NEW_TAB => mp.open_in_new_tab,
        MENU_PIN => mp.pin,
        MENU_COPY_PATH => background || mp.copy_path,
        MENU_COPY_NAME | MENU_COPY_STEM => mp.copy_name && (background || mp.copy_path),
        MENU_TERMINAL | MENU_TERMINAL_ADMIN => mp.terminal,
        MENU_EXTRACT_HERE | MENU_EXTRACT_SMART | MENU_EXTRACT_TO | MENU_EXTRACT_PICK | MENU_ZIP | MENU_7Z => mp.compress,
        MENU_TAGS | MENU_REMOVE_TAG | MENU_CLEAR_TAGS => mp.tags,
        MENU_SHELF => mp.shelf,
        MENU_REFRESH => mp.refresh,
        _ => true,
    }
}

/// Whether a classic-menu outcome ends in a rename box in our window: Rename itself, and a new folder or file (ours, or one the
/// shell's New menu made), whose name is typed in the box that follows. The window has to be brought back to the front for all
/// of them, or the box opens in an inactive window with no selection and no caret.
fn classic_outcome_opens_rename(outcome: &MenuOutcome) -> bool {
    matches!(outcome, MenuOutcome::Rename | MenuOutcome::NewFolder | MenuOutcome::NewFile(_) | MenuOutcome::Custom(MENU_NEW_FOLDER | MENU_NEW_TEXT))
}

/// The name that `from` is to get when `name` was typed: `name` itself when it is free (a change of case alone is), or else the first
/// free "name (2)", when the user says yes to it, as Explorer asks (issue 7160). The disk is asked again after each answer, since the
/// name offered can be taken while the question is open. `None`: the item keeps the name it has.
pub(crate) async fn settle_taken_name(from: &Path, name: String, is_dir: bool, handle: AnyWindowHandle, cx: &mut AsyncApp) -> Option<String> {
    let mut name = name;
    loop {
        let (src, wanted) = (from.to_path_buf(), name.clone());
        let (clash, free) = cx
            .background_spawn(async move {
                let dst = src.with_file_name(&wanted);
                let case_only = src.to_string_lossy().to_lowercase() == dst.to_string_lossy().to_lowercase();
                let exists = |p: &Path| std::fs::symlink_metadata(exact(p)).is_ok();
                if case_only || !exists(&dst) {
                    return (false, None);
                }
                (true, rf_core::rename::free_name(&wanted, is_dir, |n| exists(&src.with_file_name(n))))
            })
            .await;
        if !clash {
            return Some(name);
        }
        let title = t!("Yeniden adlandır");
        let Some(free) = free else {
            let msg = format!("{name}\n\n{}", t!("Bu adda bir öğe zaten var. Başka bir ad deneyin."));
            let _ = handle.update(cx, |_, window, cx| crate::prompt::notice(title, msg, window, cx));
            return None;
        };
        let msg = t!("“{name}” adında bir öğe zaten var.\n\nBunun yerine “{free}” adı verilsin mi?").replace("{free}", &free).replace("{name}", &name);
        let answer = handle.update(cx, |_, window, cx| crate::prompt::ask(title, msg, window, cx)).ok()?;
        if !answer.await.unwrap_or(false) {
            return None;
        }
        name = free;
    }
}

/// Our "in use" window, for `path` that another program holds (the shell showed its own "File In Use" / "Folder In Use"): it names
/// the programs that hold it (`rf_win::lockers`: open files, and programs working in a folder), and offers Retry, Close the programs
/// (as their own close buttons would: they may ask to save) and Cancel. A program that is still there after that (it has no window of
/// its own, or did not close) is offered for Force close the next time round; Windows' own shell, this program and the system's are
/// never offered (`lockers::can_close`). Returns whether to try the operation again.
pub(crate) async fn settle_in_use(paths: Vec<PathBuf>, why: &'static str, skip: bool, handle: AnyWindowHandle, cx: &mut AsyncApp) -> bool {
    use crate::prompt::Kind;
    use rf_win::lockers;
    // the programs were asked to close and some are still there: the button forces them
    let mut force = false;
    loop {
        let held = paths.clone();
        #[cfg(windows)]
        let asked = std::time::SystemTime::now();
        // (waited for a few seconds at most: the window must come even when Windows does not name the programs)
        let holdings = cx.background_spawn(async move { lockers::holdings_within(&held, std::time::Duration::from_secs(4)) }).await;
        // every program named for a file or for the folder as a whole can be asked to close
        let mut all: Vec<lockers::Locker> = Vec::new();
        for l in holdings.files.iter().flat_map(|f| f.lockers.iter()).chain(holdings.folder_lockers.iter()) {
            if !all.iter().any(|x| x.pid == l.pid) {
                all.push(l.clone());
            }
        }
        let closable: Vec<u32> = all.iter().filter(|l| lockers::can_close(l)).map(|l| l.pid).collect();
        let rich = in_use_rich(&paths, &holdings);
        let msg = in_use_message(why, &holdings, single_file_target(&paths, &holdings));
        let mut labels: Vec<(SharedString, Kind)> = vec![(t!("Yeniden dene").into(), Kind::Primary)];
        let close_ix = (!closable.is_empty()).then(|| {
            labels.push(if force { (t!("Zorla kapat").into(), Kind::Danger) } else { (t!("Programları kapat").into(), Kind::Normal) });
            labels.len() - 1
        });
        // A delete or a move has done everything else before it asks: leaving these is a skip, not a cancel (a Discord report). A
        // rename has done nothing yet: there it is a cancel.
        labels.push((if skip { t!("Atla") } else { t!("İptal") }.into(), Kind::Normal));
        let Ok(rx) = handle.update(cx, |_, window, cx| crate::prompt::pick_rich(t!("Kullanımda"), msg, Some(rich), labels, window, cx)) else { return false };
        let Ok(ix) = rx.await else { return false };
        if ix == 0 {
            return true;
        }
        if Some(ix) != close_ix {
            return false;
        }
        // (the question may have stood open for long: a program that ended meanwhile left its number to another one)
        #[cfg(windows)]
        let closable: Vec<u32> = closable.into_iter().filter(|&p| !lockers::began_after(p, asked)).collect();
        if force {
            log::info!("in use: force closing {closable:?} for {paths:?}");
            cx.background_spawn(async move {
                for pid in closable {
                    if let Err(e) = lockers::end(pid) {
                        log::warn!("in use: could not end {pid}: {e:#}");
                    }
                }
                // (the system lets go of the program's handles a moment after it ends)
                std::thread::sleep(std::time::Duration::from_millis(400));
            })
            .await;
            return true;
        }
        log::info!("in use: asking {closable:?} to close for {paths:?}");
        let left = cx
            .background_spawn(async move {
                for &pid in &closable {
                    lockers::ask_to_close(pid);
                }
                // up to 5 s for them to go (one may ask to save first: then the user answers it and presses Retry)
                for _ in 0..50 {
                    if !closable.iter().any(|&p| lockers::running(p)) {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                closable.iter().any(|&p| lockers::running(p))
            })
            .await;
        if !left {
            return true;
        }
        force = true;
    }
}

/// The question before a copy into `folder` that does not fit on its disk.
pub(crate) async fn ask_no_room(folder: PathBuf, need: u64, free: u64, handle: AnyWindowHandle, cx: &mut AsyncApp) -> fileops::NoRoom {
    use crate::prompt::{Kind, Rich};
    use fileops::NoRoom;
    use rf_ui::IconName as L;
    let disk = folder.components().next().map(|c| c.as_os_str().to_string_lossy().into_owned()).unwrap_or_default();
    let name = folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| folder.display().to_string());
    let place = folder.parent().map(|d| SharedString::from(d.display().to_string()));
    let title = t!("{disk} üzerinde yeterli yer yok").replace("{disk}", &disk);
    let msg = t!("{need} gerekiyor, {free} boş.").replace("{need}", &rf_core::format::size(need)).replace("{free}", &rf_core::format::size(free));
    let rich = Rich { symbol: L::HardDrive, item: (L::Folder, name.into(), place), list: None };
    let labels = vec![(t!("Yeniden dene").into(), Kind::Primary), (t!("Yine de devam et").into(), Kind::Normal), (t!("İptal").into(), Kind::Normal)];
    let Ok(rx) = handle.update(cx, |_, window, cx| crate::prompt::pick_rich(title, msg, Some(rich), labels, window, cx)) else { return NoRoom::Cancel };
    match rx.await {
        Ok(0) => NoRoom::Retry,
        Ok(1) => NoRoom::Anyway,
        _ => NoRoom::Cancel,
    }
}

/// The "in use" window's layout: a lock by the title, the item with its icon, name and folder, and the programs that hold it. For a folder
/// (or several items) each held file is a row with its path relative to the folder and the programs holding that file; programs
/// Windows only names for the folder as a whole stay program rows (Discussion 3029). A single file is the item itself: its rows
/// are the program rows as before.
fn in_use_rich(paths: &[PathBuf], holdings: &rf_win::lockers::Holdings) -> crate::prompt::Rich {
    use rf_ui::IconName as L;
    let Some(path) = paths.first() else { return crate::prompt::Rich { symbol: L::Lock, item: (L::File, SharedString::default(), None), list: None } };
    let mut name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
    // (several items: the first one, and how many more)
    if paths.len() > 1 {
        name = format!("{name}  +{}", paths.len() - 1);
    }
    let place = path.parent().map(|d| SharedString::from(d.display().to_string()));
    let icon = if path.is_dir() { L::Folder } else { L::File };
    let single_file = single_file_target(paths, holdings);
    let list = if single_file {
        let mut all = holdings.folder_lockers.clone();
        all.extend(holdings.files.iter().flat_map(|f| f.lockers.iter().cloned()));
        all.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        (!all.is_empty()).then(|| {
            let rows = holder_rows(&all).into_iter().map(|(text, end)| (L::AppWindow, SharedString::from(text), SharedString::from(end))).collect();
            (SharedString::from(t!("Kullanan programlar")), rows)
        })
    } else {
        let mut rows: Vec<(rf_ui::IconName, SharedString, SharedString)> = Vec::new();
        for f in &holdings.files {
            rows.push((L::File, SharedString::from(blocking_display_path(paths, &f.path)), SharedString::from(file_holders_text(&f.lockers))));
        }
        for (text, end) in holder_rows(&holdings.folder_lockers) {
            rows.push((L::AppWindow, SharedString::from(text), SharedString::from(end)));
        }
        if rows.is_empty() {
            None
        } else {
            let heading = if holdings.files.is_empty() {
                t!("Kullanan programlar")
            } else if holdings.folder_lockers.is_empty() {
                t!("Kullanımdaki dosyalar")
            } else {
                t!("Kullanımdaki dosyalar ve programlar")
            };
            Some((SharedString::from(heading), rows))
        }
    };
    crate::prompt::Rich { symbol: L::Lock, item: (icon, name.into(), place), list }
}

/// Whether the dialog is about a single file (the item itself), rather than a folder or several items. Pure: checks the found
/// items against the target, so it does not depend on the folder still being on disk when the dialog is built.
fn single_file_target(paths: &[PathBuf], holdings: &rf_win::lockers::Holdings) -> bool {
    paths.len() == 1 && holdings.files.len() == 1 && holdings.files[0].path == paths[0] && holdings.folder_lockers.is_empty()
}

/// Why the operation is blocked, plus what the holder list could not tell: programs Windows only names for the folder, and a
/// folder scan that stopped at its limits (Discussion 3029).
fn in_use_message(why: &str, holdings: &rf_win::lockers::Holdings, single_file: bool) -> String {
    let has_holders = !holdings.files.is_empty() || !holdings.folder_lockers.is_empty();
    let mut msg = if has_holders { why.to_string() } else { format!("{why}\n\n{}", t!("Onu kullanan programı ya da pencereyi kapatıp yeniden deneyin.")) };
    if !single_file && !holdings.folder_lockers.is_empty() {
        msg.push_str("\n\n");
        if holdings.files.is_empty() {
            msg.push_str(t!("Windows yalnızca klasörün kullanımda olduğunu bildiriyor; tam olarak hangi öğenin engellediği belirlenemedi."));
        } else {
            msg.push_str(t!("Windows bazı programlar için yalnızca klasörü bildiriyor; bu programların hangi dosyayı açtığı belirlenemedi."));
        }
    }
    if holdings.partial {
        msg.push_str("\n\n");
        msg.push_str(t!("Klasör taraması sınırlıydı; sonuçlar eksik olabilir."));
    }
    msg
}

/// One program with its process id: "Microsoft Word (PID 8932)", or "PID 8932" when Windows gave no name.
fn locker_label(l: &rf_win::lockers::Locker) -> String {
    if l.name.is_empty() { format!("PID {}", l.pid) } else { format!("{} (PID {})", l.name, l.pid) }
}

/// The right-hand text of a held file's row: every program Windows named for that file, with its process id.
fn file_holders_text(lockers: &[rf_win::lockers::Locker]) -> String {
    let mut out: Vec<String> = Vec::new();
    for l in lockers {
        let label = locker_label(l);
        if !out.contains(&label) {
            out.push(label);
        }
    }
    out.join(", ")
}

/// A held file's path as the dialog shows it: relative to the folder being acted on (`logs\latest.log`). With
/// several targets at once the target's own name comes first (`Project\logs\latest.log`); a file outside them is shown by name.
fn blocking_display_path(targets: &[PathBuf], file: &std::path::Path) -> String {
    let file_name = || file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| file.display().to_string());
    let Some(root) = targets.iter().filter(|t| file.starts_with(t) && file != t.as_path()).max_by_key(|t| t.components().count()) else {
        return file_name();
    };
    let rel = file.strip_prefix(root).unwrap_or(file);
    let rel = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join(std::path::MAIN_SEPARATOR_STR);
    if rel.is_empty() {
        file_name()
    } else if targets.len() > 1 && root.file_name().is_some() {
        format!("{}{}{rel}", root.file_name().map(|n| n.to_string_lossy()).unwrap_or_default(), std::path::MAIN_SEPARATOR)
    } else {
        rel
    }
}

/// The "in use" window's rows: one per program (its name and its process id), the processes of one program on one row with their
/// count. A browser holding a folder of temp files is a dozen processes, and as many rows pushed the window's buttons off the screen
/// (Discord, 2026-12-14: eighteen rows of Brave).
fn holder_rows(holders: &[rf_win::lockers::Locker]) -> Vec<(String, String)> {
    let mut rows: Vec<(String, Vec<u32>)> = Vec::new();
    for l in holders {
        let name = if l.name.is_empty() { format!("PID {}", l.pid) } else { l.name.clone() };
        match rows.iter_mut().find(|(n, _)| *n == name) {
            Some((_, pids)) => pids.push(l.pid),
            None => rows.push((name, vec![l.pid])),
        }
    }
    rows.into_iter()
        .map(|(name, pids)| {
            let end = if pids.len() == 1 { format!("PID {}", pids[0]) } else { t!("{n} işlem").replace("{n}", &pids.len().to_string()) };
            (name, end)
        })
        .collect()
}

/// What "Flatten folder" did, for undo / redo: every file's (old, new) path and the folders it
/// removed.
#[derive(Debug, Clone, Default)]
pub struct Flattened {
    pub moves: Vec<(PathBuf, PathBuf)>,
    pub removed: Vec<PathBuf>,
}

/// Worker of "Flatten folder". `rec` gets every step that happened, also when it fails or is
/// cancelled half way, so even that can be undone.
fn flatten(dir: &std::path::Path, t: &fileops::Tracker, rec: &mut Flattened) -> anyhow::Result<bool> {
    use std::sync::atomic::Ordering;
    // Flatten used to check Cancel only in the file loop. A tree of empty folders could
    // disappear after Cancel, and a paused operation kept moving files.
    let stopped = || {
        crate::status_center::wait_while_paused(&t.paused, &t.cancel);
        t.cancel.load(Ordering::Relaxed)
    };
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    // The names already at the top, kept while walking: probing the disk for every number tried made many
    // same-named files cost a metadata call per name already taken. A link that leads nowhere is
    // in the listing all the same, so its name still counts as taken.
    let name_key = |name: &str| if cfg!(windows) { name.to_lowercase() } else { name.to_string() };
    let mut taken: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut next_number: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        if stopped() {
            return Ok(false);
        }
        for e in std::fs::read_dir(exact(&d))? {
            if stopped() {
                return Ok(false);
            }
            // an entry that cannot be read is not skipped: flattening past it reported
            // success with that file still in its subfolder
            let e = e?;
            if d == dir {
                taken.insert(name_key(&e.file_name().to_string_lossy()));
            }
            let p = d.join(e.file_name());
            let ft = e.file_type()?;
            if ft.is_dir() && !ft.is_symlink() {
                stack.push(p.clone());
                dirs.push(p);
            } else if d != dir {
                files.push(p);
            }
        }
    }
    let total = files.len() as u32;
    for (i, f) in files.iter().enumerate() {
        if stopped() {
            return Ok(false);
        }
        let name = f.file_name().unwrap_or_default().to_string_lossy().into_owned();
        (t.on_progress)(total, i as u32, Some(name.clone()));
        let mut dest = dir.join(&name);
        let (stem, ext) = match name.rfind('.') {
            Some(i) if i > 0 => (name[..i].to_string(), name[i..].to_string()),
            _ => (name.clone(), String::new()),
        };
        // Many files with one name keep counting from where the last one stopped. Starting
        // at 2 each time made every new file try every number already used.
        let mut n = *next_number.get(&name_key(&name)).unwrap_or(&2);
        let mut dest_name = name.clone();
        // A name that appeared since the listing was read: the move itself refuses it (asking first left a moment in which
        // another program's new file was replaced), and the search goes on to the next number.
        loop {
            while !taken.insert(name_key(&dest_name)) {
                dest_name = format!("{stem} ({n}){ext}");
                dest = dir.join(&dest_name);
                n += 1;
            }
            next_number.insert(name_key(&name), n);
            if stopped() {
                return Ok(false);
            }
            match fileops::rename_no_replace(f, &dest) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                r => break r?,
            }
        }
        rec.moves.push((f.clone(), dest));
    }
    // deepest first: a folder is empty once its children are gone
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    let mut left = None;
    for d in dirs {
        if stopped() {
            return Ok(false);
        }
        match std::fs::remove_dir(exact(&d)) {
            Ok(()) => rec.removed.push(d),
            // already gone is the state flatten wanted; anything else, a folder that is
            // not empty above all, is a failure and not a finished flatten (told once the other
            // emptied folders are gone too)
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => left = left.or(Some(e)),
        }
    }
    if let Some(e) = left {
        return Err(e.into());
    }
    (t.on_progress)(total, total, None);
    Ok(true)
}

/// Undo of a flatten: the folders come back, every file goes back to where it was. A file
/// that is gone, or whose old place is taken by a new one, is left alone (and reported).
/// Keep only what came back. Otherwise Redo could take that new file or a folder it did not make.
pub(crate) fn unflatten(rec: &mut Flattened) -> anyhow::Result<bool> {
    // shallowest first (create_dir_all would manage anyway; this keeps it obvious)
    let moves = std::mem::take(&mut rec.moves);
    let mut dirs = std::mem::take(&mut rec.removed);
    dirs.sort_by_key(|d| d.components().count());
    for d in dirs {
        match std::fs::create_dir(exact(&d)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && exact(&d).is_dir() => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::fs::create_dir_all(exact(&d))?,
            Err(e) => return Err(e.into()),
        }
        rec.removed.push(d);
    }
    let total = moves.len();
    for (old, new) in moves.into_iter().rev() {
        if std::fs::symlink_metadata(exact(&new)).is_err() {
            continue;
        }
        if let Some(parent) = exact(&old).parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if fileops::rename_no_replace(&new, &old).is_ok() {
            rec.moves.push((old, new));
        }
    }
    rec.moves.reverse();
    let failed = total - rec.moves.len();
    anyhow::ensure!(failed == 0, "{failed} {}", t!("dosya eski yerine taşınamadı"));
    Ok(true)
}

/// Redo of a flatten: the same moves again, then the same folders removed (if still empty).
pub(crate) fn reflatten(rec: &mut Flattened) -> anyhow::Result<bool> {
    let total = rec.moves.len();
    rec.moves.retain(|(old, new)| fileops::rename_no_replace(old, new).is_ok());
    rec.removed.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    rec.removed.retain(|d| std::fs::remove_dir(exact(d)).is_ok());
    let failed = total - rec.moves.len();
    anyhow::ensure!(failed == 0, "{failed} {}", t!("dosya taşınamadı"));
    Ok(true)
}

fn bg(name: &'static str, f: impl FnOnce() -> anyhow::Result<bool> + Send + 'static) {
    std::thread::Builder::new()
        .name(format!("rf-op-{name}"))
        .spawn(move || {
            if let Err(e) = f() {
                log::warn!("{name}: {e:#}");
            }
        })
        .ok();
}

/// A drive or share root has no Path::file_name. Copy just "C:" or the share, including for verbatim paths (issue 1737).
fn clipboard_name(path: &std::path::Path) -> String {
    let path = path.to_string_lossy();
    let tail = path.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().unwrap_or_default();
    rf_core::history::redact_credentials(tail)
}

/// Use the listing's file kind even inside archives, where a folder such as "v1.2" has no entry on disk.
fn clipboard_names(items: &[(PathBuf, bool)], without_extension: bool) -> String {
    let mut text = String::new();
    for (path, is_dir) in items {
        if !text.is_empty() {
            text.push_str("\r\n");
        }
        let name = clipboard_name(path);
        text.push_str(if without_extension { rf_core::rename::split_ext(&name, *is_dir).0 } else { &name });
    }
    text
}

/// The background menu belongs to the folder even if an item is still selected.
pub(crate) fn copy_folder_name(dir: &std::path::Path, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(clipboard_name(dir)));
}

/// Moves the items `urls` of an SFTP server into its folder `url` (a cut pasted on the same server), then removes `copies`, the cut's
/// temp copies on the clipboard, which have done their part: the items are where they were moved, or stayed.
async fn move_on_server(urls: Vec<String>, copies: Vec<PathBuf>, url: String, this: WeakEntity<FolderView>, cx: &mut AsyncApp) {
    let (tx, done) = oneshot::channel();
    let _ = cx.update(|cx| {
        crate::status_center::start(cx, t!("Moving on the SFTP server").to_string(), move |_| {
            let r = rf_win::sftp::move_into(&urls, &url);
            for p in &copies {
                let _ = if p.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) };
            }
            let _ = tx.send(());
            r.map(|()| true).map_err(Into::into)
        });
    });
    let _ = done.await;
    let _ = this.update(cx, |v, cx| v.refresh(cx));
}

/// A large FTP selection used to scan the whole listing for every file before a copy, cut, drag or delete could start.
/// Small selections can check the entries directly without building a set of every folder in the listing.
fn ftp_selection(entries: &[rf_core::Entry], paths: &[PathBuf]) -> Vec<(String, bool)> {
    let folders = (paths.len() > 16).then(|| entries.iter().filter(|e| e.is_dir()).map(|e| &*e.name).collect::<std::collections::HashSet<_>>());
    paths
        .iter()
        .map(|p| {
            let name = p.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
            let is_dir = match &folders {
                Some(names) => names.contains(name.as_ref()),
                None => entries.iter().any(|e| e.is_dir() && *e.name == *name),
            };
            (p.to_string_lossy().replace('\\', "/"), is_dir)
        })
        .collect()
}

impl FolderView {
    pub fn current_dir(&self) -> Option<PathBuf> {
        if let rf_core::Location::Library { file, .. } = self.location() {
            // new items / paste go to the library's default save folder
            return self.library_save_dir(file);
        }
        self.location().path().map(|p| p.to_path_buf())
    }

    /// Default save folder of a library (resolved in the background by `Places`).
    fn library_save_dir(&self, file: &std::path::Path) -> Option<PathBuf> {
        self.library_save.as_ref().filter(|(f, _)| f == file).map(|(_, d)| d.clone())
    }

    /// A shell folder (a phone…) is read-only here: says so and returns true.
    pub(crate) fn shell_read_only(&self, cx: &mut Context<Self>) -> bool {
        if self.location().cloud_address().is_some() {
            return true;
        }
        let shell = matches!(self.location(), rf_core::Location::Shell { .. });
        if shell {
            crate::shell_view::read_only_notice(cx);
        }
        shell
    }

    pub fn copy_to_clipboard(&mut self, kind: Transfer, _window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(windows)]
        if self.location().cloud_address().is_some() {
            let Some(generation) = crate::hyperdrive::transfer::generation() else { return };
            let paths = self.transfer_sources();
            if paths.is_empty() { return }
            crate::cut_marks::cutting(None);
            let (tx, rx) = oneshot::channel();
            rf_win::sta::run_clipboard(move |owner| {
                if let Ok(sequence) = rf_win::clipboard::clear_with_sequence(owner) {
                    *CLOUD_CLIP.lock() = Some(CloudClip { sequence, generation, paths, kind });
                }
                let _ = tx.send(());
            });
            cx.spawn(async move |_, cx| {
                let _ = rx.await;
                cx.update(|cx| cx.refresh_windows());
            }).detach();
            return;
        }
        if matches!(self.location(), rf_core::Location::Shell { .. }) {
            // items of a phone: copied out with the shell's engine; a cut deletes them from the device once they were pasted
            crate::shell_view::copy_items(cx, self.selection_shell(), kind == rf_win::fileops::Transfer::Move);
            return;
        }
        let paths = self.selection_paths();
        if paths.is_empty() {
            return;
        }
        // items of an FTP server: as a phone's, fetched by Windows' engine into a temp folder and those copies put on the clipboard
        // (issue 223: the clipboard got the `ftp://` addresses, which no paste can use)
        if paths.first().is_some_and(|p| rf_win::ftp::is_remote(p)) {
            crate::shell_view::copy_ftp(cx, self.ftp_items(&paths), kind == Transfer::Move);
            return;
        }
        if kind == Transfer::Move && crate::status_center::has_root(&paths) {
            return crate::status_center::root_notice(cx);
        }
        let in_archive = self.current_dir().is_some_and(|d| crate::archive_view::is_browsable_path(&d));
        if in_archive {
            // items inside an archive: extract them (Status Center), then the copies go on
            // the clipboard; cut becomes copy
            crate::archive_view::copy_items(cx, paths);
            return;
        }
        // a cut is drawn faded until it is pasted or the clipboard changes (issue 201); a copy ends an earlier cut's marks
        crate::cut_marks::cutting((kind == Transfer::Move).then_some(paths.as_slice()));
        cx.notify();
        // (Linux: other programs can paste them too)
        #[cfg(target_os = "linux")]
        crate::linux_clipboard::publish(&paths, cx);
        // OpenClipboard can wait on other apps: never on the UI thread.
        rf_win::sta::run_clipboard(move |owner| match rf_win::clipboard::set_files(owner, &paths, kind) {
            Ok(_) => crate::cut_marks::written(&paths),
            Err(e) => {
                crate::cut_marks::cutting(None);
                log::warn!("clipboard: {e:#}");
            }
        });
    }

    /// Ctrl+Shift+C: plain paths, one per line (Ctrl+Alt+C: with quotes, see `copy_path_with`).
    /// "Kullanan programlar": which programs hold the selected items open (Windows' Restart Manager, see `rf_win::lockers`), told in a
    /// notice. The usual reason a delete or a move says another program uses a file; asked here, the program is named (a Discord
    /// request, 2026-11-28).
    pub fn show_lockers(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        cx.spawn_in(window, async move |_, cx| {
            let found = cx.background_spawn(async move { rf_win::lockers::who_holds(&paths) }).await;
            let _ = cx.update(|window, cx| {
                let (title, text) = match found {
                    Ok(list) if list.is_empty() => (t!("Kullanan program yok"), t!("Bu öğeleri şu anda açık tutan bir program yok.").to_string()),
                    Ok(list) => (
                        t!("Bu öğeleri kullanan programlar"),
                        list.iter().map(|l| if l.name.is_empty() { format!("PID {}", l.pid) } else { format!("{}  (PID {})", l.name, l.pid) }).collect::<Vec<_>>().join("\n"),
                    ),
                    Err(e) => {
                        log::warn!("lockers: {e:#}");
                        (t!("Kullanan programlar"), t!("Windows bunu şu anda söyleyemedi.").to_string())
                    }
                };
                crate::prompt::notice(title, text, window, cx);
            });
        })
        .detach();
    }

    pub(crate) fn copy_names(&self, without_extension: bool, cx: &mut Context<Self>) {
        let items = self.name_selection(cx);
        if !items.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(clipboard_names(&items, without_extension)));
        } else if let Some(dir) = self.current_dir() {
            copy_folder_name(&dir, cx);
        }
    }

    pub fn copy_path(&mut self, cx: &mut Context<Self>) {
        self.copy_path_with(false, cx)
    }

    pub fn copy_path_with(&mut self, quoted: bool, cx: &mut Context<Self>) {
        let paths = self.selection_paths();
        let q = |s: String| if quoted { format!("\"{s}\"") } else { s };
        let text = if paths.is_empty() {
            self.current_dir().map(|d| q(d.to_string_lossy().into_owned())).unwrap_or_default()
        } else {
            paths.iter().map(|p| q(p.display().to_string())).collect::<Vec<_>>().join("\r\n")
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    /// Linux: marks the selected files executable or removes their execute bits (issue 4512).
    #[cfg(target_os = "linux")]
    pub fn toggle_executable(&mut self, paths: Vec<PathBuf>, make: bool, window: &mut Window, cx: &mut Context<Self>) {
        let task = cx.background_spawn(async move {
            use std::os::unix::fs::PermissionsExt as _;
            let mut errors = Vec::new();
            let mut changed = Vec::new();
            for p in &paths {
                let current = match std::fs::metadata(p) {
                    Ok(m) => m.permissions().mode(),
                    Err(e) => {
                        errors.push(format!("{}: {e:#}", p.file_name().unwrap_or_default().to_string_lossy()));
                        continue;
                    }
                };
                let mode = rf_win::security::executable_mode(current, make);
                match rf_win::security::set_mode(p, mode) {
                    Ok(()) => changed.push(p.clone()),
                    Err(e) => errors.push(format!("{}: {e:#}", p.file_name().unwrap_or_default().to_string_lossy())),
                }
            }
            (changed, errors)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (changed, errors) = task.await;
            let _ = this.update_in(cx, |v, window, cx| {
                // (the ones that were changed are shown so even when others were refused)
                if !changed.is_empty() {
                    v.executable_changed(&changed, make, cx);
                }
                if errors.is_empty() {
                    return;
                }
                log::warn!("executable: {}", errors.join("; "));
                crate::prompt::notice(t!("Çalıştırma izni değiştirilemedi"), errors.join("\n"), window, cx);
            });
        })
        .detach();
    }

    /// Files' "Rotate left / right" on the selected images (JPEG: orientation tag only, others
    /// rotated losslessly through WIC). The list reloads; new thumbnails follow the new mtime.
    pub fn rotate_selection(&mut self, clockwise: bool, window: &mut Window, cx: &mut Context<Self>) {
        let paths: Vec<PathBuf> = self
            .selection_paths()
            .into_iter()
            .filter(|p| rf_win::rotate::can_rotate(p) && crate::archive_view::split(p).is_none())
            .collect();
        if paths.is_empty() {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            // A turn followed by another turn straight away: the thumbnails the first turn brought on, and the shell's property store,
            // still hold the picture, and Windows refuses to replace it ("being used by another process", 0x80070020). Waiting is what
            // answers that; asking at once and giving up is not. The wait is the executor's clock, so no worker stands still for it,
            // and the thumbnails that hold the file are free to finish.
            let mut errors = Vec::new();
            for p in &paths {
                let mut waited = 0u32;
                loop {
                    let one = p.clone();
                    let attempt = cx.background_executor().spawn(async move { rf_win::rotate::rotate(&one, clockwise) }).await;
                    match attempt {
                        Ok(()) => break,
                        // (five seconds: longer than a thumbnail takes, and short enough to say that a program has it open)
                        Err(e) if rf_win::rotate::is_busy(&e) && waited < 50 => {
                            waited += 1;
                            cx.background_executor().timer(std::time::Duration::from_millis(100)).await;
                        }
                        Err(e) => {
                            errors.push(format!("{}: {e:#}", p.file_name().unwrap_or_default().to_string_lossy()));
                            break;
                        }
                    }
                }
                if waited > 0 {
                    log::warn!("rotate: waited {} ms for the file to be free: {}", waited * 100, p.display());
                }
            }
            let _ = this.update_in(cx, |v, window, cx| {
                if matches!(v.location(), rf_core::Location::Tag(_)) {
                    v.refresh(cx);
                } else {
                    v.soft_reload(cx);
                }
                if !errors.is_empty() {
                    log::warn!("rotate: {}", errors.join("; "));
                    crate::prompt::show(
                        t!("Döndürülemedi"),
                        Some(errors.join("
")),
                        None,
                        vec![crate::prompt::Button::new(t!("Tamam"), crate::prompt::Kind::Primary, |_, _, _| Ok(()))],
                        window,
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    /// FTP items of this listing as (address, is a folder), for the server's own operations.
    pub(crate) fn ftp_items(&self, paths: &[PathBuf]) -> Vec<(String, bool)> {
        ftp_selection(&self.entries, paths)
    }

    /// Delete on an FTP server: for good (it has no recycle bin), after asking; the server deletes, then the list is read again.
    fn delete_on_ftp(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.ftp_items(&paths);
        let what = if paths.len() == 1 { format!("\"{}\"", rf_core::history::display_name(&paths[0])) } else { crate::i18n::items(paths.len()) };
        let view = cx.entity().downgrade();
        crate::prompt::show(
            t!("Kalıcı olarak silinsin mi?"),
            Some(format!("{what} {}", t!("geri alınamayacak şekilde silinecek."))),
            None,
            vec![
                crate::prompt::Button::new(t!("Sil"), crate::prompt::Kind::Danger, move |_, _, cx| {
                    let (items, view) = (items.clone(), view.clone());
                    let title = format!("{} {}", t!("Kalıcı olarak siliniyor:"), crate::i18n::items(items.len()));
                    crate::status_center::start_with(
                        cx,
                        title,
                        move |_| {
                            for (url, is_dir) in &items {
                                rf_win::remote::delete(url, *is_dir)?;
                            }
                            Ok(true)
                        },
                        Some(Box::new(move |_, cx| {
                            let _ = view.update(cx, |v, cx| v.refresh(cx));
                        })),
                    );
                    Ok(())
                }),
                crate::prompt::Button::cancel(),
            ],
            window,
            cx,
        );
    }

    /// A shell folder's parsing name (a phone's folder): where a paste or a drop goes, through Windows' own engine (issue 221: the
    /// phone's folders were read-only here).
    pub(crate) fn shell_dest(&self) -> Option<PathBuf> {
        match self.location() {
            rf_core::Location::Shell { parsing, .. } => Some(PathBuf::from(parsing)),
            _ => None,
        }
    }

    /// The clipboard's files into the shell folder `dest` (a phone's), then the folder is read again (nothing watches it).
    fn paste_into_shell(&mut self, dest: PathBuf, cx: &mut Context<Self>) {
        #[cfg(target_os = "linux")]
        crate::linux_clipboard::pull(cx);
        let (tx, rx) = oneshot::channel();
        rf_win::sta::run_clipboard(move |owner| {
            let _ = tx.send(rf_win::clipboard::get_files(owner).map_err(|e| log::warn!("paste: {e:#}")).ok().flatten());
        });
        cx.spawn(async move |this, cx| {
            let Ok(Some((paths, kind))) = rx.await else { return };
            let cut = paths.clone();
            let _ = cx.update(|cx| {
                crate::status_center::transfer_then(cx, kind, paths, dest, move |arrived, cx| {
                    if !arrived.is_empty() {
                        crate::cut_marks::pasted(kind, &cut);
                    }
                    let _ = this.update(cx, |v, cx| v.refresh(cx));
                })
            });
        })
        .detach();
    }

    /// Deletes items in a shell folder. When every selected item has a file-system path (for example a saved `.search-ms`
    /// search), it uses the regular delete path so normal Delete can go to the Recycle Bin (issue #8911). Items with no
    /// file-system path (a phone over USB) stay on the permanent device delete path through Windows' engine.
    fn delete_in_shell(&mut self, permanent: bool, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.selection_shell();
        if items.is_empty() {
            return;
        }
        if let Some(paths) = shell_fs_paths(&items) {
            let gone: std::collections::HashSet<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
            self.delete_paths_then(paths, permanent, Some((cx.entity().downgrade(), gone)), window, cx);
            return;
        }
        let what = if items.len() == 1 { format!("\"{}\"", items[0].name) } else { crate::i18n::items(items.len()) };
        let paths: Vec<PathBuf> = items.iter().map(|c| c.fs_path.clone().unwrap_or_else(|| PathBuf::from(&c.parsing))).collect();
        let title = if items.len() == 1 { items[0].name.clone() } else { crate::i18n::items(items.len()) };
        let view = cx.entity().downgrade();
        // Total Commander's question (Settings → `tc_confirm_ops`) stands in for the app's own, listing the items by name
        if self.tc_on && cx.global::<crate::settings::Settings>().tc_confirm_ops {
            let names: Vec<String> = items.iter().map(|c| c.name.clone()).collect();
            let gone: std::collections::HashSet<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
            crate::tc_confirm::show_delete_named(
                names,
                true,
                move |cx| {
                    let (view, gone) = (view.clone(), gone.clone());
                    crate::status_center::delete_in_shell(cx, title.clone(), paths.clone(), move |ok, cx| {
                        let _ = view.update(cx, |v, cx| if ok { v.remove_shell_items(&gone, cx) } else { v.refresh(cx) });
                    });
                },
                window,
                cx,
            );
            return;
        }
        crate::prompt::show(
            t!("Kalıcı olarak silinsin mi?"),
            Some(format!("{what} {}", t!("geri alınamayacak şekilde silinecek."))),
            None,
            vec![
                crate::prompt::Button::new(t!("Sil"), crate::prompt::Kind::Danger, move |_, _, cx| {
                    let view = view.clone();
                    let gone: std::collections::HashSet<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
                    crate::status_center::delete_in_shell(cx, title.clone(), paths.clone(), move |ok, cx| {
                        // done: the items leave the list as it stands, nothing is read again; not done (stopped, an item the device
                        // kept): the folder is read again in the background and merged (see `folder_view::shell_merge`)
                        let _ = view.update(cx, |v, cx| if ok { v.remove_shell_items(&gone, cx) } else { v.refresh(cx) });
                    });
                    Ok(())
                }),
                crate::prompt::Button::cancel(),
            ],
            window,
            cx,
        );
    }

    pub fn paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dir) = self.location().cloud_address().map(std::path::Path::to_path_buf) {
            if !self.loading && self.error.is_none() { self.paste_to(dir, window, cx); }
            return;
        }
        if let Some(dest) = self.shell_dest() {
            self.paste_into_shell(dest, cx);
            return;
        }
        if self.shell_read_only(cx) {
            return;
        }
        let Some(dir) = self.current_dir() else { return };
        self.paste_to(dir, window, cx);
    }

    /// Ctrl+Shift+V: paste into the selected folder (falls back to the current one).
    pub fn paste_into_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.location().cloud_address().is_some() {
            if self.selected_is_single_dir() && let Some(dir) = self.transfer_sources().into_iter().next() {
                self.paste_to(dir, window, cx);
            } else {
                self.paste(window, cx);
            }
            return;
        }
        if self.shell_read_only(cx) {
            return;
        }
        let target = if self.selected_is_single_dir() { self.selection_paths().into_iter().next() } else { None };
        match target.or_else(|| self.current_dir()) {
            Some(dir) => self.paste_to(dir, window, cx),
            None => {}
        }
    }

    /// Creates shortcuts (.lnk) to the clipboard items in the current folder.
    pub fn paste_shortcuts(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "linux")]
        crate::linux_clipboard::pull(cx);
        if self.shell_read_only(cx) {
            return;
        }
        let Some(dir) = self.current_dir() else { return };
        if rf_win::ftp::is_remote(&dir) {
            return;
        }
        let (tx, rx) = oneshot::channel();
        rf_win::sta::run_clipboard(move |owner| {
            let _ = tx.send(rf_win::clipboard::get_files(owner).map_err(|e| log::warn!("paste: {e:#}")).ok().flatten());
        });
        cx.spawn(async move |this, cx| {
            let Ok(Some((paths, _))) = rx.await else { return };
            if let Err(e) = cx.background_spawn(async move { make_shortcuts(&paths, &dir) }).await {
                tell_new_item_failed(e, cx);
            }
            let _ = this.update(cx, |v, cx| v.refresh(cx));
        })
        .detach();
    }

    pub(crate) fn paste_to(&mut self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let origin = window.window_handle();
        // a cut on this same SFTP server whose items are still coming down: moved on the server now, the download stops
        if rf_win::sftp::is_sftp(&dir) {
            let url = dir.to_string_lossy().into_owned();
            if let Some(urls) = crate::shell_view::take_pending_server_cut(&url) {
                cx.spawn(async move |this, cx| move_on_server(urls, Vec::new(), url, this, cx).await).detach();
                return;
            }
        }
        // a copy from a phone or an archive still fetching its files (issues 475 and 5138): the paste waits for it (the Status
        // Center shows that copy going on) and then goes on by itself
        if crate::archive_view::copy_pending() {
            cx.spawn(async move |this, cx| {
                while crate::archive_view::copy_pending() {
                    cx.background_executor().timer(std::time::Duration::from_millis(200)).await;
                }
                let _ = this.update(cx, |v, cx| v.paste_now(dir, origin, cx));
            })
            .detach();
            return;
        }
        self.paste_now(dir, origin, cx);
    }

    fn paste_now(&mut self, dir: PathBuf, origin: AnyWindowHandle, cx: &mut Context<Self>) {
        // (Linux: files another program copied are what is pasted)
        #[cfg(target_os = "linux")]
        crate::linux_clipboard::pull(cx);
        // GetClipboardData can block on a slow source app (delayed rendering).
        let (tx, rx) = oneshot::channel();
        let server = rf_win::ftp::is_remote(&dir);
        rf_win::sta::run_clipboard(move |owner| {
            let private = if server { None } else { cloud_paste() };
            let _ = tx.send(private.or_else(|| rf_win::clipboard::get_files(owner).map_err(|e| log::warn!("paste: {e:#}")).ok().flatten()));
        });
        if rf_core::hyperdrive::is_cloud(&dir) {
            // No shell, text, image or virtual-file fallback for a cloud destination.
            cx.spawn(async move |_, cx| {
                if let Ok(Some((paths, kind))) = rx.await {
                    let cut = paths.clone();
                    cx.update(|cx| crate::status_center::transfer_paste(cx, origin, kind, paths, dir, move |arrived, _| {
                        if !arrived.is_empty() && !cut.iter().any(|p| rf_core::hyperdrive::is_cloud(p)) {
                            crate::cut_marks::pasted(kind, &cut);
                        }
                    }));
                }
            }).detach();
            return;
        }
        if rf_win::ftp::is_remote(&dir) {
            // FTP or SFTP: upload the clipboard files, folders with all they hold (the panes there are read again when it is over)
            let url = dir.to_string_lossy().into_owned();
            cx.spawn(async move |this, cx| {
                if let Ok(Some((paths, kind))) = rx.await {
                    // items cut on this same SFTP server: moved there by a rename on the server, nothing goes down and back up
                    if let Some(urls) = crate::shell_view::take_server_cut(&paths, &url) {
                        move_on_server(urls, paths, url, this, cx).await;
                        return;
                    }
                    // The upload a drop makes, with the clipboard's own verb (#1716: a cut pasted onto the server was only copied
                    // there and stayed on this PC); a move deletes the items here once they are all up, and a failure shows in the
                    // Status Center instead of only in the log.
                    let _ = cx.update(|cx| crate::status_center::transfer(cx, kind, paths, dir));
                }
            })
            .detach();
            return;
        }
        cx.spawn(async move |this, cx| {
            let clip = rx.await.ok().flatten();
            // No files with paths: files that live only in the program that copied them (a remote desktop session, a tool that
            // carries the clipboard between PCs) are pasted from that program's own data (`rf_win::vfiles`).
            if clip.is_none() && !rf_win::vfiles::clipboard_has() {
                // Read on the clipboard thread, not here: GetClipboardData can wait for the program that copied.
                let (ctx, crx) = oneshot::channel();
                rf_win::sta::run_clipboard(move |owner| {
                    let _ = ctx.send(rf_win::clipboard::get_content(owner).map_err(|e| log::warn!("paste: {e:#}")).ok().flatten());
                });
                let Ok(Some(made)) = crx.await else { return };
                let _ = cx.update(|cx| {
                    // In an Open/Save window pasted text is meant for the file name box (a path copied elsewhere and pasted to
                    // choose it), not for a new "Pasted text ….txt" beside the file being chosen (issue 3832, there since 1.2.1)
                    if let Pasted::Text(text) = &made {
                        let picking = this
                            .update(cx, |v, cx| {
                                let picking = v.is_picking();
                                if picking {
                                    cx.emit(crate::folder_view::FolderEvent::PickerText(text.clone()));
                                }
                                picking
                            })
                            .unwrap_or(false);
                        if picking {
                            return;
                        }
                    }
                    // a link on the clipboard, with HyperDownload installed: offered for download into this folder
                    if let Pasted::Text(text) = &made
                        && crate::hyperdownload::is_link(text.trim())
                        && crate::addons::installed(crate::hyperdownload::ID).is_some()
                    {
                        crate::hyperdownload::offer_pasted_link(text.trim().to_string(), dir.clone(), cx);
                        return;
                    }
                    // a picture or text: a file of it here, with the rename box on it (issue 151)
                    if !matches!(&made, Pasted::Text(t) if t.trim().is_empty()) {
                        paste_as_file(made, dir.clone(), this.clone(), cx);
                    }
                });
                return;
            }
            let _ = cx.update(|cx| {
                let here = dir.clone();
                let select = move |arrived: Vec<PathBuf>, cx: &mut App| {
                    // select what arrived, if this view still shows that folder
                    let names: Vec<String> = arrived.iter().filter_map(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).collect();
                    let _ = this.update(cx, |v, cx| {
                        if v.current_dir().as_deref() == Some(here.as_path()) {
                            v.select_when_listed(names, cx);
                        }
                    });
                };
                match clip {
                    Some((paths, kind)) if paths.iter().any(|p| rf_core::hyperdrive::is_cloud(p)) => {
                        crate::status_center::transfer_paste(cx, origin, kind, paths, dir, select);
                    }
                    // items cut in the Recycle Bin: the shell restores them here under their own names (`rf_win::recycle::cut`)
                    #[cfg(target_os = "linux")]
                    Some((paths, _)) if paths.iter().any(|p| rf_win::recycle::in_bin(p)) => {
                        rf_win::sta::run(move |owner| {
                            if let Err(e) = rf_win::recycle::drop_into(owner, &dir, &paths) {
                                log::warn!("paste from the trash: {e:#}");
                            }
                            // (they are no longer where the clipboard says)
                            let _ = rf_win::clipboard::clear(owner);
                        });
                    }
                    #[cfg(not(target_os = "linux"))]
                    Some((paths, _)) if paths.iter().any(|p| rf_win::recycle::in_bin(p)) => {
                        let target = rf_win::ctxmenu::ShellTarget::Background(dir.clone());
                        rf_win::sta::run(move |owner| {
                            if let Err(e) = rf_win::ctxmenu::invoke_verb(owner, &target, "paste", (0, 0)) {
                                log::warn!("paste from the Recycle Bin: {e:#}");
                            }
                        });
                    }
                    // a bare name with no folder (VMware's copy out of a virtual machine puts only "file.txt" on the clipboard and
                    // makes the file when the shell's own paste asks for it, issue 1029: our copy failed with "file not found"):
                    // Windows' own paste, which File Explorer uses
                    Some((paths, _)) if paths.iter().any(|p| !p.is_absolute()) => {
                        log::info!("paste: the clipboard names {} item(s) without a folder; Windows' own paste takes it", paths.len());
                        let target = rf_win::ctxmenu::ShellTarget::Background(dir.clone());
                        rf_win::sta::run(move |owner| {
                            if let Err(e) = rf_win::ctxmenu::invoke_verb(owner, &target, "paste", (0, 0)) {
                                log::warn!("paste of items without a folder: {e:#}");
                            }
                        });
                    }
                    Some((paths, kind)) => {
                        let cut = paths.clone();
                        crate::status_center::transfer_paste(cx, origin, kind, paths, dir, move |arrived, cx| {
                            if !arrived.is_empty() {
                                crate::cut_marks::pasted(kind, &cut);
                            }
                            select(arrived, cx)
                        })
                    }
                    None => crate::status_center::paste_virtual_with_owner(cx, Some(origin), dir, select),
                }
            });
        })
        .detach();
    }

    /// Copies of the selected items beside them ("x - Kopya", as a paste into the same folder names them); the copy of a single item
    /// gets the rename box at once (issue 161).
    pub fn duplicate_selected(&mut self, cx: &mut Context<Self>) {
        if self.shell_read_only(cx) {
            return;
        }
        let Some(dir) = self.current_dir() else { return };
        if rf_win::ftp::is_remote(&dir) || crate::archive_view::split(&dir).is_some() {
            return;
        }
        let paths = self.selection_paths();
        if paths.is_empty() {
            return;
        }
        let this = cx.entity().downgrade();
        let here = dir.clone();
        crate::status_center::transfer_then(cx, Transfer::Copy, paths, dir, move |arrived, cx| {
            let mut names: Vec<String> = arrived.iter().filter_map(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).collect();
            let _ = this.update(cx, |v, cx| {
                if v.current_dir().as_deref() != Some(here.as_path()) {
                    return;
                }
                if names.len() == 1 {
                    v.expect_new_item(names.pop(), true, cx);
                } else {
                    v.select_when_listed(names, cx);
                }
            });
        });
    }

    /// The selection into the other pane of a split tab (issue 152); nothing in a tab that is not split or inside an archive.
    pub fn to_other_pane(&mut self, kind: Transfer, cx: &mut Context<Self>) {
        if !self.dual || self.renaming.is_some() {
            return;
        }
        let paths = self.transfer_sources();
        if !paths.is_empty() {
            cx.emit(crate::folder_view::FolderEvent::ToOtherPane(kind, paths));
        }
    }

    /// Deletes the selection, asking first per Settings → "Confirm before deleting".
    pub fn delete_selected(&mut self, permanent: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.forget_slow_click();
        #[cfg(windows)]
        if self.location().cloud_address().is_some() {
            let Some(target) = self.cloud_target() else { return };
            let items = self.cloud_selection();
            if items.is_empty() { return }
            let what = if items.len() == 1 { format!("“{}”", items[0].0) } else { crate::i18n::items(items.len()) };
            let mut message = format!("{what} — {}\n\n{}", target.1.address().display(), t!("Silinen öğeler Windows Geri Dönüşüm Kutusu'na taşınmaz. Bu işlem rustyfiles içinde geri alınamaz."));
            if items.iter().any(|(_, dir)| *dir) {
                message.push(' ');
                message.push_str(t!("Seçili klasörlerin tüm içeriği de silinecek."));
            }
            let view = cx.entity().downgrade();
            crate::prompt::show(t!("hyperdrive üzerinden silinsin mi?"), Some(message), None, vec![
                crate::prompt::Button::new(t!("Sil"), crate::prompt::Kind::Danger, move |_, _, cx| {
                    cloud_edit(view.clone(), target.clone(), Edit::Delete(items.clone()), cx);
                    Ok(())
                }),
                crate::prompt::Button::cancel(),
            ], window, cx);
            return;
        }
        if self.shell_dest().is_some() {
            self.delete_in_shell(permanent, window, cx);
            return;
        }
        if !permanent && matches!(self.location(), rf_core::Location::Downloads) {
            if let Some(dv) = self.downloads.clone() {
                dv.update(cx, |v, cx| {
                    v.delete_selected(window, cx);
                });
            }
            return;
        }
        let paths = match (self.location(), self.analysis()) {
            (rf_core::Location::DiskUsage(_), Some(dv)) => dv.read(cx).selected_paths(),
            _ => self.selection_paths(),
        };
        self.delete_paths(paths, permanent, window, cx);
    }

    /// Whether [`delete_paths`] asks before deleting these files from a disk folder (DirectLook's Delete brings the list's window
    /// forward only then).
    pub(crate) fn delete_will_ask(&self, paths: &[PathBuf], permanent: bool, cx: &App) -> bool {
        let s = cx.global::<crate::settings::Settings>();
        let device = paths.iter().any(|p| rf_win::fileops::device_named(p));
        let permanent = permanent || device || paths.first().is_some_and(|p| rf_win::localized::is_network(p)) || !s.delete_to_bin;
        delete_asks(self.tc_on && s.tc_confirm_ops, device, permanent, s.confirm_delete, rf_win::recycle_settings::windows_asks_before_recycling)
    }

    /// Deletes `paths` the way the selection is deleted (the same question first, the same Status Center work). The sidebar's
    /// folder menu uses it for the folder it was opened on (issue 53).
    pub fn delete_paths(&mut self, paths: Vec<PathBuf>, permanent: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.delete_paths_then(paths, permanent, None, window, cx);
    }

    fn delete_paths_then(&mut self, paths: Vec<PathBuf>, permanent: bool, after: Option<ShellDeleteAfter>, window: &mut Window, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        // (before the question: a share in the list of `\\server` was emptied for good after a "yes" to deleting it)
        if crate::status_center::has_root(&paths) {
            return crate::status_center::root_notice(cx);
        }
        if rf_win::ftp::is_remote(&paths[0]) {
            self.delete_on_ftp(paths, window, cx);
            return;
        }
        // inside an archive: remove the entries from it (always asks: there is no recycle bin).
        // An archive file itself splits as its own root (an empty inner path): that is a plain
        // file to delete (#11: deleting a .zip asked to delete "" from inside it and failed)
        let inside = |p: &PathBuf| crate::archive_view::split_inside(p);
        if let Some((archive, _)) = inside(&paths[0]) {
            let inners: Vec<String> = paths
                .iter()
                .filter_map(|p| inside(p).filter(|(a, _)| *a == archive))
                .map(|(_, i)| i.to_string_lossy().replace('\\', "/"))
                .collect();
            let what = if inners.len() == 1 { format!("\"{}\"", inners[0].rsplit('/').next().unwrap_or_default()) } else { crate::i18n::items(inners.len()) };
            crate::prompt::show(
                t!("Arşivden silinsin mi?"),
                Some(format!("{what} {}", t!("arşivden kalıcı olarak silinecek."))),
                None,
                vec![
                    crate::prompt::Button::new(t!("Sil"), crate::prompt::Kind::Danger, move |_, _, cx| {
                        crate::archive_view::delete_inside(cx, archive.clone(), inners.clone());
                        Ok(())
                    }),
                    crate::prompt::Button::cancel(),
                ],
                window,
                cx,
            );
            return;
        }
        // A WSL drive or a network share has no Recycle Bin: Delete there is a permanent delete, asked with our own question (Windows'
        // engine would ask its own "permanently delete?" instead: two different dialogs for the same thing, Discord 2026-11-23)
        // An item named like a device (`nul`: `rf_win::fileops::device_named`) has no way into the Recycle Bin either, and was not
        // deleted at all. It is deleted for good, and always asked, saying why: the user pressed Delete, not Shift+Delete.
        let device = paths.iter().any(|p| rf_win::fileops::device_named(p));
        let permanent = permanent || device || rf_win::localized::is_network(&paths[0]) || !cx.global::<crate::settings::Settings>().delete_to_bin;
        let ask = delete_asks(false, device, permanent, cx.global::<crate::settings::Settings>().confirm_delete, rf_win::recycle_settings::windows_asks_before_recycling);
        // Total Commander's question (Settings → `tc_confirm_ops`) stands in for the app's own: the items listed, and where they go
        if self.tc_on && cx.global::<crate::settings::Settings>().tc_confirm_ops {
            let listed = paths.clone();
            let after = after.clone();
            crate::tc_confirm::show_delete(&listed, permanent, move |cx| crate::status_center::delete_then(cx, paths.clone(), permanent, after_delete(after.clone())), window, cx);
            return;
        }
        if !ask {
            crate::status_center::delete_then(cx, paths, permanent, after_delete(after));
            return;
        }
        let what = if paths.len() == 1 {
            format!("\"{}\"", rf_core::history::display_name(&paths[0]))
        } else {
            crate::i18n::items(paths.len())
        };
        let (title, msg) = if permanent {
            (t!("Kalıcı olarak silinsin mi?"), format!("{what} {}", t!("geri alınamayacak şekilde silinecek.")))
        } else {
            (t!("Geri dönüşüm kutusuna taşınsın mı?"), format!("{what} {}", t!("geri dönüşüm kutusuna taşınacak.")))
        };
        let msg = if device { format!("{msg} {}", t!("An item named like a Windows device (such as \"nul\") cannot go to the Recycle Bin.")) } else { msg };
        crate::prompt::show(
            title,
            Some(msg),
            None,
            vec![
                crate::prompt::Button::new(t!("Sil"), if permanent { crate::prompt::Kind::Danger } else { crate::prompt::Kind::Primary }, move |_, _, cx| {
                    crate::status_center::delete_then(cx, paths.clone(), permanent, after_delete(after.clone()));
                    Ok(())
                }),
                crate::prompt::Button::cancel(),
            ],
            window,
            cx,
        );
    }

    pub fn create_new(&mut self, folder: bool, window: &mut Window, cx: &mut Context<Self>) {
        // A phone (an MTP device): a folder can be made there by the shell's engine (issue 1615), named first, since items on a
        // device cannot be renamed here yet. A text file still cannot be made there.
        if let rf_core::Location::Shell { parsing, .. } = self.location().clone() {
            if folder {
                self.ask_device_folder(parsing, window, cx);
            } else {
                self.shell_read_only(cx);
            }
            return;
        }
        self.create_new_here(folder, cx);
    }

    /// "New › Folders from a list…": a box for names, one per line, and a folder of each in this folder (issue 2428). Not inside an
    /// archive, on an FTP server or on a device, where New folder works another way.
    pub fn create_many_folders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shell_read_only(cx) {
            return;
        }
        let Some(dir) = self.current_dir() else { return };
        if crate::archive_view::split(&dir).is_some() || rf_win::ftp::is_remote(&dir) {
            return;
        }
        let me = cx.entity().downgrade();
        crate::new_folders::show(
            dir,
            std::rc::Rc::new(move |cx| {
                let _ = me.update(cx, |v, cx| v.refresh(cx));
            }),
            window,
            cx,
        );
    }

    /// "New folder" on a device: its name is asked, then the shell's engine makes it and the list is read again.
    fn ask_device_folder(&mut self, parsing: String, window: &mut Window, cx: &mut Context<Self>) {
        let taken: Vec<String> = self.entries.iter().map(|e| e.name.to_lowercase()).collect();
        let me = cx.entity().downgrade();
        crate::prompt::show(
            t!("Yeni klasör"),
            None,
            Some((t!("Yeni klasör").to_string(), String::new())),
            vec![
                crate::prompt::Button::new(t!("Oluştur"), crate::prompt::Kind::Primary, move |typed, _, cx| {
                    let name = typed.unwrap_or_default().trim().to_string();
                    rf_core::rename::validate(&name).map_err(|e| e.to_string())?;
                    if taken.contains(&name.to_lowercase()) {
                        return Err(t!("Bu adda bir öğe zaten var. Başka bir ad deneyin.").to_string());
                    }
                    let (parsing, made, me) = (parsing.clone(), name.clone(), me.clone());
                    crate::status_center::start_with(
                        cx,
                        t!("Yeni klasör").to_string(),
                        move |_| fileops::new_folder_in_shell(&parsing, &made),
                        Some(Box::new(move |_, cx| {
                            let _ = me.update(cx, |v, cx| v.refresh(cx));
                        })),
                    );
                    Ok(())
                }),
                crate::prompt::Button::cancel(),
            ],
            window,
            cx,
        );
    }

    /// New folder or text file in a folder of the file system (or an archive, or an FTP server), then its rename box.
    pub fn create_new_here(&mut self, folder: bool, cx: &mut Context<Self>) {
        #[cfg(windows)]
        if self.location().cloud_address().is_some() {
            let Some(target) = self.cloud_target() else { return };
            let base = if folder { t!("Yeni klasör") } else { t!("Yeni metin belgesi") }.to_string();
            cloud_edit(cx.entity().downgrade(), target, Edit::Create { base, dir: folder }, cx);
            return;
        }
        if self.shell_read_only(cx) {
            return;
        }
        let Some(dir) = self.current_dir() else { return };
        // discussion 2907: the Settings switch decides whether the new file or folder opens its rename box at once
        let open_rename = crate::settings::starts_rename_after_create(&cx.global::<crate::settings::Settings>());
        // inside an archive: a folder entry, or an empty text file added to it
        if let Some((archive, inner)) = crate::archive_view::split(&dir) {
            let taken: Vec<String> = self.entries.iter().map(|e| e.name.to_string()).collect();
            let inner = inner.to_string_lossy().replace('\\', "/").trim_matches('/').to_string();
            if folder {
                let name = crate::archive_view::unique_name(t!("Yeni klasör"), "", &taken);
                crate::archive_view::mkdir_inside(cx, archive, inner, name.clone());
                self.expect_new_item_listed(name, open_rename);
            } else {
                let name = crate::archive_view::unique_name(t!("Yeni metin belgesi"), ".txt", &taken);
                let tmp = std::env::temp_dir().join(format!("rustyfiles-new-{}", std::process::id()));
                let file = tmp.join(&name);
                if std::fs::create_dir_all(&tmp).and_then(|_| std::fs::write(&file, b"")).is_ok() {
                    crate::archive_view::add_into(cx, archive, std::path::PathBuf::from(inner), vec![file]);
                    self.expect_new_item_listed(name, open_rename);
                }
            }
            return;
        }
        let name = if folder { t!("Yeni klasör") } else { t!("Yeni metin belgesi") }.to_string();
        // on an FTP server: the server makes the folder, an empty file is uploaded (issue 223); then the rename box, as anywhere
        if rf_win::ftp::is_remote(&dir) {
            let taken: Vec<String> = self.entries.iter().map(|e| e.name.to_lowercase()).collect();
            let ext = if folder { "" } else { ".txt" };
            let mut pick = format!("{name}{ext}");
            let mut n = 2;
            while taken.contains(&pick.to_lowercase()) {
                pick = format!("{name} ({n}){ext}");
                n += 1;
            }
            let url = dir.to_string_lossy().replace('\\', "/");
            let task = cx.background_spawn(async move {
                if folder {
                    return rf_win::remote::make_dir(&url, &pick).map(|()| pick);
                }
                // (the listing may be older than the server: a name taken since is passed over, not written over, #1716)
                let mut pick = pick;
                loop {
                    match rf_win::remote::new_file(&url, &pick) {
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 100 => {
                            pick = format!("{name} ({n}){ext}");
                            n += 1;
                        }
                        r => return r.map(|()| pick),
                    }
                }
            });
            cx.spawn(async move |this, cx| {
                match task.await {
                    Ok(pick) => {
                        let _ = this.update(cx, |v, cx| v.expect_new_item(Some(pick), open_rename, cx));
                    }
                    Err(e) => log::warn!("ftp: new item: {e}"),
                }
            })
            .detach();
            return;
        }
        let task = cx.background_spawn(async move {
            if folder { fileops::new_folder(&dir, &name) } else { fileops::new_text_file(&dir, &name) }
        });
        cx.spawn(async move |this, cx| {
            match task.await {
                Ok(path) => {
                    crate::undo::push(crate::undo::UndoOp::Created { path: path.clone() });
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                    let _ = this.update(cx, |v, cx| {
                        v.expect_new_item(name, open_rename, cx);
                    });
                }
                // (issue 1858: a failure said nothing at all, so the click looked dead)
                Err(e) => tell_new_item_failed(e, cx),
            }
        })
        .detach();
    }

    /// "mkdir name" and "touch name" typed in the search: `name` in this folder, with the folders on the way to it (`2026\May`). The
    /// first part of it is selected, also when it was there already.
    pub(crate) fn make_named(&mut self, name: String, folder: bool, cx: &mut Context<Self>) {
        let Some(dir) = self.current_dir() else { return };
        let first = Path::new(&name).components().next().map(|c| c.as_os_str().to_string_lossy().into_owned());
        let task = cx.background_spawn(async move { make_path(&dir, Path::new(&name), folder) });
        cx.spawn(async move |this, cx| {
            let (made, done) = task.await;
            if let Some(path) = made {
                crate::undo::push(crate::undo::UndoOp::Created { path });
            }
            match done {
                Ok(()) => {
                    let _ = this.update(cx, |v, cx| v.expect_new_item(first, false, cx));
                }
                Err(e) => tell_new_item_failed(e, cx),
            }
        })
        .detach();
    }

    /// "Create folder with selection": a new folder here, the selected items moved into it,
    /// then rename the folder inline.
    pub fn folder_with_selection(&mut self, items: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(dir) = self.current_dir() else { return };
        if items.is_empty() {
            return;
        }
        let name = t!("Yeni klasör").to_string();
        let task = cx.background_spawn(async move { fileops::new_folder(&dir, &name) });
        cx.spawn(async move |this, cx| {
            match task.await {
                Ok(folder) => {
                    let name = folder.file_name().map(|n| n.to_string_lossy().into_owned());
                    let _ = this.update(cx, |v, cx| {
                        crate::status_center::transfer(cx, Transfer::Move, items, folder.clone());
                        v.expect_new_item(name, true, cx);
                    });
                }
                Err(e) => tell_new_item_failed(e, cx),
            }
        })
        .detach();
    }
}

/// [`FolderView::make_named`] in a folder no rustyfiles window shows (the desktop, an Explorer window's): whoever shows it lists the new
/// item by itself.
pub(crate) fn make_outside(dir: PathBuf, name: String, folder: bool, cx: &mut App) {
    let task = cx.background_spawn(async move { make_path(&dir, Path::new(&name), folder) });
    cx.spawn(async move |_| {
        let (made, done) = task.await;
        if let Some(path) = made {
            crate::undo::push(crate::undo::UndoOp::Created { path });
        }
        if let Err(e) = done {
            log::warn!("new item: {e:#}");
            // (there may be no window of ours to say it in; the box waits for its OK)
            let text = format!("{}: {}", t!("Yeni öğe oluşturulamadı"), crate::shellless::op_failure_text(&e));
            std::thread::spawn(move || rf_win::single_instance::notice(t!("Yeni"), &text));
        }
    })
    .detach();
}

/// Makes what is missing of `name` in `dir`, its last part a folder or an empty file. The topmost item that was made (undoing it takes the
/// rest along), None when all of it was there; also when a later part could not be made.
fn make_path(dir: &Path, name: &Path, folder: bool) -> (Option<PathBuf>, anyhow::Result<()>) {
    let (mut at, mut made) = (dir.to_path_buf(), None);
    let mut parts = name.components().peekable();
    while let Some(part) = parts.next() {
        let next = at.join(part);
        if !exact(&next).exists() {
            let part = part.as_os_str().to_string_lossy();
            match if folder || parts.peek().is_some() { fileops::new_folder(&at, &part) } else { fileops::new_file(&at, &part) } {
                Ok(new) => made = made.or(Some(new)),
                Err(e) => return (made, Err(e)),
            }
        }
        at = next;
    }
    (made, Ok(()))
}

/// `rename`, and once more when it found the item in use and `let_go` says the preview pane was showing it.
fn again_without_preview(rename: impl Fn() -> anyhow::Result<bool>, let_go: impl FnOnce() -> bool) -> anyhow::Result<bool> {
    match rename() {
        Err(e) if e.is::<rf_win::fileops::InUse>() && let_go() => rename(),
        r => r,
    }
}

#[cfg(test)]
mod make_path_tests {
    // (by name: `gpui::*` brings its own `test`)
    use super::{Path, make_path};

    #[test]
    fn a_typed_path_is_made_with_its_folders_and_what_is_there_stays() {
        let dir = std::env::temp_dir().join(format!("rf-make-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = Path::new("a").join("b").join("notes.md");
        let made = |name: &Path, folder| {
            let (made, done) = make_path(&dir, name, folder);
            done.unwrap();
            made
        };
        assert_eq!(made(&file, false), Some(dir.join("a")));
        std::fs::write(dir.join(&file), "mine").unwrap();
        assert_eq!(made(&file, false), None);
        assert_eq!(std::fs::read_to_string(dir.join(&file)).unwrap(), "mine");
        assert_eq!(made(&Path::new("a").join("c"), true), Some(dir.join("a").join("c")));
        assert!(dir.join("a").join("c").is_dir());
        assert!(make_path(&dir, &file.join("under a file"), true).1.is_err());
        // what was made before the part that could not be is told, for the undo
        #[cfg(windows)]
        {
            let (made, done) = make_path(&dir, &Path::new("new").join("a?b"), true);
            assert_eq!((made, done.is_err()), (Some(dir.join("new")), true));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// A new folder, text file, shortcut or pasted file could not be made: logged, and told in the active window with Windows' reason
/// (issue 1858: "New Folder is not working", nothing happened at all).
pub(crate) fn tell_new_item_failed(e: anyhow::Error, cx: &mut AsyncApp) {
    let text = format!("{}: {}", t!("Yeni öğe oluşturulamadı"), crate::shellless::op_failure_text(&e));
    log::warn!("new item: {e:#}");
    let _ = cx.update(|cx| {
        if let Some(w) = cx.active_window() {
            let _ = w.update(cx, |_, window, cx| crate::prompt::notice(t!("Yeni"), text, window, cx));
        }
    });
}

// Keep the question in the window instead of behind it (issue 30).
fn confirm_extension_change(old: &str, new: &str, dir: bool, window: &mut Window, cx: &mut App) -> Option<oneshot::Receiver<bool>> {
    let ext = |n: &str| std::path::Path::new(n).extension().map(|e| e.to_string_lossy().to_lowercase());
    if cx.global::<crate::settings::Settings>().warn_extension_change && !dir && ext(old).is_some() && ext(old) != ext(new) {
        let msg = t!("Dosya adı uzantısını değiştirirseniz dosya kullanılamaz hale gelebilir. Değiştirmek istediğinizden emin misiniz?").to_string();
        Some(crate::prompt::ask(t!("Dosya adı uzantısı"), msg, window, cx))
    } else {
        None
    }
}

/// Whether the rename box losing the keyboard, or a press outside it, applies the name. Not while the box's own right-click menu is
/// open (text_menu.rs), and not while a question of ours is up in this window: Tab goes on to the next item while the last rename is
/// still under way, and its "In use" or "already exists" window then took the keyboard in the middle of the next name, which was
/// applied half typed.
fn leaving_applies(window: &Window, cx: &App) -> bool {
    !crate::fluent_menu::is_open(cx) && !crate::prompt::is_open_over(window, cx)
}

impl FolderView {

    /// "Flatten folder": every file in the subfolders of `dir` moves up into `dir` (unique
    /// names on collisions), then the emptied subfolders are removed. Asks first.
    pub fn flatten_folder(&mut self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let name = rf_core::history::display_name(&dir);
        crate::prompt::show(
            t!("Klasör düzleştirilsin mi?"),
            Some(format!("{} \"{name}\" {}", t!("Alt klasörlerdeki tüm dosyalar"), t!("içine taşınır ve boş kalan alt klasörler silinir."))),
            None,
            vec![
                crate::prompt::Button::new(t!("Düzleştir"), crate::prompt::Kind::Primary, move |_, _, cx| {
                    let dir = dir.clone();
                    crate::undo::start_rename(cx, format!("{} {name}", t!("Düzleştiriliyor:")), move |t| {
                        let mut rec = Flattened::default();
                        let r = flatten(&dir, t, &mut rec);
                        let moves = rec.moves.clone();
                        if !rec.moves.is_empty() || !rec.removed.is_empty() {
                            crate::undo::push(crate::undo::UndoOp::Flattened { dir: dir.clone(), rec });
                        }
                        (moves, r)
                    });
                    Ok(())
                }),
                crate::prompt::Button::cancel(),
            ],
            window,
            cx,
        );
    }

    pub fn begin_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.location().cloud_address().is_some() {
            #[cfg(windows)]
            if self.cloud_target().is_none() || self.selected.len() > 1 { return }
        } else if self.shell_read_only(cx) {
            return;
        }
        let Some(ei) = self.cursor_entry() else { return };
        let e = self.entry(ei);
        let is_dir = e.is_dir();
        let current = self.name_on_disk(ei);
        let stem_len = name_parts(&current, is_dir).0.len();
        // Extensions hidden: edit only the name and keep the extension (as Explorer does)
        let name = match self.hidden_extension(ei, cx) {
            Some(_) => current[..stem_len].to_string(),
            None => current,
        };
        let sel_end = if is_dir { name.len() } else { stem_len.min(name.len()) };
        // the box holds the name in the isolate the row shows it in (issue 3527: the extension stood on the other side in the box)
        let (name, name_at) = crate::rtl::edit_text(&name);
        let (input, sub) = if self.uses_multiline_rename() {
            let max_rows = self.grid_rename_max_rows();
            let inp = cx.new(|cx| crate::text_menu::rename_area(name, max_rows, window, cx));
            let sub = cx.subscribe_in(&inp, window, |this, state, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    crate::rtl::keep_edit_isolate(state, window, cx);
                }
                InputEvent::PressEnter { .. } => this.commit_rename(window, cx),
                // (not when the box's own right-click menu or a question of ours takes the keyboard, see `leaving_applies`)
                InputEvent::Blur if leaving_applies(window, cx) => this.commit_rename(window, cx),
                _ => {}
            });
            (RenameInput::Multi(inp), sub)
        } else {
            let inp = cx.new(|cx| InputState::new(window, cx).default_value(name));
            let sub = cx.subscribe_in(&inp, window, |this, state, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    crate::rtl::keep_edit_isolate(state, window, cx);
                    // the List column of the item follows the typed name (issue 4639), so the list draws again
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.commit_rename(window, cx),
                // (not when the box's own right-click menu or a question of ours takes the keyboard, see `leaving_applies`)
                InputEvent::Blur if leaving_applies(window, cx) => this.commit_rename(window, cx),
                _ => {}
            });
            (RenameInput::Single(inp), sub)
        };
        input.focus(window, cx);
        input.set_selected_range(name_at..name_at + sel_end, cx);
        self.set_renaming(Some((ei, input)), Some(sub));
        cx.notify();
    }

    /// Applies the name in the rename box, when one is open (a press outside it).
    pub fn commit_rename_if_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.multi.is_some() {
            // (a press in the box's own menu, which lies outside the box, is not a press elsewhere)
            if !crate::fluent_menu::is_open(cx) {
                self.commit_multi_rename(window, cx);
            }
            return;
        }
        if self.renaming.is_some() && leaving_applies(window, cx) {
            self.commit_rename(window, cx);
        }
    }

    pub fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_multi_rename();
        self.set_renaming(None, None);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// The extension (with its dot) that the list hides for this entry, if any. Asked of the item's name on the disk: a rename the
    /// listing has not taken yet changes its extension too (issue 7617).
    pub(crate) fn hidden_extension(&self, ei: u32, cx: &App) -> Option<String> {
        let ext = crate::folder_view::ExtDisplay::from_settings(cx.global::<crate::settings::Settings>());
        let name = self.name_on_disk(ei);
        hidden_ext_of(&name, self.entry(ei).is_dir(), ext)
    }

    pub fn commit_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_rename_quietly(window, cx);
    }

    /// [`commit_rename`](Self::commit_rename), saying whether the name went through without a question or a notice on the screen
    /// (Tab goes on to the next item only then).
    pub(crate) fn commit_rename_quietly(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.multi.is_some() {
            self.commit_multi_rename(window, cx);
            return false;
        }
        let Some((ei, input)) = self.renaming.take() else { return false };
        let typed = crate::rtl::strip_edit_marks(&crate::folder_view::strip_rename_newlines(&input.value(cx))).trim().to_string();
        // characters Windows does not allow: tidied rather than refused, so that what was typed is not lost (issue 370)
        let typed = if cx.global::<crate::settings::Settings>().fix_name_characters { rf_core::rename::tidy_name(&typed) } else { typed };
        let new_name = match self.hidden_extension(ei, cx) {
            Some(ext) if !typed.is_empty() => format!("{typed}{ext}"),
            _ => typed,
        };
        let old = self.name_on_disk(ei);
        self.set_renaming(None, None);
        // the list has the keyboard again from here on: a dialog opened below gives it back to the list when it closes
        window.focus(&self.focus, cx);
        // Explorer's rule, said up front instead of a shell error after the fact
        const INVALID: &[char] = &['\\', '/', ':', '*', '?', '"', '<', '>', '|'];
        if new_name.contains(INVALID) || new_name.ends_with('.') {
            let title = crate::t!("Yeniden adlandır").to_string();
            let msg = format!("{}\n\n{}", new_name, crate::t!("Dosya adı şu karakterleri içeremez: \\ / : * ? \" < > | ve nokta ile bitemez."));
            crate::prompt::notice(title, msg, window, cx);
            cx.notify();
            return false;
        }
        #[cfg(windows)]
        if self.location().cloud_address().is_some() {
            cx.notify();
            let Some(target) = self.cloud_target() else { return false };
            if new_name.is_empty() || new_name == old { return true }
            let dir = self.entry(ei).is_dir();
            let confirm = confirm_extension_change(&old, &new_name, dir, window, cx);
            cx.spawn(async move |this, cx| {
                if let Some(reply) = confirm && !reply.await.unwrap_or(false) { return }
                let edit = Edit::Rename { old, new: new_name, dir };
                let _ = cx.update(|cx| cloud_edit(this, target, edit, cx));
            }).detach();
            return false;
        }
        // Inside an archive: rewrite the archive with the new name. An archive file ITSELF splits as its own root, with an empty
        // inner path, and is a plain file to rename (issue 36: "after zip something, I couldn't rename the .zip", with "not found"
        // in the Status Center: the .zip was asked to rename "" inside itself. The same mistake as issue 11's delete).
        if !new_name.is_empty() && new_name != old {
            let from_path = self.parent_of(ei).map(|d| d.join(&old));
            if let Some((archive, inner)) = from_path.as_deref().and_then(crate::archive_view::split_inside) {
                let inner = inner.to_string_lossy().replace('\\', "/");
                crate::archive_view::rename_inside(cx, archive, inner, new_name.clone());
                self.set_reselect(new_name);
                cx.notify();
                return true;
            }
        }
        // still being copied here: the copy would go on under the old name (issue 297)
        if !new_name.is_empty() && new_name != old && self.parent_of(ei).is_some_and(|d| crate::status_center::still_arriving(&d.join(&old))) {
            let msg = format!("{old}\n\n{}", crate::t!("Bu öğe hâlâ kopyalanıyor. Kopyalama bitince yeniden adlandırın."));
            crate::prompt::notice(crate::t!("Yeniden adlandır").to_string(), msg, window, cx);
            cx.notify();
            return false;
        }
        let mut quiet = true;
        if !new_name.is_empty() && new_name != old {
            if let Some(dir) = self.parent_of(ei).map(|d| d.to_path_buf()) {
                // (`old` is another name than the listed one after a rename the listing has not taken yet)
                let from = if old == *self.entry(ei).name { self.entry(ei).path_in(&dir) } else { dir.join(&old) };
                let is_dir = self.entry(ei).is_dir();
                let prev_renamed = self.renamed_overlay();
                self.set_reselect_renamed(new_name.clone());
                // (the row shows the new name at once, not the old one until the watcher has seen the rename)
                self.show_renamed(&old, &new_name);
                let confirm_rx = confirm_extension_change(&old, &new_name, is_dir, window, cx);
                quiet = confirm_rx.is_none();
                let handle = window.window_handle();
                let (f2, n2) = (from.clone(), new_name.clone());
                cx.spawn(async move |this, cx| {
                    if let Some(r) = confirm_rx {
                        if !r.await.unwrap_or(false) {
                            let _ = this.update(cx, |v, cx| v.rename_failed(prev_renamed.clone(), cx));
                            return;
                        }
                    }
                    // Another item already has that name: a free one is offered, instead of the shell's "parameter is incorrect".
                    let Some(settled) = settle_taken_name(&f2, n2.clone(), is_dir, handle, cx).await else {
                        let _ = this.update(cx, |v, cx| v.rename_failed(prev_renamed.clone(), cx));
                        return;
                    };
                    let to = f2.with_file_name(&settled);
                    if settled != n2 {
                        let _ = this.update(cx, |v, cx| {
                            v.show_renamed(&n2, &settled);
                            // (after Tab the box is on the next item, which stays the selected one)
                            if v.renaming.is_none() {
                                v.set_reselect_renamed(settled.clone());
                            }
                            cx.notify();
                        });
                    }
                    let n2 = settled;
                    // a folder that is renamed: nothing of ours may hold one under it (issue 1236; see `workspace::release_paths`)
                    let _ = cx.update(|cx| crate::workspace::release_paths(std::slice::from_ref(&f2), cx));
                    let ftp = rf_win::ftp::is_remote(&f2);
                    let result = loop {
                        let (tx, rx) = oneshot::channel::<anyhow::Result<bool>>();
                        let (f3, n3) = (f2.clone(), n2.clone());
                        bg("rename", move || {
                            // (an FTP server's item: the server renames it, issue 223)
                            let r = if ftp {
                                rf_win::remote::rename(&f3.to_string_lossy(), &n3).map(|()| true).map_err(Into::into)
                            } else {
                                // (the preview pane can be what holds it, as for a delete, issue 8239)
                                again_without_preview(
                                    || fileops::rename(&f3, &n3),
                                    || rf_win::preview_host::release_paths(std::slice::from_ref(&f3), std::time::Duration::from_secs(2)),
                                )
                            };
                            let _ = tx.send(r);
                            Ok(true)
                        });
                        let r = rx.await;
                        // another program holds it: our own "in use" window (it was Windows' own), see `settle_in_use`
                        if matches!(&r, Ok(Err(e)) if e.is::<fileops::InUse>())
                            && settle_in_use(vec![f2.clone()], crate::t!("Başka bir programda açık olduğu için yeniden adlandırılamıyor."), false, handle, cx).await
                        {
                            continue;
                        }
                        break r;
                    };
                    match result {
                        Ok(Ok(true)) if ftp => {
                            // nothing watches a server: the list is read again
                            let _ = this.update(cx, |v, cx| v.refresh(cx));
                        }
                        Ok(Ok(true)) => {
                            crate::undo::push(crate::undo::UndoOp::Renamed { from: from.clone(), to: to.clone() });
                            let _ = cx.update(|cx| {
                                crate::tags::update(cx, |t| t.moved(&from, &to));
                                // a pinned folder renamed in the list: its pin follows it
                                crate::places::pins_follow(cx, &from, Some(&to));
                            });
                            // the watcher did not bring the new name within half a second: read the folder again (issue 7617)
                            cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
                            let _ = this.update(cx, |v, cx| v.reread_if_renamed(cx));
                        }
                        other => {
                            if let Ok(Err(e)) = other {
                                log::warn!("rename: {e:#}");
                            }
                            // nothing to wait for
                            let _ = this.update(cx, |v, cx| v.rename_failed(prev_renamed.clone(), cx));
                        }
                    }
                })
                .detach();
            }
        }
        cx.notify();
        quiet
    }

    /// The classic Explorer context menu (Shift+right-click) for the selection or background.
    /// The folder a menu works in: the open folder, or, in a tag's view, which has none of its own (issue 469: right-clicking an item
    /// there did nothing), the first item's folder.
    pub(crate) fn menu_dir(&self, items: &[PathBuf]) -> Option<PathBuf> {
        self.current_dir().or_else(|| items.first().and_then(|p| p.parent()).map(|p| p.to_path_buf()))
    }

    pub fn show_native_menu(&mut self, background: bool, window: &mut Window, cx: &mut Context<Self>) {
        let items = if background { Vec::new() } else { self.selection_paths() };
        let Some(dir) = self.menu_dir(&items) else { return };
        let background = background || items.is_empty();
        // From the listing, not the disk: a stat here could hang on an offline network path.
        let single_dir = items.len() == 1 && self.selected_is_single_dir();
        let tag_view_id = if let rf_core::Location::Tag(id) = self.location().clone() {
            Some(id)
        } else {
            None
        };
        let item = |id: u32, label: &str| ExtraItem { id, label: label.to_string(), enabled: true };
        let keys = |label: &str, built_in: &str| crate::keymap_editor::native_label(label, built_in, cx);
        let shares = self.lists_shares();
        let extra: Vec<ExtraItem> = if background {
            vec![
                // (Explorer's own Refresh row is its view's, not the folder's: the shell's menu for a folder's background comes
                // without it, so with "Always the classic Windows menu" on there was no Refresh in any folder, issue 3696)
                item(MENU_REFRESH, &keys(t!("Yenile\tCtrl+R"), "Ctrl+R")),
                ExtraItem { enabled: !shares, ..item(MENU_NEW_FOLDER, &keys(t!("Yeni klasör\tCtrl+Shift+N"), "Ctrl+Shift+N")) },
                ExtraItem { enabled: !shares, ..item(MENU_NEW_TEXT, t!("Yeni metin belgesi")) },
                ExtraItem { id: MENU_PASTE, label: keys(t!("Yapıştır\tCtrl+V"), "Ctrl+V"), enabled: !shares && (cloud_clipboard() || crate::archive_view::can_paste()) },
                item(MENU_TERMINAL, crate::ctx_menu::terminal_labels().0),
                item(MENU_TERMINAL_ADMIN, crate::ctx_menu::terminal_labels().1),
                item(MENU_COPY_PATH, t!("Yolu kopyala")),
                item(MENU_COPY_NAME, t!("Adı kopyala")),
            ]
        } else {
            let mut v = Vec::new();
            if self.is_search() && items.len() == 1 {
                v.push(item(MENU_OPEN_LOCATION, t!("Dosya konumunu aç")));
            }
            if single_dir {
                v.push(item(MENU_NEW_TAB, t!("Yeni sekmede aç")));
                v.push(item(MENU_PIN, t!("Kenar çubuğuna sabitle")));
                v.push(item(MENU_TERMINAL, crate::ctx_menu::terminal_labels().0));
                v.push(item(MENU_TERMINAL_ADMIN, crate::ctx_menu::terminal_labels().1));
            }
            v.push(item(MENU_COPY_PATH, &keys(t!("Yolu kopyala\tCtrl+Shift+C"), "Ctrl+Shift+C")));
            v.push(item(MENU_COPY_NAME, t!("Adı kopyala")));
            if !single_dir {
                v.push(item(MENU_COPY_STEM, t!("Adı uzantısız kopyala")));
            }
            if !self.is_search() && crate::bulk_rename::can_bulk_rename(&items) {
                v.push(item(MENU_BULK_RENAME, &keys(t!("Toplu yeniden adlandır…\tF2"), "F2")));
            }
            if !items.is_empty() && items.iter().all(|p| rf_archive::is_supported(p)) {
                v.push(item(MENU_EXTRACT_HERE, t!("Buraya çıkar")));
                v.push(item(MENU_EXTRACT_SMART, t!("Akıllı çıkar")));
                if items.len() == 1 {
                    v.push(item(MENU_EXTRACT_TO, &format!("{} {}{}", t!("Klasöre çıkar:"), rf_archive::own_dir_name(&items[0]), std::path::MAIN_SEPARATOR)));
                } else {
                    v.push(item(MENU_EXTRACT_TO, t!("Her birini kendi klasörüne çıkar")));
                }
                v.push(item(MENU_EXTRACT_PICK, t!("Şuraya çıkar…")));
            }
            // a .torrent file, with HyperDownload installed, as in our menu (issue 641)
            if items.len() == 1
                && items[0].extension().is_some_and(|e| e.eq_ignore_ascii_case("torrent"))
                && items[0].is_file()
                && crate::addons::installed(crate::hyperdownload::ID).is_some()
            {
                v.push(item(MENU_HYPERDOWNLOAD, t!("hyperdownload ile indir")));
            }
            v.push(item(MENU_ZIP, t!("ZIP olarak sıkıştır")));
            v.push(item(MENU_7Z, t!("7z olarak sıkıştır")));
            v.push(item(MENU_TAGS, t!("Etiketle…")));
            if tag_view_id.is_some() {
                v.push(item(MENU_REMOVE_TAG, t!("Etiketi kaldır")));
            } else if cx.global::<crate::tags::Tags>().0.any_tagged(&items) {
                v.push(item(MENU_CLEAR_TAGS, t!("Tüm etiketleri kaldır")));
            }
            v.push(item(MENU_SHELF, &keys(t!("Rafa ekle\tCtrl+Shift+S"), "Ctrl+Shift+S")));
            // as in our own menu, where it is a submenu (issue 1074: "Send with Ferry" was missing with "Always the classic
            // Windows menu" on); here it opens a second menu with the devices, as "Tag…" does
            if crate::ferry::running(cx) && !items.iter().any(|p| crate::archive_view::split(p).is_some() && !p.exists()) {
                v.push(item(MENU_FERRY, t!("Ferry ile gönder")));
            }
            if self.dual {
                if single_dir {
                    v.push(item(MENU_OTHER_OPEN, t!("Diğer panelde aç")));
                }
                v.push(item(MENU_OTHER_COPY, t!("Diğer panele kopyala")));
                v.push(item(MENU_OTHER_MOVE, t!("Diğer panele taşı")));
            }
            v
        };
        let target_dir = if single_dir { items[0].clone() } else { dir.clone() };
        let mut extra = extra;
        // the rows switched off in Settings › Context menu stay off here too (issue 620)
        let mp = cx.global::<crate::settings::Settings>().menu.clone();
        extra.retain(|i| classic_extra_shown(i.id, background, &mp));
        let hidden = crate::ctx_menu::native_hidden_filter(&mp, &items, &dir);
        // (no terminal rows where no terminal can start, as in the right-click menu)
        if !crate::ctx_menu::can_open_terminal(&target_dir) {
            extra.retain(|i| i.id != MENU_TERMINAL && i.id != MENU_TERMINAL_ADMIN);
        }
        let tag_items = items.clone();
        let paste_dir_ui = dir.clone();
        let (tx, rx) = oneshot::channel::<(MenuOutcome, Option<(Vec<PathBuf>, Transfer)>, Option<rf_core::touched::Touched>)>();
        let shell_dir = dir.clone();
        // (until the menu is answered: see `native_menu`)
        self.native_menu = true;
        cx.notify();
        // Read Shift here: the shell thread has its own input state.
        #[cfg(windows)]
        let extended = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
        #[cfg(not(windows))]
        let extended = false;
        rf_win::sta::run(move |owner| {
            #[cfg(windows)]
            let pos = {
                let mut pt = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                }
                (pt.x, pt.y)
            };
            #[cfg(not(windows))]
            let pos = (0, 0);
            let r = if background {
                rf_win::ctxmenu::show_for_background(owner, &dir, pos, extended, &extra, hidden.as_deref())
            } else {
                rf_win::ctxmenu::show_for_items(owner, &items, pos, extended, &extra, hidden.as_deref())
            };
            let r = r.unwrap_or_else(|e| {
                log::warn!("context menu: {e:#}");
                MenuOutcome::Dismissed
            });
            // Read the clipboard right here on the shell thread; the UI starts the transfer.
            let clip = if r == MenuOutcome::Custom(MENU_PASTE) {
                cloud_paste().or_else(|| rf_win::clipboard::get_files(owner).ok().flatten())
            } else {
                None
            };
            // A command of Windows' own (a deletion, a new item) changes the folder behind our back: where no change notice comes (a
            // WSL distribution's folder, many network drives) the panes showing it are read again (asked here, off the UI thread).
            let touched = matches!(r, MenuOutcome::Invoked(_) | MenuOutcome::NewFile(_)).then(|| crate::status_center::within(&[shell_dir]));
            let _ = tx.send((r, clip, touched));
        });
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let (outcome, clip, touched) = rx.await.unwrap_or((MenuOutcome::Dismissed, None, None));
            if let Some(t) = &touched {
                cx.update(|cx| crate::workspace::reread_touched(t, cx));
            }
            let _ = this.update(cx, |v, cx| {
                v.native_menu = false;
                cx.notify();
            });
            // The menu is shown for the shell thread's own window, brought to the front for it, and that window stays in front after
            // the menu closes. The rename box would then open in an inactive window, with no selection and no caret.
            if classic_outcome_opens_rename(&outcome) {
                let _ = handle.update(cx, |_, window, _| {
                    if !window.is_window_active() {
                        window.activate_window();
                    }
                });
            }
            let _ = this.update(cx, |v, cx| match outcome {
                MenuOutcome::Custom(MENU_PASTE) => {
                    if let Some((paths, kind)) = clip {
                        crate::status_center::transfer_paste(cx, handle, kind, paths, paste_dir_ui.clone(), |_, _| {});
                    } else if rf_win::vfiles::clipboard_has() {
                        crate::status_center::paste_virtual_with_owner(cx, Some(handle), paste_dir_ui.clone(), |_, _| {});
                    }
                }
                MenuOutcome::Rename => {
                    v.request_rename();
                    cx.notify();
                }
                MenuOutcome::OpenLocation(target) => v.show_location(&target, cx),
                MenuOutcome::Custom(MENU_REFRESH) => v.refresh(cx),
                MenuOutcome::Custom(MENU_NEW_FOLDER) | MenuOutcome::NewFolder => v.create_new_here(true, cx),
                MenuOutcome::Custom(MENU_NEW_TEXT) => v.create_new_here(false, cx),
                // (Windows made the file, New > Text Document or another type: it is selected and, with "Rename a new item right
                // away" on, its name box opens, as for a new folder; issue 2544)
                MenuOutcome::NewFile(path) => {
                    let open_rename = crate::settings::starts_rename_after_create(cx.global::<crate::settings::Settings>());
                    v.expect_new_item(path.file_name().map(|n| n.to_string_lossy().into_owned()), open_rename, cx);
                }
                MenuOutcome::Custom(MENU_COPY_PATH) => v.copy_path(cx),
                MenuOutcome::Custom(MENU_COPY_NAME) if background => copy_folder_name(&paste_dir_ui, cx),
                MenuOutcome::Custom(MENU_COPY_NAME) => v.copy_names(false, cx),
                MenuOutcome::Custom(MENU_COPY_STEM) => v.copy_names(true, cx),
                MenuOutcome::Custom(MENU_TERMINAL) => crate::ctx_menu::open_terminal(target_dir.clone()),
                MenuOutcome::Custom(MENU_TERMINAL_ADMIN) => crate::ctx_menu::open_terminal_admin(target_dir.clone()),
                MenuOutcome::Custom(MENU_NEW_TAB) => {
                    cx.emit(crate::folder_view::FolderEvent::OpenInNewTab(rf_core::Location::Path(target_dir.clone())))
                }
                MenuOutcome::Custom(MENU_PIN) => v.pin(target_dir.clone(), cx),
                MenuOutcome::Custom(id @ (MENU_EXTRACT_HERE | MENU_EXTRACT_TO | MENU_EXTRACT_SMART)) => {
                    use crate::status_center::ExtractTo;
                    let to = match id {
                        MENU_EXTRACT_HERE => ExtractTo::Here,
                        MENU_EXTRACT_TO => ExtractTo::Named,
                        _ => ExtractTo::Smart,
                    };
                    crate::status_center::extract_to(cx, tag_items.clone(), to);
                }
                MenuOutcome::Custom(MENU_EXTRACT_PICK) => crate::status_center::extract_pick(cx, tag_items.clone()),
                MenuOutcome::Custom(MENU_HYPERDOWNLOAD) => {
                    if let Some(file) = tag_items.first() {
                        let dir = file.parent().map(|d| d.to_path_buf()).unwrap_or_default();
                        crate::hyperdownload::download_torrent(file.clone(), dir, cx)
                    }
                }
                MenuOutcome::Custom(id @ (MENU_ZIP | MENU_7Z)) => {
                    let format = if id == MENU_ZIP { rf_archive::Format::Zip } else { rf_archive::Format::SevenZ };
                    if let Some(first) = tag_items.first() {
                        let dir = first.parent().map(|p| p.to_path_buf()).unwrap_or_default();
                        let stem = if tag_items.len() == 1 {
                            first.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| t!("Arşiv").into())
                        } else if dir.file_name().is_none() {
                            // (a drive's root has no name of its own: "A:" made a bare ".zip", issue 5380, as in ctx_menu::archive_stem)
                            t!("Arşiv").into()
                        } else {
                            rf_core::history::display_name(&dir)
                        };
                        let dest = dir.join(format!("{stem}.{}", format.extension()));
                        crate::status_center::compress(cx, tag_items.clone(), dest, format);
                    }
                }
                MenuOutcome::Custom(MENU_TAGS) => v.tag_menu(tag_items.clone(), cx),
                MenuOutcome::Custom(MENU_REMOVE_TAG) => {
                    if let Some(id) = tag_view_id {
                        crate::tags::update(cx, |t| {
                            let on: Vec<PathBuf> =
                                tag_items.iter().filter(|p| t.has(p, id)).cloned().collect();
                            t.toggle(&on, id);
                        });
                    }
                }
                MenuOutcome::Custom(MENU_CLEAR_TAGS) => {
                    crate::tags::update(cx, |t| t.clear(&tag_items));
                    cx.notify();
                }
                MenuOutcome::Custom(MENU_FERRY) => v.ferry_menu(tag_items.clone(), cx),
                MenuOutcome::Custom(MENU_SHELF) => cx.emit(crate::folder_view::FolderEvent::AddToShelf(tag_items.clone())),
                MenuOutcome::Custom(MENU_OTHER_OPEN) => {
                    cx.emit(crate::folder_view::FolderEvent::OpenInOtherPane(rf_core::Location::Path(target_dir.clone())))
                }
                MenuOutcome::Custom(id @ (MENU_OTHER_COPY | MENU_OTHER_MOVE)) => {
                    let kind = if id == MENU_OTHER_COPY { Transfer::Copy } else { Transfer::Move };
                    cx.emit(crate::folder_view::FolderEvent::ToOtherPane(kind, tag_items.clone()))
                }
                MenuOutcome::Custom(MENU_BULK_RENAME) => cx.emit(crate::folder_view::FolderEvent::BulkRename(tag_items.clone())),
                MenuOutcome::Custom(MENU_OPEN_LOCATION) => {
                    if let Some(p) = tag_items.first() {
                        if let (Some(parent), Some(name)) = (p.parent(), p.file_name()) {
                            v.set_reselect(name.to_string_lossy().into_owned());
                            v.navigate(rf_core::Location::Path(parent.to_path_buf()), cx);
                        }
                    }
                }
                _ => {}
            });
        })
        .detach();
    }

    #[cfg(windows)]
    pub(crate) fn open_cloud_files(&self, items: &[u32], cx: &mut Context<Self>) {
        let Some((generation, folder)) = self.cloud_target() else { return };
        let files: Vec<_> = items.iter().filter_map(|&i| {
            let entry = self.entries.get(i as usize).filter(|e| !e.is_dir())?;
            folder.child(&entry.name)
        }).collect();
        if files.is_empty() { return; }
        let sort = self.sort;
        let view = cx.entity().downgrade();
        crate::hyperdrive::transfer::temp::tracked(generation, files, cx, move |result, cx| {
            let Some(mut copies) = result else { return };
            let Some(view) = view.upgrade() else { return };
            if view.read(cx).cloud_target() != Some((generation, folder)) { return; }
            std::thread::spawn(move || {
                if crate::hyperdrive::transfer::generation() != Some(generation) { return; }
                copies.retain();
                if copies.paths.len() == 1 {
                    if rf_win::openrules::open_in_order(&copies.paths[0], sort.key, sort.dir == rf_core::SortDir::Asc).is_err() {
                        log::warn!("hyperdrive: could not open the downloaded file");
                    }
                } else {
                    rf_win::openrules::open_many(std::mem::take(&mut copies.paths), sort);
                }
            });
        });
    }

    #[cfg(windows)]
    fn drag_cloud_files(&self, grabbed: u32, window: &mut Window, cx: &mut Context<Self>) {
        use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
        let Some((generation, folder)) = self.cloud_target() else { return };
        let Some(button) = rf_win::dnd::held_drag_button() else { return };
        let items = self.cloud_selection();
        if items.iter().any(|(_, dir)| *dir) {
            crate::prompt::notice(t!("hyperdrive dosya aktarımı"), t!("Klasörleri aktarmak için Kopyala ve Yapıştır komutlarını kullanın.").to_string(), window, cx);
            return;
        }
        let Some(entry) = self.entries.get(grabbed as usize) else { return };
        let Some(first) = folder.child(&entry.name) else { return };
        let files: Vec<_> = items.into_iter().filter_map(|(name, _)| folder.child(&name)).collect();
        if !files.contains(&first) { return; }
        let files = from_grabbed(files, Some(&first));
        let ui_thread = unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
            windows::Win32::System::Threading::GetCurrentThreadId()
        };
        let finished = Arc::new(AtomicBool::new(false));
        let done = finished.clone();
        let cancel = crate::hyperdrive::transfer::temp::tracked(generation, files, cx, move |result, _| {
            done.store(true, Ordering::Relaxed);
            let Some(mut copies) = result else { return };
            // The first drag waits for the STA's hidden window to be created.
            std::thread::spawn(move || rf_win::sta::run_drag(move |owner| {
                if crate::hyperdrive::transfer::generation() != Some(generation) || !rf_win::dnd::drag_button_down(button) { return; }
                match rf_win::dnd::drag_downloads(owner, ui_thread, &copies.paths, button) {
                    Ok(effect) if effect.0 != 0 => copies.retain(),
                    Ok(_) => {}
                    Err(_) => log::warn!("hyperdrive: could not drag downloaded files"),
                }
            }));
        });
        if let Some(cancel) = cancel {
            // A release over another window never reaches our mouse-up handler.
            cx.spawn(async move |_, cx| {
                while !finished.load(Ordering::Relaxed) && !cancel.load(Ordering::Relaxed) {
                    if !rf_win::dnd::drag_button_down(button) {
                        cancel.store(true, Ordering::Relaxed);
                        break;
                    }
                    cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
                }
            }).detach();
        }
    }

    /// Starts an OLE drag of the selection (to Explorer, the desktop, another tab…). `grabbed`: the entry the press was on.
    pub fn start_drag_out(&mut self, grabbed: u32, _window: &mut Window, _cx: &mut Context<Self>) {
        #[cfg(windows)]
        if self.location().cloud_address().is_some() {
            return self.drag_cloud_files(grabbed, _window, _cx);
        }
        let items = from_grabbed(self.selection_paths(), self.path_of(grabbed).as_ref());
        // Members of an archive: Windows' own ZIP folder would hand them over as virtual files, which our windows (and many programs)
        // cannot take, so a drop on the sidebar did nothing. Up to a size they are extracted first and dragged as real files, as WinRAR
        // and 7-Zip do; dropping them anywhere then copies them there. Larger ones are extracted only once they are dropped on one of our
        // windows (issue 5153).
        if items.iter().any(|p| crate::archive_view::split(p).is_some() && !p.exists()) {
            let bytes: u64 = self.selected.iter().filter_map(|&i| self.entries.get(i as usize)).map(|e| e.size).sum();
            if bytes <= DRAG_EXTRACT_MAX {
                drag_archive_items_out(items);
            } else {
                drag_large_archive_items_out(items);
            }
            return;
        }
        // An FTP server's items: Windows' FTP folder hands them over as virtual files too (and our own windows take none), so up to
        // the same size they are downloaded first and dragged as real files that may only be copied (issue 223).
        if items.first().is_some_and(|p| rf_win::ftp::is_remote(p)) {
            let bytes: u64 = self.selected.iter().filter_map(|&i| self.entries.get(i as usize)).map(|e| e.size).sum();
            if bytes <= DRAG_EXTRACT_MAX {
                drag_ftp_items_out(self.ftp_items(&items));
                return;
            }
        }
        drag_paths_out(items);
    }
}

/// `items` in the order a drag hands them over: from the grabbed one to the end, then the ones before it. Explorer does the same, and
/// a program that plays or opens what is dropped starts with the first (discussion 4612).
pub(crate) fn from_grabbed<T: PartialEq>(mut items: Vec<T>, grabbed: Option<&T>) -> Vec<T> {
    if let Some(at) = grabbed.and_then(|g| items.iter().position(|i| i == g)) {
        items.rotate_left(at);
    }
    items
}

/// [`drag_paths_out`] for items of an FTP server: downloaded on a thread of their own into a temp folder first, then dragged as real
/// files that may only be copied.
fn drag_ftp_items_out(items: Vec<(String, bool)>) {
    #[cfg(windows)]
    let ui_thread = unsafe {
        let tid = windows::Win32::System::Threading::GetCurrentThreadId();
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
        tid
    };
    #[cfg(not(windows))]
    let ui_thread = 0u32;
    std::thread::spawn(move || {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let dest = crate::archive_view::temp_root().join(format!("ftp-{stamp:x}"));
        // (an item whose name Windows cannot use, or that differs from another only in case, is left out of the drag, #1716)
        let real: std::io::Result<Vec<PathBuf>> = std::fs::create_dir_all(&dest).and_then(|()| {
            items
                .iter()
                .filter_map(|(url, is_dir)| match rf_win::remote::download_into(url, *is_dir, &dest) {
                    Err(e) if matches!(e.kind(), std::io::ErrorKind::InvalidInput | std::io::ErrorKind::AlreadyExists) => {
                        log::info!("drag: left out: {e}");
                        None
                    }
                    r => Some(r),
                })
                .collect()
        });
        let real = match real {
            Ok(r) => r,
            Err(e) => {
                log::warn!("drag: could not download from the server: {e}");
                return;
            }
        };
        // (a program they are dropped on may open them where they are, and save there)
        crate::archive_view::note_as_made(&dest);
        rf_win::sta::run_drag(move |owner| {
            if let Err(e) = rf_win::dnd::drag_out_copy_only(owner, ui_thread, &real) {
                log::warn!("drag: {e:#}");
            }
        });
    });
}

/// The most a drag out of an archive extracts before anyone wants the files; of a larger selection, other programs get what Windows'
/// own folder for the archive hands out ([`drag_large_archive_items_out`]).
const DRAG_EXTRACT_MAX: u64 = 256 << 20;

/// [`drag_paths_out`] for members of an archive: extracted on a thread of their own first (the window does not wait), then dragged
/// as real files that may only be copied. A button let go before the extraction ended starts no drag (see `rf_win::dnd::drag_out`).
/// What the clipboard held when it had no files: text, or a picture.
type Pasted = rf_win::clipboard::Content;

/// "Yapıştırılan resim 2026-12-08 143005": the base name of a pasted file, with the time it was pasted (so two pastes do not meet in
/// one name; `fileops::unique_name` adds " (2)" when even that is taken).
fn pasted_stem(what: &str, now: chrono::NaiveDateTime) -> String {
    format!("{what} {}", now.format("%Y-%m-%d %H%M%S"))
}

/// Encodes a pasted picture in the format Settings names (issue 2795): PNG as before, JPG (RGB8: JPEG has no alpha) and
/// lossless WebP. A picture the clipboard already held as a PNG is decoded first when another format is asked.
fn encode_pasted_image(img: &image::RgbaImage, format: crate::settings::PasteImageFormat) -> anyhow::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    match format {
        crate::settings::PasteImageFormat::Png => img.write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png)?,
        crate::settings::PasteImageFormat::Jpeg => {
            // a JPEG has no transparency: the picture is laid on white, as Paint does (to_rgb8 alone would keep the colour hidden under
            // a clear pixel)
            let mut flat = image::DynamicImage::ImageRgba8(img.clone()).to_rgb8();
            for (p, src) in flat.pixels_mut().zip(img.pixels()) {
                for c in 0..3 {
                    let a = u16::from(src.0[3]);
                    p.0[c] = ((u16::from(src.0[c]) * a + 255 * (255 - a)) / 255) as u8;
                }
            }
            flat.write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Jpeg)?
        }
        crate::settings::PasteImageFormat::Webp => img.write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::WebP)?,
    }
    Ok(bytes)
}

/// Writes the clipboard's text or picture into `dir` as a new file ("Yapıştırılan metin ....txt", "Yapıştırılan resim ....png"; a
/// picture is saved in the format Settings names, PNG unless it says otherwise), then selects it with its rename box open, as a new
/// file is.
fn paste_as_file(what: Pasted, dir: PathBuf, view: WeakEntity<FolderView>, cx: &mut App) {
    let task = write_pasted(what, dir, cx);
    cx.spawn(async move |cx| match task.await {
        Ok(path) => {
            crate::undo::push(crate::undo::UndoOp::Created { path: path.clone() });
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
            let _ = view.update(cx, |v, cx| v.expect_new_item(name, true, cx));
        }
        Err(e) => tell_new_item_failed(e, cx),
    })
    .detach();
}

/// The file [`paste_as_file`] makes of the clipboard's text or picture, written on a background thread: its path. The desktop
/// pastes the same way (`shell/desktop/operations.rs`).
pub(crate) fn write_pasted(what: Pasted, dir: PathBuf, cx: &App) -> Task<anyhow::Result<PathBuf>> {
    let format = cx.global::<crate::settings::Settings>().paste_image_format;
    cx.background_spawn(async move {
        let (label, ext, bytes) = match what {
            Pasted::Text(t) => (t!("Yapıştırılan metin"), ".txt", t.into_bytes()),
            Pasted::Png(png) if format == crate::settings::PasteImageFormat::Png => (t!("Yapıştırılan resim"), ".png", png),
            Pasted::Png(png) => {
                let img = image::load_from_memory(&png)?.into_rgba8();
                (t!("Yapıştırılan resim"), format.ext(), encode_pasted_image(&img, format)?)
            }
            Pasted::Rgba { w, h, rgba } => {
                let img = image::RgbaImage::from_raw(w, h, rgba).ok_or_else(|| anyhow::anyhow!("picture size"))?;
                (t!("Yapıştırılan resim"), format.ext(), encode_pasted_image(&img, format)?)
            }
        };
        let stem = pasted_stem(label, chrono::Local::now().naive_local());
        let path = fileops::unique_name(&dir, &stem, ext);
        std::fs::OpenOptions::new().write(true).create_new(true).open(exact(&path)).and_then(|mut f| std::io::Write::write_all(&mut f, &bytes))?;
        anyhow::Ok(path)
    })
}

pub(crate) fn drag_archive_items_out(items: Vec<PathBuf>) {
    drag_archive_items_out_then(items, || {});
}

/// [`drag_archive_items_out`], then `ended` on the drag's thread once the drag is over.
pub(crate) fn drag_archive_items_out_then(items: Vec<PathBuf>, ended: impl FnOnce() + Send + 'static) {
    #[cfg(windows)]
    let ui_thread = unsafe {
        let tid = windows::Win32::System::Threading::GetCurrentThreadId();
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
        tid
    };
    #[cfg(not(windows))]
    let ui_thread = 0u32;
    rf_win::dnd::drag_asked();
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (members, stop) = (items.clone(), cancel.clone());
    let handle = std::thread::spawn(move || {
        // The same members dragged again take the copies the last drag made while the archive is unchanged (issue 7116), so a
        // drag let go without a drop does not extract the whole selection again into another temp folder.
        let copies = match crate::archive_view::dragged_copies(&items) {
            Some(copies) => Ok(copies),
            None => crate::archive_view::extract_items(&items, &|| stop.load(std::sync::atomic::Ordering::Relaxed), &mut |_| {}),
        };
        // (so a drop of the copies back into the folder they came from is known: see `workspace::drop_files_then`)
        if let Ok(c) = &copies {
            crate::archive_view::note_dragged(&items, c);
        }
        copies
    });
    rf_win::sta::run_drag(move |owner| {
        if let Err(e) = rf_win::dnd::drag_out_deferred(owner, ui_thread, members, handle, cancel) {
            log::warn!("drag: {e:#}");
        }
        ended();
    });
}

/// [`drag_archive_items_out`] for more than [`DRAG_EXTRACT_MAX`]: nothing is extracted before the drop (`rf_win::dnd::drag_out_large`).
fn drag_large_archive_items_out(items: Vec<PathBuf>) {
    #[cfg(windows)]
    let ui_thread = unsafe {
        let tid = windows::Win32::System::Threading::GetCurrentThreadId();
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
        tid
    };
    #[cfg(not(windows))]
    let ui_thread = 0u32;
    rf_win::dnd::drag_asked();
    rf_win::sta::run_drag(move |owner| {
        if let Err(e) = rf_win::dnd::drag_out_large(owner, ui_thread, items) {
            log::warn!("drag: {e:#}");
        }
    });
}

/// An OLE drag of `items` out of the window (the selection, or a recent item of the Home page).
pub(crate) fn drag_paths_out(items: Vec<PathBuf>) {
    drag_paths_out_then(items, || {});
}

/// [`drag_paths_out`], then `ended` on the drag's thread once the drag is over, dropped or not (the Shelf looks then which of its
/// items were moved away).
pub(crate) fn drag_paths_out_then(items: Vec<PathBuf>, ended: impl FnOnce() + Send + 'static) {
    {
        if items.is_empty() {
            return;
        }
        #[cfg(windows)]
        let ui_thread = unsafe {
            let tid = windows::Win32::System::Threading::GetCurrentThreadId();
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
            tid
        };
        #[cfg(not(windows))]
        let ui_thread = 0u32;
        rf_win::dnd::drag_asked();
        rf_win::sta::run_drag(move |owner| {
            if let Err(e) = rf_win::dnd::drag_out(owner, ui_thread, &items) {
                log::warn!("drag: {e:#}");
            }
            ended();
        });
    }
}

impl FolderView {
    /// Second popup listing tags (● = every selected item has it); picking toggles the tag.
    pub fn tag_menu(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let store = &cx.global::<crate::tags::Tags>().0;
        let items: Vec<ExtraItem> = store
            .defs
            .iter()
            .map(|d| {
                let all = paths.iter().all(|p| store.has(p, d.id));
                ExtraItem { id: MENU_TAG_BASE + d.id, label: format!("{}  {}", if all { "●" } else { "○" }, crate::i18n::td(&d.name)), enabled: true }
            })
            .collect();
        let (tx, rx) = oneshot::channel::<Option<u32>>();
        rf_win::sta::run(move |owner| {
            #[cfg(windows)]
            let pos = {
                let mut pt = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                }
                (pt.x, pt.y)
            };
            #[cfg(not(windows))]
            let pos = (0, 0);
            let _ = tx.send(rf_win::ctxmenu::show_simple(owner, pos, &items));
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Some(id)) = rx.await {
                let _ = this.update(cx, |_, cx| {
                    crate::tags::update(cx, |t| t.toggle(&paths, id - MENU_TAG_BASE));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Second popup of the classic menu's "Send with Ferry": the devices nearby, and Ferry's settings (issue 1074).
    pub fn ferry_menu(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let peers = crate::ferry::peers(cx);
        let mut items: Vec<ExtraItem> = peers.iter().enumerate().map(|(i, p)| ExtraItem { id: MENU_FERRY_BASE + i as u32, label: p.name.clone(), enabled: true }).collect();
        if items.is_empty() {
            items.push(ExtraItem { id: MENU_FERRY_BASE - 1, label: t!("Yakında cihaz yok").to_string(), enabled: false });
        }
        let settings_id = MENU_FERRY_BASE + peers.len() as u32;
        items.push(ExtraItem { id: settings_id, label: t!("Ferry ayarları…").to_string(), enabled: true });
        let (tx, rx) = oneshot::channel::<Option<u32>>();
        rf_win::sta::run(move |owner| {
            #[cfg(windows)]
            let pos = {
                let mut pt = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                }
                (pt.x, pt.y)
            };
            #[cfg(not(windows))]
            let pos = (0, 0);
            let _ = tx.send(rf_win::ctxmenu::show_simple(owner, pos, &items));
        });
        cx.spawn(async move |_, cx| {
            if let Ok(Some(id)) = rx.await {
                cx.update(|cx| {
                    if id == settings_id {
                        crate::ferry::open_settings(cx);
                    } else if let Some(peer) = id.checked_sub(MENU_FERRY_BASE).and_then(|i| peers.get(i as usize)) {
                        crate::ferry::send(peer, paths.clone(), cx);
                    }
                });
            }
        })
        .detach();
    }

    pub fn pin(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        // (issue 2027: a pin left every listing on Loading for good; these lines say how far it got)
        log::debug!("pin: {}", dir.display());
        let current: Vec<PathBuf> = self.places_pinned_paths(cx);
        crate::settings::update(cx, |s| {
            let mut v = s.pinned.clone().unwrap_or(current);
            let dir = crate::workspace::network_pin::adopt(&mut v, &mut s.pinned_names, dir);
            if !v.contains(&dir) {
                v.push(dir);
            }
            s.pinned = Some(v);
        });
        log::debug!("pin: saved, the sidebar is read again");
        self.refresh_places(cx);
    }

    /// "Pin to sidebar" on a `.lnk` shortcut: the folder it points at is pinned, read off the UI thread (issue 1325). A shortcut to
    /// anything else pins nothing.
    pub fn pin_shortcut(&mut self, link: PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let l = link.clone();
            let folder = cx.background_executor().spawn(async move { crate::folder_view::shortcut_folder(&l) }).await;
            match folder {
                Some(dir) => {
                    let _ = this.update(cx, |this, cx| this.pin(dir, cx));
                }
                None => {
                    // (said, not only logged: a shortcut to a program did nothing at all, issue 2051)
                    log::info!("pin: {} does not point at a folder", link.display());
                    let text = t!("Bu kısayol bir klasörü göstermiyor: kenar çubuğuna yalnızca klasörler sabitlenebilir.").to_string();
                    let _ = cx.update(|cx| {
                        if let Some(w) = cx.active_window() {
                            let _ = w.update(cx, |_, window, cx| crate::prompt::notice(t!("Kenar çubuğuna sabitle"), text, window, cx));
                        }
                    });
                }
            }
        })
        .detach();
    }

    /// Our Properties window for the selection (or the current folder when nothing is selected).
    pub fn properties(&self, cx: &mut App) {
        let mut paths = self.selection_paths();
        if paths.is_empty() {
            paths.extend(self.current_dir());
        }
        crate::properties_view::open(paths, self.images.clone(), cx);
    }

    /// Opens the selected files with one of the user's own programs for their type (a row of "Open with"; Settings > File types).
    /// A program that cannot be started is told to the user: this was asked for by name.
    pub fn open_selection_in(&mut self, program: String, window: &mut Window, cx: &mut Context<Self>) {
        let files = self.selection_paths();
        if files.is_empty() {
            return;
        }
        let (tx, rx) = oneshot::channel::<Option<String>>();
        let started = program.clone();
        // an item inside an archive is extracted first (issue 2995). When extraction fails the
        // sender is dropped with the action and the Status Center shows why.
        crate::archive_view::with_real_items(cx, files, move |real| {
            std::thread::spawn(move || {
                let mut failed = None;
                for f in &real {
                    if let Err(e) = rf_win::openrules::open_in(&started, f) {
                        log::warn!("open with {started:?}: {e:#}");
                        failed = Some(format!("{e:#}"));
                        break;
                    }
                    rf_win::openrules::note_opened(f);
                }
                let _ = tx.send(failed);
            });
            Ok(())
        });
        cx.spawn_in(window, async move |_, cx| {
            if let Ok(Some(why)) = rx.await {
                let _ = cx.update(|window, cx| {
                    crate::prompt::show(
                        format!("{}: {}", t!("Program başlatılamadı"), rf_core::openrules::program_label(&program)),
                        Some(format!("{program}\n{why}")),
                        None,
                        vec![crate::prompt::Button::new(t!("Tamam"), crate::prompt::Kind::Primary, |_, _, _| Ok(()))],
                        window,
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    /// Windows' own chooser for the selected file. An item inside an archive is extracted
    /// first so the chooser is given a real file (issue 2995).
    pub fn open_with(&self, cx: &mut App) {
        if let Some(p) = self.selection_paths().into_iter().next() {
            crate::archive_view::with_real_items(cx, vec![p], move |real| {
                if let Some(p) = real.into_iter().next() {
                    rf_win::sta::run(move |_| {
                        let _ = rf_win::shell::open_with(&p);
                    });
                }
                Ok(())
            });
        }
    }
}

/// Whether a delete asks first: Total Commander's question (`tc_confirm_ops` with its keys) always does, an item named like a device
/// always does (it can only go for good), else Settings → "Confirm before deleting" for this kind of delete. `bin_asks`: the Recycle
/// Bin's own "Display delete confirmation dialog" (asked only when it matters). Pure but for `bin_asks`.
pub(crate) fn delete_asks(tc_question: bool, device: bool, permanent: bool, pref: crate::settings::DeletePref, bin_asks: impl FnOnce() -> bool) -> bool {
    use crate::settings::DeletePref;
    tc_question
        || device
        || match pref {
            DeletePref::Always => true,
            // Explorer's way: a permanent delete is asked, and one to the Recycle Bin too when the bin's "Display delete confirmation
            // dialog" is on (issue 4356: ticked in the bin's settings, and rustyfiles deleted without a question)
            DeletePref::PermanentOnly => permanent || bin_asks(),
            DeletePref::Never => false,
        }
}

#[cfg(test)]
mod rename_preview_tests {
    use super::again_without_preview;
    use rf_win::fileops::InUse;

    #[test]
    fn a_rename_is_tried_again_only_when_the_preview_pane_was_holding_the_item() {
        let tried = std::cell::Cell::new(0);
        let held = |shown: bool| {
            tried.set(0);
            again_without_preview(
                || {
                    tried.set(tried.get() + 1);
                    if tried.get() == 1 { Err(InUse.into()) } else { Ok(true) }
                },
                || shown,
            )
        };
        assert!(held(true).is_ok() && tried.get() == 2);
        assert!(held(false).is_err() && tried.get() == 1);
    }
}

type ShellDeleteAfter = (WeakEntity<FolderView>, std::collections::HashSet<String>);

/// File-system paths of selected shell-folder items when every item has one (for example a saved `.search-ms` search
/// whose results live on disk). Returns `None` when the selection is empty or holds a device item with no file-system
/// path, which stays on the device delete path (issue #8911).
fn shell_fs_paths(items: &[rf_win::shellfolder::ShellChild]) -> Option<Vec<PathBuf>> {
    (!items.is_empty() && items.iter().all(|c| c.fs_path.is_some()))
        .then(|| items.iter().filter_map(|c| c.fs_path.clone()).collect())
}

fn after_delete(shell: Option<ShellDeleteAfter>) -> Option<crate::status_center::OnDone> {
    shell.map(|(view, gone)| {
        Box::new(move |ok, cx: &mut App| {
            let _ = view.update(cx, |v, cx| if ok { v.remove_shell_items(&gone, cx) } else { v.refresh(cx) });
        }) as crate::status_center::OnDone
    })
}

#[cfg(test)]
mod shell_delete_tests {
    use std::path::PathBuf;

    use rf_win::shellfolder::ShellChild;

    use super::shell_fs_paths;

    fn item(name: &str, parsing: &str, fs_path: Option<&str>) -> ShellChild {
        ShellChild {
            name: name.into(),
            parsing: parsing.into(),
            is_folder: false,
            fs_path: fs_path.map(PathBuf::from),
            size: Some(1),
            modified_ms: Some(1),
            created_ms: Some(1),
        }
    }

    #[test]
    fn saved_search_items_with_disk_paths_use_regular_delete_routing() {
        let first = r"C:\Users\me\CrossDevice\Phone\storage\Pictures\Screenshots\one.jpg";
        let second = r"C:\Users\me\CrossDevice\Phone\storage\Pictures\Screenshots\two.jpg";
        let items = [item("one.jpg", first, Some(first)), item("two.jpg", second, Some(second))];
        assert_eq!(shell_fs_paths(&items), Some(vec![PathBuf::from(first), PathBuf::from(second)]));
    }

    #[test]
    fn device_only_or_mixed_shell_selections_stay_on_device_delete_routing() {
        let phone = item("IMG_1.jpg", r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\phone\IMG_1.jpg", None);
        let disk_path = r"C:\Users\me\CrossDevice\Phone\storage\Pictures\one.jpg";
        let disk = item("one.jpg", disk_path, Some(disk_path));
        assert_eq!(shell_fs_paths(&[]), None);
        assert_eq!(shell_fs_paths(std::slice::from_ref(&phone)), None);
        assert_eq!(shell_fs_paths(&[phone, disk]), None);
    }
}

#[cfg(test)]
mod delete_ask_tests {
    use super::delete_asks;
    use crate::settings::DeletePref;

    #[test]
    fn a_delete_asks_per_the_settings_and_always_with_total_commanders_question() {
        let no = || false;
        assert!(delete_asks(true, false, false, DeletePref::Never, no), "Total Commander's question");
        assert!(delete_asks(false, true, false, DeletePref::Never, no), "a device name goes for good: asked");
        assert!(!delete_asks(false, false, false, DeletePref::PermanentOnly, no), "to the Recycle Bin, asked only for good");
        assert!(delete_asks(false, false, false, DeletePref::PermanentOnly, || true), "... or when the bin's own question is on");
        assert!(delete_asks(false, false, true, DeletePref::PermanentOnly, no));
        assert!(delete_asks(false, false, false, DeletePref::Always, no));
        assert!(!delete_asks(false, false, true, DeletePref::Never, || true));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn ftp_selections_keep_their_order_and_distinguish_names_that_differ_only_in_case() {
        use rf_core::{Entry, EntryKind};
        use std::path::Path;

        let entries = [
            Entry::new("Photos", EntryKind::Dir, 0, 0, 0, 0),
            Entry::new("photos", EntryKind::File, 0, 0, 0, 0),
            Entry::new("Örnek", EntryKind::Dir, 0, 0, 0, 0),
        ];
        let chosen = [("photos", false), ("Örnek", true), ("missing", false), ("Photos", true)];
        for count in [0, 1, 4, 16, 17, 40] {
            let paths: Vec<_> = chosen.iter().cycle().take(count).map(|(name, _)| Path::new("sftp://host/folder").join(name)).collect();
            let expected: Vec<_> = chosen.iter().cycle().take(count).map(|(name, dir)| (format!("sftp://host/folder/{name}"), *dir)).collect();
            assert_eq!(super::ftp_selection(&entries, &paths), expected);
        }
    }

    /// The windows tell the user from this error (it was only in the log, and Create shortcut looked dead in a read-only folder).
    #[test]
    fn a_shortcut_that_cannot_be_made_is_an_error() {
        let base = std::env::temp_dir().join(format!("rf-no-shortcut-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let file = base.join("a.txt");
        std::fs::write(&file, b"a").unwrap();
        let made = super::make_shortcuts(std::slice::from_ref(&file), &base.join("missing"));
        let nothing = super::make_shortcuts(&[], &base);
        let _ = std::fs::remove_dir_all(&base);
        assert!(made.is_err());
        assert!(nothing.is_ok());
    }

    /// A junction inside is moved up as the item it is; what it leads to stays where it is.
    #[cfg(windows)]
    #[test]
    fn flattening_does_not_go_through_a_junction() {
        let base = std::env::temp_dir().join(format!("rf-flatten-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (dir, away) = (base.join("dir"), base.join("away"));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::create_dir_all(&away).unwrap();
        std::fs::write(away.join("mine.txt"), b"x").unwrap();
        std::fs::write(dir.join("sub").join("a.txt"), b"a").unwrap();
        let link = dir.join("sub").join("link");
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&link).arg(&away).output().is_ok_and(|o| o.status.success());
        assert!(made, "mklink /J");
        let mut rec = super::Flattened::default();
        assert!(super::flatten(&dir, &rf_win::fileops::Tracker::new(Box::new(|_, _, _| {}), Default::default()), &mut rec).unwrap());
        assert!(away.join("mine.txt").is_file(), "the file behind the junction stays");
        assert!(dir.join("a.txt").is_file() && !dir.join("mine.txt").exists());
        let _ = std::fs::remove_dir(dir.join("link"));
        let _ = std::fs::remove_dir_all(&base);
    }

    use std::path::PathBuf;

    #[test]
    fn the_programs_holding_a_file_are_one_row_each() {
        let l = |pid: u32, name: &str| rf_win::lockers::Locker { pid, name: name.into() };
        let rows = super::holder_rows(&[l(1, "Brave Browser"), l(2, "Brave Browser"), l(3, "Word"), l(4, "Brave Browser"), l(5, "")]);
        assert_eq!(rows.len(), 3, "Brave once, Word once, the unnamed one once");
        assert_eq!(rows[0].0, "Brave Browser");
        assert!(rows[0].1.contains('3'), "the count of its processes: {:?}", rows[0].1);
        assert_eq!(rows[1], ("Word".to_string(), "PID 3".to_string()));
        assert_eq!(rows[2], ("PID 5".to_string(), "PID 5".to_string()));
    }

    #[test]
    #[cfg(unix)]
    fn a_held_file_is_shown_with_the_slashes_of_linux() {
        let root = PathBuf::from("/home/me/Project");
        let file = root.join("logs/latest.log");
        assert_eq!(super::blocking_display_path(std::slice::from_ref(&root), &file), "logs/latest.log");
        assert_eq!(super::blocking_display_path(&[root, "/home/me/Other".into()], &file), "Project/logs/latest.log");
    }

    /// Discussion 3029: a held file is shown relative to the folder being deleted, with its own name when several items are acted
    /// on at once, and a file outside them is shown by its name.
    #[test]
    fn a_held_file_is_shown_relative_to_the_folder() {
        let root = PathBuf::from(r"C:\Users\Public\Demo\Project");
        let targets = vec![root.clone()];
        assert_eq!(super::blocking_display_path(&targets, &root.join("logs").join("latest.log")), r"logs\latest.log");
        assert_eq!(super::blocking_display_path(&targets, &root.join("docs").join("notes.docx")), r"docs\notes.docx");
        let other = PathBuf::from(r"C:\Users\Public\Demo\Other");
        let both = vec![root.clone(), other.clone()];
        assert_eq!(super::blocking_display_path(&both, &root.join("logs").join("latest.log")), r"Project\logs\latest.log");
        assert_eq!(super::blocking_display_path(&both, &other.join("a.txt")), r"Other\a.txt");
        assert_eq!(super::blocking_display_path(&targets, &PathBuf::from(r"C:\Elsewhere\free.txt")), "free.txt");
        let single = vec![root.join("logs").join("latest.log")];
        assert_eq!(super::blocking_display_path(&single, &single[0]), "latest.log");
    }

    /// Discussion 3029: the folder dialog lists each held file with the programs Windows named for that file, keeps folder-only
    /// programs as program rows, and says when the item could not be identified or the scan was partial.
    #[test]
    fn the_in_use_dialog_lists_each_file_with_its_program() {
        use rf_win::lockers::{HeldFile, Holdings, Locker};
        let root = PathBuf::from(r"C:\Users\Public\Demo\Project");
        let l = |pid, name: &str| Locker { pid, name: name.into() };
        let holdings = Holdings {
            files: vec![
                HeldFile { path: root.join("logs").join("latest.log"), lockers: vec![l(14280, "java.exe"), l(14281, "java.exe")] },
                HeldFile { path: root.join("docs").join("notes.docx"), lockers: vec![l(8932, "Microsoft Word")] },
            ],
            folder_lockers: vec![l(77, "explorer.exe")],
            partial: true,
        };
        let rich = super::in_use_rich(std::slice::from_ref(&root), &holdings);
        let (heading, rows) = rich.list.expect("a list");
        assert_eq!(heading.as_ref(), crate::t!("Kullanımdaki dosyalar ve programlar"));
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].1.as_ref(), r"logs\latest.log".replace('\\', std::path::MAIN_SEPARATOR_STR));
        assert_eq!(rows[0].2.as_ref(), "java.exe (PID 14280), java.exe (PID 14281)");
        assert_eq!(rows[1].1.as_ref(), r"docs\notes.docx".replace('\\', std::path::MAIN_SEPARATOR_STR));
        assert_eq!(rows[1].2.as_ref(), "Microsoft Word (PID 8932)");
        assert_eq!(rows[2].1.as_ref(), "explorer.exe");
        assert_eq!(rows[2].2.as_ref(), "PID 77");
        let msg = super::in_use_message("It can't be deleted.", &holdings, false);
        assert!(msg.starts_with("It can't be deleted."));
        assert!(msg.contains(crate::t!("Windows bazı programlar için yalnızca klasörü bildiriyor; bu programların hangi dosyayı açtığı belirlenemedi.")), "{msg}");
        assert!(msg.contains(crate::t!("Klasör taraması sınırlıydı; sonuçlar eksik olabilir.")), "{msg}");
    }

    /// Discussion 3029: when Windows only names programs for the folder, the old program rows stay and the message says the exact
    /// item could not be identified; a single file keeps the old program rows without folder wording.
    #[test]
    fn a_folder_level_holder_keeps_the_program_rows_and_says_the_item_is_unknown() {
        use rf_win::lockers::{HeldFile, Holdings, Locker};
        let root = PathBuf::from(r"C:\Users\Public\Demo\Project");
        let holdings = Holdings { files: Vec::new(), folder_lockers: vec![Locker { pid: 12, name: "powershell.exe".into() }], partial: false };
        let rich = super::in_use_rich(std::slice::from_ref(&root), &holdings);
        let (heading, rows) = rich.list.expect("a list");
        assert_eq!(heading.as_ref(), crate::t!("Kullanan programlar"));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1.as_ref(), "powershell.exe");
        assert_eq!(rows[0].2.as_ref(), "PID 12");
        let msg = super::in_use_message("It can't be deleted.", &holdings, false);
        assert!(msg.contains(crate::t!("Windows yalnızca klasörün kullanımda olduğunu bildiriyor; tam olarak hangi öğenin engellediği belirlenemedi.")), "{msg}");
        // an empty partial scan still tells the user the list may be incomplete
        let partial = Holdings { partial: true, ..Holdings::default() };
        let msg = super::in_use_message("It can't be deleted.", &partial, false);
        assert!(msg.contains(crate::t!("Klasör taraması sınırlıydı; sonuçlar eksik olabilir.")), "{msg}");
        assert!(msg.contains(crate::t!("Onu kullanan programı ya da pencereyi kapatıp yeniden deneyin.")), "{msg}");
        // a single file is the item itself: old program rows, no folder-level wording
        let file = root.join("logs").join("latest.log");
        let one = Holdings { files: vec![HeldFile { path: file.clone(), lockers: vec![Locker { pid: 12, name: "notepad.exe".into() }] }], ..Holdings::default() };
        let rich = super::in_use_rich(std::slice::from_ref(&file), &one);
        let (heading, rows) = rich.list.expect("a list");
        assert_eq!(heading.as_ref(), crate::t!("Kullanan programlar"));
        assert_eq!(rows[0].1.as_ref(), "notepad.exe");
        let msg = super::in_use_message("It can't be renamed.", &one, true);
        assert_eq!(msg, "It can't be renamed.");
    }

    // not `super::*`: gpui's `test` macro would shadow the built-in one
    use super::{Flattened, fileops, flatten, pasted_stem, reflatten, unflatten};

    #[test]
    fn copied_names_keep_selection_order_and_omit_the_parent_paths() {
        let items = [("a/研究計畫 v2.pdf".into(), false), ("b/notes.tar.gz".into(), false), ("c/notes.tar.gz".into(), false)];
        assert_eq!(super::clipboard_names(&items, false), "研究計畫 v2.pdf\r\nnotes.tar.gz\r\nnotes.tar.gz");
        assert_eq!(super::clipboard_names(&items, true), "研究計畫 v2\r\nnotes.tar\r\nnotes.tar");
    }

    #[test]
    fn only_file_extensions_are_removed_inside_an_archive() {
        let items = [("a.zip/v1.2/".into(), true), ("a.zip/v1.2/.env".into(), false), ("a.zip/v1.2/README".into(), false), ("a.zip/v1.2/a.txt".into(), false)];
        assert_eq!(super::clipboard_names(&items, true), "v1.2\r\n.env\r\nREADME\r\na");
    }

    #[test]
    fn a_drive_or_share_has_a_name_without_a_trailing_separator() {
        let items = [(r"C:\".into(), true), (r"\\server\photos.2026\".into(), true), (r"\\?\D:\".into(), true)];
        assert_eq!(super::clipboard_names(&items, true), "C:\r\nphotos.2026\r\nD:");
    }

    /// Issue 151: a pasted file is named after the moment it was pasted, and a second one in the same second gets " (2)".
    #[test]
    fn a_pasted_file_is_named_by_the_time_and_a_clash_gets_a_number() {
        let at = chrono::NaiveDate::from_ymd_opt(2026, 12, 8).unwrap().and_hms_opt(14, 30, 5).unwrap();
        let stem = pasted_stem("Pasted image", at);
        assert_eq!(stem, "Pasted image 2026-12-08 143005");
        let dir = std::env::temp_dir().join(format!("rf_pasted_name_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let first = fileops::unique_name(&dir, &stem, ".png");
        assert_eq!(first.file_name().unwrap().to_string_lossy(), "Pasted image 2026-12-08 143005.png");
        std::fs::write(&first, b"x").unwrap();
        let second = fileops::unique_name(&dir, &stem, ".png");
        assert_eq!(second.file_name().unwrap().to_string_lossy(), "Pasted image 2026-12-08 143005 (2).png");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Issue 2795: the format Settings names decides the bytes of a pasted picture; PNG as before, JPG and WebP by their
    /// well-known signatures.
    #[test]
    fn pasted_picture_is_encoded_in_the_format_settings_names() {
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([10, 20, 30, 255]));
        let png = super::encode_pasted_image(&img, crate::settings::PasteImageFormat::Png).unwrap();
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        let jpg = super::encode_pasted_image(&img, crate::settings::PasteImageFormat::Jpeg).unwrap();
        assert_eq!(&jpg[..2], &[0xFF, 0xD8]);
        let webp = super::encode_pasted_image(&img, crate::settings::PasteImageFormat::Webp).unwrap();
        assert_eq!(&webp[..4], b"RIFF");
        assert_eq!(&webp[8..12], b"WEBP");
    }

    /// Issue 862: the keys whose cursor says "link" make shortcuts; Ctrl alone still copies and Shift alone moves.
    #[test]
    fn alt_or_ctrl_shift_at_the_drop_makes_shortcuts_when_the_source_allows_links() {
        // Linux provides the Windows API through a local module (#5071).
        #[cfg(target_os = "linux")]
        use crate::gpui_platform_windows;
        use gpui_platform_windows::dnd_hint::{COPY, LINK, MOVE};
        let all = COPY | MOVE | LINK;
        assert!(super::drop_makes_links(false, false, true, all), "Alt");
        assert!(super::drop_makes_links(true, true, false, all), "Ctrl+Shift");
        assert!(!super::drop_makes_links(true, false, false, all), "Ctrl: a copy");
        assert!(!super::drop_makes_links(false, true, false, all), "Shift: a move");
        assert!(!super::drop_makes_links(false, false, false, all));
        assert!(!super::drop_makes_links(false, false, true, COPY), "a copy-only source (an archive) is copied");
    }
    use super::{
        MENU_7Z, MENU_BULK_RENAME, MENU_CLEAR_TAGS, MENU_COPY_NAME, MENU_COPY_PATH, MENU_COPY_STEM, MENU_EXTRACT_HERE, MENU_EXTRACT_PICK, MENU_EXTRACT_SMART, MENU_EXTRACT_TO,
        MENU_NEW_FOLDER, MENU_NEW_TAB, MENU_NEW_TEXT, MENU_OPEN_LOCATION, MENU_OTHER_COPY, MENU_OTHER_MOVE, MENU_OTHER_OPEN, MENU_PASTE,
        MENU_PIN, MENU_REFRESH, MENU_SHELF, MENU_TAGS, MENU_TERMINAL, MENU_TERMINAL_ADMIN, MENU_ZIP, classic_extra_shown, classic_outcome_opens_rename,
    };
    use crate::settings::MenuPrefs;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    const ITEMS: [u32; 20] = [
        MENU_OPEN_LOCATION,
        MENU_NEW_TAB,
        MENU_PIN,
        MENU_TERMINAL,
        MENU_TERMINAL_ADMIN,
        MENU_COPY_PATH,
        MENU_COPY_NAME,
        MENU_COPY_STEM,
        MENU_BULK_RENAME,
        MENU_EXTRACT_HERE,
        MENU_EXTRACT_SMART,
        MENU_EXTRACT_TO,
        MENU_EXTRACT_PICK,
        MENU_ZIP,
        MENU_7Z,
        MENU_TAGS,
        MENU_SHELF,
        MENU_OTHER_OPEN,
        MENU_OTHER_COPY,
        MENU_OTHER_MOVE,
    ];
    const BACKGROUND: [u32; 8] = [MENU_REFRESH, MENU_NEW_FOLDER, MENU_NEW_TEXT, MENU_PASTE, MENU_TERMINAL, MENU_TERMINAL_ADMIN, MENU_COPY_PATH, MENU_COPY_NAME];

    fn shown(ids: &[u32], background: bool, mp: &MenuPrefs) -> Vec<u32> {
        ids.iter().copied().filter(|&id| classic_extra_shown(id, background, mp)).collect()
    }

    fn all_off() -> MenuPrefs {
        MenuPrefs {
            open_in_new_tab: false,
            open_in_new_window: false,
            copy_path: false,
            create_shortcut: false,
            pin: false,
            compress: false,
            tags: false,
            select: false,
            shelf: false,
            terminal: false,
            ..MenuPrefs::default()
        }
    }

    /// Issue 620: with "Always the classic Windows menu" on, the rows switched off in Settings › Context menu were still added.
    #[test]
    fn classic_menu_follows_menu_prefs() {
        let on = MenuPrefs::default();
        assert_eq!(shown(&ITEMS, false, &on), ITEMS.to_vec());
        assert_eq!(shown(&BACKGROUND, true, &on), BACKGROUND.to_vec());

        // everything off: only the rows that have no switch of their own stay (as in our right-click menu)
        let off = all_off();
        assert_eq!(shown(&ITEMS, false, &off), vec![MENU_OPEN_LOCATION, MENU_BULK_RENAME, MENU_OTHER_OPEN, MENU_OTHER_COPY, MENU_OTHER_MOVE]);
        // the background's copy-path row has no switch in our menu either; its terminal rows go with the terminal switch (issue 2335)
        let without_terminal: Vec<u32> = BACKGROUND.iter().copied().filter(|&id| id != MENU_TERMINAL && id != MENU_TERMINAL_ADMIN).collect();
        assert_eq!(shown(&BACKGROUND, true, &off), without_terminal);

        // one switch at a time takes away its own rows only
        let one = |f: fn(&mut MenuPrefs)| {
            let mut mp = MenuPrefs::default();
            f(&mut mp);
            ITEMS.iter().copied().filter(|&id| !classic_extra_shown(id, false, &mp)).collect::<Vec<_>>()
        };
        assert_eq!(one(|m| m.open_in_new_tab = false), vec![MENU_NEW_TAB]);
        assert_eq!(one(|m| m.pin = false), vec![MENU_PIN]);
        assert_eq!(one(|m| m.terminal = false), vec![MENU_TERMINAL, MENU_TERMINAL_ADMIN]);
        assert_eq!(one(|m| m.copy_path = false), vec![MENU_COPY_PATH, MENU_COPY_NAME, MENU_COPY_STEM]);
        // Copy name has a switch of its own too, on the empty space as well (issue 5203)
        assert_eq!(one(|m| m.copy_name = false), vec![MENU_COPY_NAME, MENU_COPY_STEM]);
        assert!(!classic_extra_shown(MENU_COPY_NAME, true, &MenuPrefs { copy_name: false, ..MenuPrefs::default() }));
        assert_eq!(
            one(|m| m.compress = false),
            vec![MENU_EXTRACT_HERE, MENU_EXTRACT_SMART, MENU_EXTRACT_TO, MENU_EXTRACT_PICK, MENU_ZIP, MENU_7Z]
        );
        assert_eq!(one(|m| m.tags = false), vec![MENU_TAGS]);
        assert_eq!(one(|m| m.shelf = false), vec![MENU_SHELF]);
        // the background's Refresh row (issue 3696) goes with our menu's Refresh switch
        assert!(classic_extra_shown(MENU_REFRESH, true, &on));
        assert!(!classic_extra_shown(MENU_REFRESH, true, &MenuPrefs { refresh: false, ..MenuPrefs::default() }));
        // "Remove all tags" (issue 4904) follows the Tags switch just like Tag…
        assert!(classic_extra_shown(MENU_CLEAR_TAGS, false, &on));
        assert!(!classic_extra_shown(MENU_CLEAR_TAGS, false, &MenuPrefs { tags: false, ..MenuPrefs::default() }));
        // switches the classic menu has no row for change nothing
        assert!(one(|m| m.open_in_new_window = false).is_empty());
        assert!(one(|m| m.create_shortcut = false).is_empty());
        assert!(one(|m| m.select = false).is_empty());
    }

    /// A new folder or text file from the classic menu ends in a rename box just as Rename does, so the window is brought
    /// back to the front for it too; the other rows open no box.
    #[test]
    fn classic_new_item_outcomes_open_a_rename_box() {
        use rf_win::ctxmenu::MenuOutcome;
        assert!(classic_outcome_opens_rename(&MenuOutcome::Rename));
        assert!(classic_outcome_opens_rename(&MenuOutcome::Custom(MENU_NEW_FOLDER)));
        assert!(classic_outcome_opens_rename(&MenuOutcome::NewFolder));
        assert!(classic_outcome_opens_rename(&MenuOutcome::Custom(MENU_NEW_TEXT)));
        assert!(classic_outcome_opens_rename(&MenuOutcome::NewFile(std::path::PathBuf::from(r"C:\a\New Text Document.txt"))));
        assert!(!classic_outcome_opens_rename(&MenuOutcome::Custom(MENU_PASTE)));
        assert!(!classic_outcome_opens_rename(&MenuOutcome::Custom(MENU_TERMINAL)));
        assert!(!classic_outcome_opens_rename(&MenuOutcome::Dismissed));
        assert!(!classic_outcome_opens_rename(&MenuOutcome::Invoked("open".into())));
    }

    fn tree(root: &std::path::Path) {
        std::fs::create_dir_all(root.join("Gün1/derin")).unwrap();
        std::fs::create_dir_all(root.join("Gün2")).unwrap();
        std::fs::create_dir_all(root.join("bos")).unwrap();
        std::fs::write(root.join("kok.txt"), b"kok").unwrap();
        std::fs::write(root.join("Gün1/a.mp4"), b"a1").unwrap();
        std::fs::write(root.join("Gün1/derin/a.mp4"), b"a2").unwrap();
        std::fs::write(root.join("Gün2/b.mp4"), b"b").unwrap();
    }

    fn listing(root: &std::path::Path) -> Vec<(String, Option<Vec<u8>>)> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let rel = e.path().strip_prefix(root).unwrap().to_string_lossy().into_owned();
                if e.path().is_dir() {
                    stack.push(e.path());
                    out.push((rel, None));
                } else {
                    out.push((rel, Some(std::fs::read(e.path()).unwrap())));
                }
            }
        }
        out.sort();
        out
    }

    #[test]
    fn a_flatten_that_leaves_a_folder_behind_reports_failure() {
        // a file appears in the subfolder while flattening moves the collected ones out:
        // the folder cannot be removed, and that is not a finished flatten
        let root = std::env::temp_dir().join(format!("rf-flatten-left-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::write(root.join("a/one.txt"), b"1").unwrap();
        let sub = root.join("a");
        let t = fileops::Tracker::new(
            Box::new(move |_, _, _| {
                let _ = std::fs::write(sub.join("late.txt"), b"late");
            }),
            Default::default(),
        );
        let mut rec = Flattened::default();
        assert!(flatten(&root, &t, &mut rec).is_err(), "the folder left behind is reported");
        assert_eq!(rec.moves.len(), 1, "what did move is still recorded for undo");
        assert!(root.join("a/late.txt").is_file());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_cancelled_flatten_keeps_empty_folders() {
        let root = std::env::temp_dir().join(format!("rf-flatten-empty-{}", std::process::id()));
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        let t = fileops::Tracker::new(Box::new(|_, _, _| {}), Arc::new(AtomicBool::new(true)));
        let mut rec = Flattened::default();
        assert!(!flatten(&root, &t, &mut rec).unwrap());
        assert!(root.join("a/b").is_dir() && rec.removed.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_paused_flatten_waits_and_only_the_files_moved_before_cancel_need_undo() {
        use std::sync::{atomic::Ordering, mpsc};
        use std::time::Duration;
        let root = std::env::temp_dir().join(format!("rf-flatten-pause-{}", std::process::id()));
        tree(&root);
        let before = listing(&root);
        let (tx, rx) = mpsc::channel();
        let pause = Arc::new(AtomicBool::new(false));
        let cancel = Arc::new(AtomicBool::new(false));
        let p = pause.clone();
        let mut t = fileops::Tracker::new(Box::new(move |_, done, name| {
            if name.is_some() {
                p.store(true, Ordering::Relaxed);
                tx.send(done).unwrap();
            }
        }), cancel.clone());
        t.paused = pause.clone();
        let dir = root.clone();
        let work = std::thread::spawn(move || {
            let mut rec = Flattened::default();
            assert!(!flatten(&dir, &t, &mut rec).unwrap());
            rec
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), 0);
        assert_eq!(rx.recv_timeout(Duration::from_millis(150)), Err(mpsc::RecvTimeoutError::Timeout));
        assert_eq!(listing(&root), before);
        pause.store(false, Ordering::Relaxed);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
        cancel.store(true, Ordering::Relaxed);
        let mut rec = work.join().unwrap();
        assert_eq!(rec.moves.len(), 1);
        assert!(rec.removed.is_empty());
        assert!(unflatten(&mut rec).unwrap());
        assert_eq!(listing(&root), before);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Two folders whose names Windows' plain paths take for one: the files of both come up, and go back where they were.
    #[cfg(windows)]
    #[test]
    fn flatten_tells_a_folder_with_a_dot_at_its_end_from_the_one_beside_it() {
        let root = std::env::temp_dir().join(format!("rf-flatten-dot-{}", std::process::id()));
        let verbatim = std::path::PathBuf::from(format!(r"\\?\{}", root.display()));
        let _ = std::fs::remove_dir_all(&verbatim);
        let files = [verbatim.join(r"Studio Inc.\dot.txt"), verbatim.join(r"Studio Inc\plain.txt")];
        for f in &files {
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, b"x").unwrap();
        }
        let t = fileops::Tracker::new(Box::new(|_, _, _| {}), Arc::new(AtomicBool::new(false)));
        let mut rec = Flattened::default();
        assert!(flatten(&root, &t, &mut rec).unwrap());
        assert_eq!(listing(&root).len(), 2, "both files and no folder");
        assert!(root.join("dot.txt").is_file() && root.join("plain.txt").is_file());
        assert!(unflatten(&mut rec).unwrap());
        assert!(files.iter().all(|f| f.is_file()));
        std::fs::remove_dir_all(&verbatim).unwrap();
    }

    #[test]
    fn flatten_undo_redo() {
        let root = std::env::temp_dir().join(format!("rf-flatten-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        tree(&root);
        let before = listing(&root);
        let t = fileops::Tracker::new(Box::new(|_, _, _| {}), Arc::new(AtomicBool::new(false)));

        let mut rec = Flattened::default();
        assert!(flatten(&root, &t, &mut rec).unwrap());
        let flat = listing(&root);
        // same-named files don't overwrite each other; every folder is gone
        assert_eq!(flat.iter().filter(|(_, c)| c.is_none()).count(), 0, "{flat:?}");
        assert_eq!(flat.len(), 4, "{flat:?}");
        assert!(root.join("a (2).mp4").exists());
        assert_eq!(rec.moves.len(), 3);
        assert_eq!(rec.removed.len(), 4); // Gün1, Gün1/derin, Gün2, bos

        assert!(unflatten(&mut rec).unwrap());
        assert_eq!(listing(&root), before); // folders (also the empty one) and files back

        assert!(reflatten(&mut rec).unwrap());
        assert_eq!(listing(&root), flat);

        // a file deleted after flattening: the rest still goes back, the miss is reported
        std::fs::remove_file(root.join("b.mp4")).unwrap();
        assert!(unflatten(&mut rec).is_err());
        assert!(root.join("Gün1/derin/a.mp4").exists() && root.join("Gün1/a.mp4").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn flatten_undo_and_redo_leave_replacements_at_skipped_names() {
        let root = std::env::temp_dir().join(format!("rf-flatten-skip-{}", std::process::id()));
        let sub = root.join("sub");
        let empty = root.join("empty");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir(&empty).unwrap();
        for name in ["a", "b", "c"] {
            std::fs::write(sub.join(name), name).unwrap();
        }
        let t = fileops::Tracker::new(Box::new(|_, _, _| {}), Default::default());
        let mut rec = Flattened::default();
        assert!(flatten(&root, &t, &mut rec).unwrap());

        std::fs::create_dir(&sub).unwrap();
        std::fs::create_dir(&empty).unwrap();
        std::fs::rename(root.join("b"), root.join("aside")).unwrap();
        std::fs::write(sub.join("b"), b"new b").unwrap();
        assert!(unflatten(&mut rec).is_err());
        assert_eq!(rec.moves.len(), 2);
        assert!(rec.removed.is_empty());

        std::fs::write(root.join("c"), b"new c").unwrap();
        assert!(reflatten(&mut rec).is_err());
        assert!(empty.is_dir());
        assert_eq!(std::fs::read(sub.join("b")).unwrap(), b"new b");
        assert_eq!(std::fs::read(root.join("a")).unwrap(), b"a");
        std::fs::rename(sub.join("c"), root.join("saved")).unwrap();
        assert!(unflatten(&mut rec).unwrap());
        assert_eq!(std::fs::read(root.join("c")).unwrap(), b"new c");
        assert_eq!(std::fs::read(sub.join("a")).unwrap(), b"a");
        std::fs::remove_dir_all(root).unwrap();
    }
}

/// The name of a new shortcut to `target` with Settings › Short names for new shortcuts (issue 3058): the file's without its extension,
/// a folder's as it is ("v1.2" is no extension). `None` with the setting off, or for a drive, which has no name of its own. Asks the
/// disk what the target is: worker thread only.
pub(crate) fn short_shortcut_name(target: &std::path::Path) -> Option<String> {
    if !crate::settings::SHORT_SHORTCUT_NAMES.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    short_name(target, target.is_dir())
}

fn short_name(target: &std::path::Path, is_dir: bool) -> Option<String> {
    let name = if is_dir { target.file_name() } else { target.file_stem() };
    name.map(|n| n.to_string_lossy().into_owned())
}

/// What a shortcut's file name ends in. On Linux a shortcut is a symbolic link: it has no ending of its own, and with ".lnk" at its end
/// other programs took it for a Windows shortcut (Discord, 2026-12-28).
pub(crate) const SHORTCUT_END: &str = if cfg!(target_os = "linux") { "" } else { ".lnk" };

/// Makes a shortcut (.lnk) in `dir` to each of `paths`, never over an existing file ("x.lnk", "x (2).lnk", …), and records them for
/// Ctrl+Z. The error is that of the first one that could not be made; the others are made all the same. Blocks (the shell, the disk):
/// worker thread only.
pub(crate) fn make_shortcuts(paths: &[std::path::PathBuf], dir: &std::path::Path) -> anyhow::Result<()> {
    let mut made = Vec::new();
    let mut failed = None;
    let mut refused: Vec<(std::path::PathBuf, std::path::PathBuf)> = Vec::new();
    for p in paths {
        let stem = short_shortcut_name(p).or_else(|| p.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_else(|| t!("Kısayol").into());
        let mut link = dir.join(format!("{stem}{SHORTCUT_END}"));
        let mut n = 2;
        while link.exists() || refused.iter().any(|(l, _)| *l == link) {
            link = dir.join(format!("{stem} ({n}){SHORTCUT_END}"));
            n += 1;
        }
        match rf_win::shortcut::create(&link, p) {
            Ok(()) => made.push(link),
            Err(e) if rf_win::shortcut::is_access_denied(&e) => refused.push((link, p.clone())),
            Err(e) => {
                log::warn!("shortcut {link:?}: {e:#}");
                failed.get_or_insert(e);
            }
        }
    }
    // (a folder that only an administrator may write in: Windows asks, as for a copy into it, issue 7547)
    if !refused.is_empty() {
        let (more, e) = rf_win::shortcut::create_asking(&refused);
        made.extend(more);
        failed = failed.or(e);
    }
    // Ctrl+Z takes these shortcuts away. Without a record it undid the operation BEFORE them: after a copy of two
    // pictures and a mistaken "Paste shortcut", Ctrl+Z sent the two pictures to the Recycle Bin and left the shortcut
    // (a Discord report, 1.0.0).
    if !made.is_empty() {
        crate::undo::push(crate::undo::UndoOp::CreatedAll { paths: made });
    }
    failed.map_or(Ok(()), Err)
}

/// Whether a drop makes shortcuts instead of moving or copying (issue 862): Alt, or Ctrl+Shift, held at the drop, as in Explorer and as
/// the drag's cursor already says (`gpui_platform_windows::dnd_hint`), when the drag's source allows links (`allowed`, `dnd_hint` bits).
pub(crate) fn drop_makes_links(ctrl: bool, shift: bool, alt: bool, allowed: u32) -> bool {
    (alt || (ctrl && shift)) && allowed & gpui_platform_windows::dnd_hint::LINK != 0
}

/// Ctrl, Shift and Alt as they are held at a drop, read from the keyboard itself (`GetAsyncKeyState`), as `workspace::drop_files_then`
/// reads them. WHY: the window that takes a drop often does not have the keyboard (the desktop is never activated by a press, and a
/// drag from another program keeps the keyboard there), and `window.modifiers()` reads that window thread's own key state
/// (`GetKeyState`), which then can still say the keys are up: Alt held at a drop on the desktop moved or copied the files instead
/// of making shortcuts (issue 862).
pub(crate) fn drop_keys() -> (bool, bool, bool) {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_MENU, VK_SHIFT};
        (GetAsyncKeyState(VK_CONTROL.0 as i32) < 0, GetAsyncKeyState(VK_SHIFT.0 as i32) < 0, GetAsyncKeyState(VK_MENU.0 as i32) < 0)
    }
    #[cfg(not(windows))]
    (false, false, false)
}

/// Copy or move for files dropped from another program (or another of our processes): [`rf_win::dnd::default_transfer`], but a
/// copy when the drag's source does not allow moving (an archive's files extracted for the drag, a phone, a mail's attachment).
/// Moving them anyway took the source's own files away, and Windows refused the drop outright before the GPUI fork chose an effect
/// the source allows: a file dragged from an archive onto the desktop did nothing (2026-11-18).
pub(crate) fn drop_transfer(sources: &[std::path::PathBuf], dest: &std::path::Path, ctrl: bool, shift: bool) -> rf_win::fileops::Transfer {
    use gpui_platform_windows::dnd_hint;
    let kind = rf_win::dnd::default_transfer(sources, dest, ctrl, shift);
    if kind == rf_win::fileops::Transfer::Move && dnd_hint::allowed() & dnd_hint::MOVE == 0 { rf_win::fileops::Transfer::Copy } else { kind }
}

/// Files dropped on a file whose type has a drop handler (`program_launch::takes_drops`): the shell's handler gets them, as Explorer
/// hands them over (issue 865). On the shell thread, which owns COM; a refusal is told like a program that could not be started.
pub(crate) fn drop_on_handler(target: PathBuf, files: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    let window = window.window_handle();
    let (tx, rx) = futures::channel::oneshot::channel();
    rf_win::sta::run(move |owner| {
        let _ = tx.send(rf_win::sendto::drop_on(owner, &target, &files));
    });
    cx.spawn(async move |cx| {
        if let Ok(Err(err)) = rx.await {
            let _ = window.update(cx, |_, window, cx| crate::program_launch::launch_error(err, window, cx));
        }
    }).detach();
}

pub(crate) fn drop_on_program(program: PathBuf, files: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    // (the keys and the source's allowed effects are read now, at the drop: `dnd_hint::allowed` is cleared once the drop returns)
    let (ctrl, shift, alt) = drop_keys();
    // a shortcut to a folder takes the files as that folder does: Alt or Ctrl+Shift makes shortcuts there (issue 862)
    let links = drop_makes_links(ctrl, shift, alt, gpui_platform_windows::dnd_hint::allowed());
    let ctrl = ctrl || gpui_platform_windows::dnd_hint::allowed() & gpui_platform_windows::dnd_hint::MOVE == 0;
    let window = window.window_handle();
    let (tx, rx) = futures::channel::oneshot::channel();
    // COM work must not queue behind the shell STA's own modal drag.
    std::thread::spawn(move || {
        let args = files.iter().map(|p| crate::program_launch::Arg::Path(p.as_os_str().to_owned())).collect();
        let result = crate::program_launch::launch(program, args, None);
        let _ = tx.send((files, result));
    });
    cx.spawn(async move |cx| {
        let Ok((files, result)) = rx.await else { return };
        match result {
            Ok(Some(dest)) if links && !rf_win::ftp::is_ftp(&dest) => {
                if let Err(e) = cx.background_spawn(async move { make_shortcuts(&files, &dest) }).await {
                    tell_new_item_failed(e, cx);
                }
            }
            Ok(Some(dest)) if !rf_win::dnd::is_invalid_drop(&files, &dest) => {
                let kind = rf_win::dnd::default_transfer(&files, &dest, ctrl, shift);
                cx.update(|cx| crate::status_center::transfer(cx, kind, files, dest));
            }
            Err(err) => {
                let _ = window.update(cx, |_, window, cx| crate::program_launch::launch_error(err, window, cx));
            }
            _ => {}
        }
    }).detach();
}

/// `name` split into its stem and its extension with the dot (a folder or a dot-only name has an empty extension, as
/// [`rf_core::rename::split_ext`] says, except that a trailing dot counts as none here: the list hides an extension only when it
/// has letters after the dot).
pub(crate) fn name_parts(name: &str, is_dir: bool) -> (&str, &str) {
    let (stem, ext) = rf_core::rename::split_ext(name, is_dir);
    if ext.len() > 1 { (stem, ext) } else { (name, "") }
}

/// The extension (with its dot) that a list hides for the item named `name`, preserving its original casing for rename commit.
fn hidden_ext_of(name: &str, is_dir: bool, ext: crate::folder_view::ExtDisplay) -> Option<String> {
    let (_, suffix) = name_parts(name, is_dir);
    (!suffix.is_empty() && ext.hides(&suffix[1..])).then(|| suffix.to_string())
}

#[cfg(test)]
mod drag_order_tests {
    use super::from_grabbed;

    #[test]
    fn a_drag_starts_with_the_grabbed_item_and_wraps_around() {
        // (the orders File Explorer's own data object gave for the same selections)
        assert_eq!(from_grabbed(vec![1, 2, 3, 4, 5, 6, 7, 8], Some(&4)), vec![4, 5, 6, 7, 8, 1, 2, 3]);
        assert_eq!(from_grabbed(vec![1, 2, 3], Some(&1)), vec![1, 2, 3]);
        assert_eq!(from_grabbed(vec![1, 2, 3], Some(&3)), vec![3, 1, 2]);
        assert_eq!(from_grabbed(vec![2, 5, 7], Some(&5)), vec![5, 7, 2]);
        // not among them, or not known: the order stays
        assert_eq!(from_grabbed(vec![2, 5, 7], Some(&9)), vec![2, 5, 7]);
        assert_eq!(from_grabbed(vec![2, 5, 7], None), vec![2, 5, 7]);
    }
}

#[cfg(test)]
mod hidden_ext_tests {
    use super::hidden_ext_of;
    use crate::folder_view::ExtDisplay;

    #[test]
    fn a_short_shortcut_name_drops_a_files_extension_only() {
        use super::short_name;
        use std::path::Path;
        assert_eq!(short_name(Path::new("/x/qwe.exe"), false).as_deref(), Some("qwe"));
        assert_eq!(short_name(Path::new("/x/photos.tar.gz"), false).as_deref(), Some("photos.tar"));
        assert_eq!(short_name(Path::new("/x/.gitignore"), false).as_deref(), Some(".gitignore"));
        assert_eq!(short_name(Path::new("/x/v1.2"), true).as_deref(), Some("v1.2"));
        assert_eq!(short_name(Path::new("/"), true), None);
    }

    #[test]
    fn shortcut_extension_is_preserved_for_rename_when_hidden() {
        let all = ExtDisplay { show: true, hide_shortcuts: false };
        let no_links = ExtDisplay { show: true, hide_shortcuts: true };
        let none = ExtDisplay { show: false, hide_shortcuts: false };

        assert_eq!(hidden_ext_of("4-Media.lnk", false, all), None);
        assert_eq!(hidden_ext_of("4-Media.lnk", false, no_links).as_deref(), Some(".lnk"));
        assert_eq!(hidden_ext_of("Site.URL", false, no_links).as_deref(), Some(".URL"));
        assert_eq!(hidden_ext_of("Tool.AppRef-MS", false, no_links).as_deref(), Some(".AppRef-MS"));
        assert_eq!(hidden_ext_of("report.pdf", false, no_links), None);
        assert_eq!(hidden_ext_of("dir.lnk", true, no_links), None);
        assert_eq!(hidden_ext_of(".lnk", false, no_links), None);
        assert_eq!(hidden_ext_of("report.pdf", false, none).as_deref(), Some(".pdf"));
    }
}
