//! Quick search (Alt+Space by default): a small window over whatever app is in front that finds
//! installed apps, files and folders (rustyfiles' name index), Chrome / Edge bookmarks, and
//! offers a web search. A web address opens directly in the browser.
//! Right-click or Right Arrow opens the selected result’s actions (#2066).
//! A typed calculation is answered first (`calc.rs`; Enter copies). Enter
//! opens, Ctrl+Enter shows the item in its folder, Shift+Enter previews it with DirectLook, Ctrl+Shift+Enter
//! runs a program as administrator, Esc closes. What is opened often comes first, and what was chosen
//! for the same typed letters before comes first of all ("En iyi eşleşme": see `Picks`).
//!
//! The hotkey is registered by the running rustyfiles (`rf_win::hotkey`); with "keep running in
//! the background" on it works while no window is open.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use rf_ui::{Icon, IconName as L, tokens::icon};
use rf_ui::input::{InputEvent, InputState};
use gpui::*;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};
use rf_win::look::target::TargetKind;
use serde::{Deserialize, Serialize};

use crate::image_cache::ImageCache;
use crate::settings::{BackdropPref, Settings, WebSearch};
use crate::t;
use crate::theme::{self, Palette};

mod bar_look;
mod commands;
mod result_menu;

pub(crate) use commands::list as command_list;

/// The shortcut editor records into the quick-search hotkey under this name (keymap_editor).
pub const CAPTURE_ACTION: &str = "@quick-search";
/// ... and into the shortcut of its preview under this one.
pub const PREVIEW_CAPTURE: &str = "@quick-search-preview";
/// `rustyfiles.exe --quick-search` opens it too (in the running rustyfiles).
pub const LAUNCH_ARG: &str = "--quick-search";

const WIDTH: f32 = 680.;
const ROW_H: f32 = 46.;
/// How tall the list grows at most before it scrolls, in rows: what the default numbers of results need (4 apps, 7 files,
/// 3 bookmarks and the web row: 15 rows), so only a raised number of files scrolls. The section titles have their own room
/// ([`TITLE_H`]): counting them as result rows would hide entries when the number of files is raised (issue 2287).
const LIST_ROWS: f32 = 17.;
/// The height of a section title over its rows (`render`: text_xs, 8 above and 4 below).
const TITLE_H: f32 = 28.;
/// How long a typed command waits for the folder of the Explorer window in front.
const OUTSIDE_WAIT: Duration = Duration::from_secs(1);
/// How long the window waits for the recent list before it opens without it.
const FIRST_LIST_WAIT: Duration = Duration::from_millis(30);
/// What a match on an app's program file name is worth less than the same match on its display name.
const FILE_NAME_MATCH: i32 = 60;
/// A run command's rank: under an app whose own name is exactly the query (1000), above every other app.
const RUN_COMMAND: i32 = 990;
/// Results per kind.
const MAX_APPS: usize = 4;
// how many files are listed, and the most the index returns per drive (issue 1847): in rf-settings, the setting is read with them
pub(crate) use rf_settings::{DEFAULT_FILE_RESULT_LIMIT, MAX_FILE_RESULT_LIMIT};
const MAX_BOOKMARKS: usize = 3;
/// Minimum pointer travel (logical px) before a held press becomes a file drag.
const DRAG_THRESHOLD_PX: f32 = 8.0;
/// An app list older than this is refreshed (in the background) when the window opens.
const APPS_STALE: Duration = Duration::from_secs(300);

// ---------------------------------------------------------------------------------------------
// The hotkey

/// The shortcut held now (None: none) and whether registering it failed.
static HELD: Mutex<Option<(Option<String>, Option<rf_win::hotkey::HotkeyError>)>> = Mutex::new(None);

static NO_HOTKEY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A side copy of rustyfiles (the taskbar preview) must not take the user's hotkey.
pub fn disable_hotkey() {
    NO_HOTKEY.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// This process registers the hotkey: the one rustyfiles (not DirectLook, not a test copy). `RUSTYFILES_QUICK_HOTKEY=1` lets a test
/// copy hold it like the real one (a copy the user tries the next version with, while the installed app is not running); without it a
/// test copy never takes the user's hotkey.
pub(crate) fn hotkey_owner() -> bool {
    let test_copy = std::env::var_os("RUSTYFILES_MULTI_INSTANCE").is_some() || std::env::var_os("RUSTYFILES_INSTANCE").is_some();
    !crate::background::DIRECTLOOK_PROCESS.load(std::sync::atomic::Ordering::Relaxed)
        && !NO_HOTKEY.load(std::sync::atomic::Ordering::Relaxed)
        && (!test_copy || std::env::var_os("RUSTYFILES_QUICK_HOTKEY").is_some())
}

/// Apps, files and pages being started on other threads: the app does not quit under them
/// (started only for the quick search, it quits when its window closes).
static LAUNCHING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn launching() -> usize {
    LAUNCHING.load(std::sync::atomic::Ordering::Relaxed)
}

/// A shell action may outlive the search window, including in a one-shot launch.
struct LaunchGuard;

impl LaunchGuard {
    fn new() -> Self {
        LAUNCHING.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self
    }
}

impl Drop for LaunchGuard {
    fn drop(&mut self) {
        LAUNCHING.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

fn launch(f: impl FnOnce() + Send + 'static) {
    let guard = LaunchGuard::new();
    std::thread::spawn(move || {
        let _guard = guard;
        f();
    });
}

/// Settings applied: holds the configured hotkey (or none). Registering waits for the hotkey
/// thread, a few microseconds.
pub fn sync(s: &Settings) {
    if !hotkey_owner() {
        return;
    }
    let want = s.quick_search.then(|| s.quick_search_keys.clone()).filter(|k| !k.trim().is_empty());
    let mut held = HELD.lock().unwrap();
    // (a shortcut another app held is tried again: that app may have let it go)
    if held.as_ref().is_some_and(|(k, e)| *k == want && e.is_none()) {
        return;
    }
    let r = rf_win::hotkey::set(want.as_deref());
    if let Err(e) = &r {
        log::warn!("quick search hotkey {want:?}: {e:?}");
    }
    *held = Some((want, r.err()));
}

/// Lets the next `sync` register again (after the shortcut editor let go of the keys).
pub fn resync(cx: &App) {
    *HELD.lock().unwrap() = None;
    sync(cx.global::<Settings>());
}

/// The shortcut editor is recording a new hotkey: the old one must not swallow the keys.
pub fn release_for_capture() {
    if !hotkey_owner() {
        return;
    }
    let _ = rf_win::hotkey::set(None);
    *HELD.lock().unwrap() = Some((None, None));
}

/// Why the configured hotkey does not work, if it doesn't.
pub fn problem() -> Option<rf_win::hotkey::HotkeyError> {
    HELD.lock().unwrap().as_ref().and_then(|(_, e)| e.clone())
}

/// Routes hotkey presses to the app and warms the app list (call once at startup).
pub fn init(cx: &mut App) {
    if !hotkey_owner() {
        return;
    }
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
    rf_win::hotkey::set_handler(move || {
        let _ = tx.unbounded_send(());
    });
    cx.spawn(async move |cx| {
        use futures::StreamExt;
        while rx.next().await.is_some() {
            log::info!("quick search: the hotkey was pressed");
            cx.update(toggle);
        }
    })
    .detach();
    // the first press should not wait for "All apps" (about a second cold)
    if cx.global::<Settings>().quick_search {
        std::thread::Builder::new()
            .name("quick-search-warm".into())
            .spawn(|| {
                std::thread::sleep(Duration::from_secs(8));
                let _ = apps();
                // (and Windows' settings catalogue: the first search then has its rows)
                crate::settings_rows::warm();
            })
            .ok();
    }
}

// ---------------------------------------------------------------------------------------------
// Sources

static APPS: Mutex<Option<(Instant, Arc<Vec<rf_win::apps::App>>)>> = Mutex::new(None);
/// One enumeration at a time (each keystroke's search would start its own).
static LISTING: Mutex<()> = Mutex::new(());
/// Flipped when a Start Menu `Programs` folder changes so the next Start/HyperSearch read gets the new app (issue 2662).
static APPS_DIRTY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Ensures at most one fallback-triggered background refresh runs at a time while `APPS_DIRTY` is set.
static DIRTY_REFRESHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static APPS_WATCHES: std::sync::OnceLock<Vec<rf_win::watch::DirWatch>> = std::sync::OnceLock::new();

fn start_menu_program_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(d) = dirs::data_dir() {
        dirs.push(d.join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    if let Some(d) = std::env::var_os("ProgramData") {
        dirs.push(PathBuf::from(d).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    dirs
}

fn ensure_apps_watches() {
    APPS_WATCHES.get_or_init(|| {
        let mut out = Vec::new();
        shortcuts_changed(&start_menu_program_dirs(), &mut SHORTCUTS.lock().unwrap_or_else(|p| p.into_inner()));
        for dir in start_menu_program_dirs() {
            if !dir.is_dir() {
                continue;
            }
            match rf_win::watch::watch_dir_tree(&dir, Duration::from_millis(500), invalidate_apps) {
                Ok(w) => out.push(w),
                Err(e) => log::warn!("quick search: Start menu folder {} not watched: {e}", dir.display()),
            }
        }
        out
    });
}

/// A file of the Start menu's folders as it was last seen: its size and change time, and a hash of what is in it.
type SeenFile = (u64, Option<SystemTime>, u64);

/// The files of the Start menu's folders as they were when "All apps" was last asked for because of them.
static SHORTCUTS: std::sync::LazyLock<Mutex<HashMap<PathBuf, SeenFile>>> = std::sync::LazyLock::new(Default::default);

/// Whether a file under `dirs` came, went or holds something else than in `seen`, which is brought up to date. Only a file whose size
/// or time changed is read. Blocks (disk).
fn shortcuts_changed(dirs: &[PathBuf], seen: &mut HashMap<PathBuf, SeenFile>) -> bool {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut now = HashMap::with_capacity(seen.len());
    let mut changed = false;
    let mut left = dirs.to_vec();
    while let Some(dir) = left.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            let path = entry.path();
            if meta.is_dir() {
                left.push(path);
                continue;
            }
            let (len, time) = (meta.len(), meta.modified().ok());
            let old = seen.get(&path);
            let hash = match old {
                Some(&(l, t, hash)) if l == len && t == time => hash,
                _ => {
                    let mut h = DefaultHasher::new();
                    std::fs::read(&path).unwrap_or_default().hash(&mut h);
                    h.finish()
                }
            };
            changed |= old.is_none_or(|o| o.2 != hash);
            now.insert(path, (len, time, hash));
        }
    }
    changed |= now.len() != seen.len();
    *seen = now;
    changed
}

/// Counts the changes: one that comes while the list is being read again has it read once more.
static APPS_CHANGE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Whether the thread of [`invalidate_apps`] runs: one at a time, so that many changes in a row do not pile up listings.
static APPS_FOLLOWED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Called by the folder watch. WHY it looks at the files first (issue 9362): every event in the Start menu's folders, also one that
/// changes no shortcut (an attribute, the same file written again), had the shell list all apps four times, and each listing makes
/// Windows' State Repository read its database for every packaged app.
fn invalidate_apps() {
    use std::sync::atomic::Ordering;
    if !shortcuts_changed(&start_menu_program_dirs(), &mut SHORTCUTS.lock().unwrap_or_else(|p| p.into_inner())) {
        return;
    }
    APPS_CHANGE.fetch_add(1, Ordering::AcqRel);
    APPS_DIRTY.store(true, Ordering::Release);
    spawn_dirty_refresh_with(&APPS_FOLLOWED, || {
        loop {
            let change = APPS_CHANGE.load(Ordering::Acquire);
            let before = apps_if_read();
            if let Some(now) = refresh_apps_now()
                && before.is_none_or(|b| *b != *now)
            {
                tell_apps_changed();
            }
            for wait in START_MENU_REREADS {
                std::thread::sleep(wait);
                read_apps_once_more();
            }
            if APPS_CHANGE.load(Ordering::Acquire) == change {
                return;
            }
        }
    });
}

/// Issue 2662: the shell's AppsFolder shows a change in the Start menu's folders only some seconds later (measured on Windows 11: about
/// 3.4 s for an added shortcut, 3.9 s for a removed one), so the read made right after the change usually returns the old list, and
/// a removed app stayed listed until `APPS_STALE`. The list is read again after these pauses (about 2.5, 5.5 and 14.5 s after the
/// change); a read that finds the same list changes nothing.
const START_MENU_REREADS: [Duration; 3] = [Duration::from_secs(2), Duration::from_secs(3), Duration::from_secs(9)];

/// Reads "All apps" and, when it differs from the list held, keeps it and tells the listeners.
fn read_apps_once_more() {
    let _one = LISTING.lock().unwrap();
    let Ok(l) = read_apps() else { return };
    if l.is_empty() {
        return;
    }
    if apps_if_read().is_some_and(|old| *old == l) {
        return;
    }
    keep_apps(l);
    tell_apps_changed();
}

/// Holds `l` as "All apps" and, when it is not the list held before, writes it down for the next start ([`saved_apps`]).
fn keep_apps(l: Vec<rf_win::apps::App>) -> Arc<Vec<rf_win::apps::App>> {
    let list = Arc::new(l);
    let before = APPS.lock().unwrap().replace((Instant::now(), list.clone()));
    if !list.is_empty() && before.is_none_or(|(_, b)| *b != *list) {
        save_apps(&list);
    }
    list
}

/// The list of "All apps" as it was last read (`apps.json` next to settings.toml).
///
/// WHY: the shell's listing is the slow part of Start's first opening ("Loading apps…"). The dock's process has no hotkey, so
/// `init` warms nothing there, and the listing waits on the one shell thread behind the dock's own icons, up to the 20 s of
/// [`read_apps`]. The list of the last run is shown at once instead, while the shell is asked behind it.
fn apps_path() -> Option<PathBuf> {
    crate::settings::app_dir().map(|d| d.join("apps.json"))
}

fn save_apps(list: &[rf_win::apps::App]) {
    let Some(path) = apps_path() else { return };
    // (one writer at a time in this process; the dock and the main app write under names of their own)
    static WRITE: Mutex<()> = Mutex::new(());
    let _g = WRITE.lock().unwrap();
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    if let Err(e) = std::fs::write(&tmp, apps_to_json(list)).and_then(|()| std::fs::rename(&tmp, &path)) {
        log::warn!("quick search: the list of apps was not saved: {e}");
    }
}

fn saved_apps() -> Option<Vec<rf_win::apps::App>> {
    apps_from_json(&std::fs::read(apps_path()?).ok()?)
}

fn apps_to_json(list: &[rf_win::apps::App]) -> Vec<u8> {
    let pairs: Vec<(&str, &str)> = list.iter().map(|a| (a.name.as_str(), a.id.as_str())).collect();
    serde_json::to_vec(&pairs).unwrap_or_default()
}

/// `None` for a file that cannot be read or holds no app: the shell is asked then, as without a file.
fn apps_from_json(json: &[u8]) -> Option<Vec<rf_win::apps::App>> {
    let pairs: Vec<(String, String)> = serde_json::from_slice(json).ok()?;
    let list: Vec<_> = pairs.into_iter().map(|(name, id)| rf_win::apps::App { name, id }).collect();
    (!list.is_empty()).then_some(list)
}

/// The first ask of this process: the list of the last run, with a fresh one read behind it. `None` when none was saved.
fn apps_from_last_run() -> Option<Arc<Vec<rf_win::apps::App>>> {
    let saved = Arc::new(saved_apps()?);
    let mut held = APPS.lock().unwrap();
    // (the shell's own answer came in between: that one is newer)
    if let Some((_, list)) = held.as_ref() {
        return Some(list.clone());
    }
    *held = Some((Instant::now(), saved.clone()));
    drop(held);
    std::thread::spawn(read_apps_once_more);
    Some(saved)
}

/// Who wants to hear that "All apps" changed after a change in the Start menu's folders (an open Start panel).
static APPS_LISTENERS: Mutex<Vec<futures::channel::mpsc::UnboundedSender<()>>> = Mutex::new(Vec::new());

/// Told each time "All apps" was read again and differs, because a program's shortcut came or went.
#[cfg(windows)]
pub(crate) fn apps_changed() -> futures::channel::mpsc::UnboundedReceiver<()> {
    let (tx, rx) = futures::channel::mpsc::unbounded();
    APPS_LISTENERS.lock().unwrap().push(tx);
    rx
}

fn tell_apps_changed() {
    log::info!("quick search: the Start menu changed, All apps read again ({} apps)", apps_if_read().map_or(0, |l| l.len()));
    APPS_LISTENERS.lock().unwrap().retain(|tx| tx.unbounded_send(()).is_ok());
}

fn refresh_apps_now() -> Option<Arc<Vec<rf_win::apps::App>>> {
    let _one = LISTING.lock().unwrap();
    if !APPS_DIRTY.load(std::sync::atomic::Ordering::Acquire)
        && let Some((at, list)) = APPS.lock().unwrap().clone()
        && at.elapsed() <= APPS_STALE
    {
        return Some(list);
    }
    match read_apps() {
        Ok(l) if !l.is_empty() => {
            let list = keep_apps(l);
            APPS_DIRTY.store(false, std::sync::atomic::Ordering::Release);
            Some(list)
        }
        _ => None,
    }
}

/// Reads "All apps" from the shell. In the dock process this runs on the one shell thread that pumps messages: a worker thread that
/// asks the shell becomes an apartment that never pumps, and several of those asking at once hang the shell (see `rf_win::sta::call`).
/// The main app has always asked from its own worker threads and keeps doing so.
fn read_apps() -> anyhow::Result<Vec<rf_win::apps::App>> {
    let asked = Instant::now();
    let read = ask_shell_for_apps();
    // (said with its time: a slow "Loading apps…" can then be told from the log)
    match &read {
        Ok(l) => log::info!("quick search: All apps read in {} ms ({} apps)", asked.elapsed().as_millis(), l.len()),
        Err(e) => log::warn!("quick search: All apps not read after {} ms: {e}", asked.elapsed().as_millis()),
    }
    read
}

fn ask_shell_for_apps() -> anyhow::Result<Vec<rf_win::apps::App>> {
    if crate::background::DOCK_PROCESS.load(std::sync::atomic::Ordering::Relaxed) {
        let limit = Duration::from_secs(20);
        return rf_win::sta::call(limit, rf_win::apps::list).unwrap_or_else(|| anyhow::bail!("the shell did not list the apps in {limit:?}"));
    }
    rf_win::apps::list()
}

/// "All apps" if it has been read already (stale or not); never waits for the shell.
pub(crate) fn apps_if_read() -> Option<Arc<Vec<rf_win::apps::App>>> {
    APPS.lock().ok()?.as_ref().map(|(_, l)| l.clone())
}

fn spawn_dirty_refresh_with(flag: &'static std::sync::atomic::AtomicBool, run: impl FnOnce() + Send + 'static) -> bool {
    if flag.compare_exchange(false, true, std::sync::atomic::Ordering::AcqRel, std::sync::atomic::Ordering::Acquire).is_err() {
        return false;
    }
    struct Reset(&'static std::sync::atomic::AtomicBool);
    impl Drop for Reset {
        fn drop(&mut self) {
            self.0.store(false, std::sync::atomic::Ordering::Release);
        }
    }
    let spawned = std::thread::Builder::new()
        .name("quick-search-dirty-refresh".into())
        .spawn(move || {
            let _reset = Reset(flag);
            run();
        });
    if spawned.is_err() {
        flag.store(false, std::sync::atomic::Ordering::Release);
        return false;
    }
    true
}

fn spawn_dirty_refresh(fallback: Arc<Vec<rf_win::apps::App>>) {
    spawn_dirty_refresh_with(&DIRTY_REFRESHING, move || {
        if let Some(now) = refresh_apps_now()
            && *now != *fallback
        {
            tell_apps_changed();
        }
    });
}

/// "All apps": cached; a stale, dirty, or previous-run list is served immediately while a fresh one is read off-thread.
/// Blocks only while the very first list on this PC is read (when no cache exists yet): not on the UI thread.
pub(crate) fn apps() -> Arc<Vec<rf_win::apps::App>> {
    ensure_apps_watches();
    let dirty = APPS_DIRTY.load(std::sync::atomic::Ordering::Acquire);
    let cached = APPS.lock().unwrap().clone();
    match cached {
        Some((at, list)) if !dirty => {
            if at.elapsed() > APPS_STALE {
                *APPS.lock().unwrap() = Some((Instant::now(), list.clone()));
                std::thread::spawn(|| {
                    if let Ok(l) = read_apps() {
                        keep_apps(l);
                    }
                });
            }
            list
        }
        Some((_, fallback)) => {
            // Serve the cached list immediately while refreshing in the background so a slow or hung
            // shell thread never stalls Start search when a Start menu folder changed (#4860).
            spawn_dirty_refresh(fallback.clone());
            fallback
        }
        None => apps_from_last_run().or_else(refresh_apps_now).unwrap_or_else(|| Arc::new(Vec::new())),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bookmark {
    pub name: String,
    pub url: String,
}

/// Chrome's and Edge's bookmark files (every profile), with their change times: re-read only
/// when one changes.
static BOOKMARKS: Mutex<Option<(Vec<(PathBuf, Option<SystemTime>)>, Arc<Vec<Bookmark>>)>> = Mutex::new(None);

/// The browsers' profile list changes rarely: read at most every 30 s (not per keystroke).
fn bookmark_files() -> Vec<PathBuf> {
    static FILES: Mutex<Option<(Instant, Vec<PathBuf>)>> = Mutex::new(None);
    if let Some((at, f)) = FILES.lock().unwrap().as_ref() {
        if at.elapsed() < Duration::from_secs(30) {
            return f.clone();
        }
    }
    let f = find_bookmark_files();
    *FILES.lock().unwrap() = Some((Instant::now(), f.clone()));
    f
}

fn find_bookmark_files() -> Vec<PathBuf> {
    let Some(local) = dirs::data_local_dir() else { return Vec::new() };
    ["Google\\Chrome", "Microsoft\\Edge"].iter().flat_map(|browser| bookmark_files_in(&local.join(browser).join("User Data"))).collect()
}

/// The `Bookmarks` file of every profile folder in a browser's "User Data", found by the folders themselves. WHY NOT FROM `Local State`,
/// which lists the profiles: the browser keeps the key of its saved passwords in that file too, so a guard program reported a search in
/// Start as an attempt on the passwords. Nothing here opens it.
fn bookmark_files_in(user_data: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(user_data) else { return Vec::new() };
    let mut out: Vec<PathBuf> =
        entries.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path().join("Bookmarks")).filter(|f| f.is_file()).collect();
    out.sort();
    out
}

fn collect_urls(node: &serde_json::Value, out: &mut Vec<Bookmark>) {
    match node.get("type").and_then(|t| t.as_str()) {
        Some("url") => {
            let url = node.get("url").and_then(|u| u.as_str()).unwrap_or("");
            if url.starts_with("https://") || url.starts_with("http://") {
                let name = node.get("name").and_then(|n| n.as_str()).unwrap_or("").trim();
                out.push(Bookmark { name: if name.is_empty() { url.to_string() } else { name.to_string() }, url: url.to_string() });
            }
        }
        _ => {
            if let Some(children) = node.get("children").and_then(|c| c.as_array()) {
                for c in children {
                    collect_urls(c, out);
                }
            }
        }
    }
}

/// The bookmarks of one browser profile (`Bookmarks`, the browser's JSON).
pub fn parse_bookmarks(json: &[u8]) -> Vec<Bookmark> {
    let mut out = Vec::new();
    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(json) {
        if let Some(roots) = v.get("roots").and_then(|r| r.as_object()) {
            for root in roots.values().filter(|r| r.is_object()) {
                collect_urls(root, &mut out);
            }
        }
    }
    out
}

fn bookmarks() -> Arc<Vec<Bookmark>> {
    let files: Vec<(PathBuf, Option<SystemTime>)> =
        bookmark_files().into_iter().map(|f| { let m = std::fs::metadata(&f).ok().and_then(|m| m.modified().ok()); (f, m) }).collect();
    if let Some((stamp, list)) = BOOKMARKS.lock().unwrap().as_ref() {
        if *stamp == files {
            return list.clone();
        }
    }
    let mut all = Vec::new();
    for (f, _) in &files {
        if let Ok(b) = std::fs::read(f) {
            all.extend(parse_bookmarks(&b));
        }
    }
    // the same page saved in two browsers or profiles shows once
    let mut seen = std::collections::HashSet::new();
    all.retain(|b| seen.insert(b.url.clone()));
    let list = Arc::new(all);
    *BOOKMARKS.lock().unwrap() = Some((files, list.clone()));
    list
}

// ---------------------------------------------------------------------------------------------
// What was opened, and how often (`quicksearch.json` next to settings.toml)

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Use {
    count: u32,
    /// Seconds since 1970.
    last: u64,
    title: String,
    detail: String,
    target: Target,
}

#[derive(Default)]
struct Usage {
    map: HashMap<String, Use>,
    /// What was chosen for what was typed.
    picks: Picks,
    loaded: bool,
    /// The dates of the two files when they were read: a file that another rustyfiles process has written since is read again.
    stamps: [Option<SystemTime>; 2],
}

static USAGE: std::sync::LazyLock<Mutex<Usage>> = std::sync::LazyLock::new(|| Mutex::new(Usage::default()));

fn usage_path() -> Option<PathBuf> {
    crate::settings::app_dir().map(|d| d.join("quicksearch.json"))
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Reads the use counts from the file again at the next search. The dock calls it when its panel opens: the main app writes the same
/// file, and a process that loaded it once would otherwise rank by what it saw at its own start.
#[cfg(windows)]
pub(crate) fn reload_usage() {
    USAGE.lock().unwrap().loaded = false;
}

fn file_stamp(path: Option<PathBuf>) -> Option<SystemTime> {
    path.and_then(|p| std::fs::metadata(p).ok()).and_then(|m| m.modified().ok())
}

/// The use counts and the picks, read from their files when they were not read yet or when a file's date is not the one they were
/// read at: the dock and the main app are two processes that both write them (a choice made in the dock's Start must count in the
/// main app's file search at the next keystroke, not at the next start). Two looks at a file's date for every search.
fn with_store<R>(f: impl FnOnce(&mut Usage) -> R) -> R {
    let mut u = USAGE.lock().unwrap();
    let stamps = [file_stamp(usage_path()), file_stamp(picks_path())];
    if !u.loaded || u.stamps != stamps {
        u.loaded = true;
        u.stamps = stamps;
        u.map.clear();
        if let Some(text) = usage_path().and_then(|p| std::fs::read(p).ok()) {
            // entry by entry: one this version can't read does not cost the others
            let raw: HashMap<String, serde_json::Value> = serde_json::from_slice(&text).unwrap_or_default();
            u.map = raw.into_iter().filter_map(|(k, v)| serde_json::from_value(v).ok().map(|u| (k, u))).collect();
        }
        u.picks = picks_path().and_then(|p| std::fs::read(p).ok()).map(|text| parse_picks(&text)).unwrap_or_default();
    }
    f(&mut u)
}

fn with_usage<R>(f: impl FnOnce(&mut HashMap<String, Use>) -> R) -> R {
    with_store(|u| f(&mut u.map))
}

/// How much use lifts an item: grows with the count, fades over weeks without use.
fn boost(u: &Use) -> i32 {
    let days = now_secs().saturating_sub(u.last) as f64 / 86_400.0;
    let recency = 1.0 / (1.0 + days / 14.0);
    ((u.count as f64).ln_1p() * 60.0 * recency).min(240.0) as i32
}

/// The item was opened after `query` was typed: its use is counted ([`remember`]) and the choice is kept for those letters
/// ([`remember_pick`]).
pub(crate) fn remember_for(query: &str, item: &Item) {
    // A directly entered address can contain private query parameters. Bookmarks still count as before.
    if item.section == Section::Web && matches!(item.target, Target::Url { .. }) {
        return;
    }
    remember(item);
    remember_pick(query, &item.target);
}

pub(crate) fn remember(item: &Item) {
    // a typed web search or calculation is not something to offer again (and stays off the disk), nor is a command
    if matches!(item.target, Target::Web { .. } | Target::Calc { .. } | Target::Command { .. }) {
        return;
    }
    let key = item.target.key();
    let snapshot = with_usage(|m| {
        let e = m.entry(key).or_insert_with(|| Use { count: 0, last: 0, title: item.title.clone(), detail: item.detail.clone(), target: item.target.clone() });
        e.count += 1;
        e.last = now_secs();
        e.title = item.title.clone();
        e.detail = item.detail.clone();
        // a long tail of one-off items is not worth keeping
        if m.len() > 600 {
            let mut v: Vec<(String, i32, u64)> = m.iter().map(|(k, u)| (k.clone(), boost(u), u.last)).collect();
            v.sort_by_key(|(_, b, last)| (*b, *last));
            for (k, _, _) in v.into_iter().take(m.len() - 500) {
                m.remove(&k);
            }
        }
        serde_json::to_vec(m).ok()
    });
    if let (Some(bytes), Some(path)) = (snapshot, usage_path()) {
        std::thread::spawn(move || {
            static WRITE: Mutex<()> = Mutex::new(());
            let _g = WRITE.lock().unwrap();
            let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        });
    }
}

// ---------------------------------------------------------------------------------------------
// What was chosen for what was typed (`quicksearch-picks.json` next to settings.toml)
//
// The use counts above say what is opened often. They do not say what the user MEANS by two letters: "ph" matches Phone Link by its
// first letters and Photoshop by a word, and the one the user opens after typing "ph" is the answer. So every choice made with a
// query in the box is kept under that query (folded, as the matching folds it), and at the next search:
// * an item chosen for these letters is lifted in its own section (`pick_points`, up to 800: above a better match by name), and
// * the item the picks speak for most becomes the first row, whatever its kind, under "En iyi eşleşme" (`merge_with`): Enter opens
//   what was opened the last times.
// A choice counts in full for the very letters it was made with, less for a shorter or a longer query that begins the same way
// (typed "pho" then, "ph" now), and fades over months without use. A web search is never kept (as its use is not): what was typed
// to be looked up on the web stays off the disk.

/// One choice: how often, and when last (seconds since 1970).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub(crate) struct Pick {
    count: u32,
    last: u64,
}

/// Folded query -> the key of what was opened (`Target::key`) -> the choice.
pub(crate) type Picks = HashMap<String, HashMap<String, Pick>>;

/// How many typed queries are kept, and how many choices under each.
const MAX_PICK_QUERIES: usize = 400;
const MAX_PICKS_PER_QUERY: usize = 6;
/// A query is kept up to this many characters (a longer one is a sentence, not a habit).
const MAX_PICK_QUERY_CHARS: usize = 48;
/// What a choice is worth for a query that is not the one it was made with: the user typed more then (and less now), or less then.
const PICK_TYPED_MORE: f64 = 0.6;
const PICK_TYPED_LESS: f64 = 0.4;
/// A choice loses half its weight in this many days without being made again.
const PICK_HALF_DAYS: f64 = 60.0;
/// The weight from which an item is the best match: one choice for these very letters within about two months, or more than one
/// for letters that begin the same way.
const BEST_MIN: f64 = 0.5;

fn picks_path() -> Option<PathBuf> {
    crate::settings::app_dir().map(|d| d.join("quicksearch-picks.json"))
}

/// The picks file (a query whose entry this version cannot read does not cost the others).
pub(crate) fn parse_picks(json: &[u8]) -> Picks {
    let raw: HashMap<String, serde_json::Value> = serde_json::from_slice(json).unwrap_or_default();
    raw.into_iter().filter_map(|(q, v)| serde_json::from_value::<HashMap<String, Pick>>(v).ok().map(|m| (q, m))).filter(|(_, m)| !m.is_empty()).collect()
}

/// The query as the picks know it: folded like the matching folds it, without the spaces around it, not longer than a habit is.
pub(crate) fn pick_query(query: &str) -> String {
    fold(query.trim()).chars().take(MAX_PICK_QUERY_CHARS).collect()
}

/// Notes that `key` was opened after `query` was typed, at `now`. False when there is nothing to note (no query). Keeps the list
/// small: the weakest choice of a query goes when it has more than [`MAX_PICKS_PER_QUERY`], and the queries not chosen from for the
/// longest go when there are more than [`MAX_PICK_QUERIES`].
pub(crate) fn note_pick(picks: &mut Picks, query: &str, key: &str, now: u64) -> bool {
    let q = pick_query(query);
    if q.is_empty() {
        return false;
    }
    let chosen = picks.entry(q).or_default();
    let p = chosen.entry(key.to_string()).or_insert(Pick { count: 0, last: 0 });
    p.count = p.count.saturating_add(1);
    p.last = now;
    while chosen.len() > MAX_PICKS_PER_QUERY {
        let Some(weakest) = chosen.iter().filter(|(k, _)| k.as_str() != key).min_by_key(|(_, p)| (p.count, p.last)).map(|(k, _)| k.clone()) else { break };
        chosen.remove(&weakest);
    }
    if picks.len() > MAX_PICK_QUERIES {
        let mut by_age: Vec<(u64, String)> = picks.iter().map(|(q, m)| (m.values().map(|p| p.last).max().unwrap_or(0), q.clone())).collect();
        by_age.sort();
        for (_, q) in by_age.into_iter().take(picks.len() - MAX_PICK_QUERIES * 9 / 10) {
            picks.remove(&q);
        }
    }
    true
}

/// What the picks say for the folded query `q` at `now`: the key of each item that was chosen for these letters, or for letters that
/// begin the same way, and how much speaks for it. One pass over the picks for a search, not one for every candidate.
pub(crate) fn pick_weights(picks: &Picks, q: &str, now: u64) -> HashMap<String, f64> {
    let mut out: HashMap<String, f64> = HashMap::new();
    if q.is_empty() {
        return out;
    }
    for (typed, chosen) in picks {
        let closeness = if typed == q {
            1.0
        } else if typed.starts_with(q) {
            PICK_TYPED_MORE
        } else if q.starts_with(typed.as_str()) {
            PICK_TYPED_LESS
        } else {
            continue;
        };
        for (key, p) in chosen {
            let days = now.saturating_sub(p.last) as f64 / 86_400.0;
            *out.entry(key.clone()).or_default() += closeness * p.count as f64 * 0.5f64.powf(days / PICK_HALF_DAYS);
        }
    }
    out
}

/// What a weight lifts an item by in its own section: 277 for one fresh choice (more than the step from a match at a word's start to
/// a match at the name's start, so one choice is enough to put the chosen one first), up to 800.
pub(crate) fn pick_points(weight: f64) -> i32 {
    (weight.max(0.0).ln_1p() * 400.0).min(800.0) as i32
}

/// The key of the item that would be the best match for these weights, if any is: the heaviest from [`BEST_MIN`] on.
#[cfg(any(windows, test))]
fn best_key(weights: &HashMap<String, f64>) -> Option<&String> {
    weights.iter().filter(|(_, w)| **w >= BEST_MIN).max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal).then_with(|| b.0.cmp(a.0))).map(|(k, _)| k)
}

/// Keeps the choice of `target` for the typed `query` (not a web search, not without a query). The use count is another matter
/// ([`remember`]).
pub(crate) fn remember_pick(query: &str, target: &Target) {
    if matches!(target, Target::Web { .. } | Target::Calc { .. } | Target::Command { .. }) {
        return;
    }
    let key = target.key();
    let snapshot = with_store(|u| note_pick(&mut u.picks, query, &key, now_secs()).then(|| serde_json::to_vec(&u.picks).ok()).flatten());
    if let (Some(bytes), Some(path)) = (snapshot, picks_path()) {
        std::thread::spawn(move || {
            static WRITE: Mutex<()> = Mutex::new(());
            let _g = WRITE.lock().unwrap();
            let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        });
    }
}

/// Forgets what was opened (issue 1230: a recent item could not be taken off the list): `Some(key)` one item, its use and every
/// choice made for it; `None` all of them, the use counts and the choices, so the recent list is empty and nothing typed is kept.
/// Only the memory: no file the items stand for is touched.
pub(crate) fn forget(key: Option<&str>) {
    let (usage, picks) = with_store(|u| {
        forget_in(&mut u.map, &mut u.picks, key);
        (serde_json::to_vec(&u.map).ok(), serde_json::to_vec(&u.picks).ok())
    });
    for (bytes, path) in [(usage, usage_path()), (picks, picks_path())] {
        if let (Some(bytes), Some(path)) = (bytes, path) {
            std::thread::spawn(move || {
                static WRITE: Mutex<()> = Mutex::new(());
                let _g = WRITE.lock().unwrap();
                let tmp = path.with_extension(format!("json.{}.forget.tmp", std::process::id()));
                if std::fs::write(&tmp, bytes).is_ok() {
                    let _ = std::fs::rename(&tmp, &path);
                }
            });
        }
    }
}

/// [`forget`] on the two maps (pure).
fn forget_in(map: &mut HashMap<String, Use>, picks: &mut Picks, key: Option<&str>) {
    match key {
        Some(k) => {
            map.remove(k);
            for choices in picks.values_mut() {
                choices.remove(k);
            }
            picks.retain(|_, choices| !choices.is_empty());
        }
        None => {
            map.clear();
            picks.clear();
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Matching and ranking (pure)

/// Lower case without Turkish / accented letters' marks, through the shared search folding:
/// "Şarkı" and "sarki" match, and an Arabic name folds the way the folder filter folds it.
pub fn fold(s: &str) -> String {
    rf_core::entry::fold_search(s)
}

/// A folded query, read once for all the names it is compared with. One keystroke compares the query
/// with every app, every settings entry and every file name the index gives back, and what only
/// depends on the query — its letters without the spaces, its words, how long it is — was worked out
/// again for each of those names. `want` and `tokens` are only made for a query with spaces in it,
/// the only kind that reads them, so a one-word query makes neither.
pub(crate) struct ParsedQuery {
    folded: String,
    /// The query's letters with the spaces taken out ("one note" → `onenote`), for finding a name
    /// written as one word.
    want: Vec<char>,
    /// Where each word of the query sits in `folded`, as `split_whitespace` gives them.
    tokens: Vec<(usize, usize)>,
    char_len: usize,
    has_space: bool,
}

impl ParsedQuery {
    pub(crate) fn new(folded: String) -> Self {
        let mut char_len = 0;
        let mut has_space = false;
        for c in folded.chars() {
            char_len += 1;
            has_space |= c.is_whitespace();
        }
        let (want, tokens) = if has_space {
            let want = folded.chars().filter(|c| !c.is_whitespace()).collect();
            let mut tokens = Vec::new();
            let mut start = None;
            for (i, c) in folded.char_indices() {
                if c.is_whitespace() {
                    if let Some(s) = start.take() {
                        tokens.push((s, i));
                    }
                } else if start.is_none() {
                    start = Some(i);
                }
            }
            if let Some(s) = start {
                tokens.push((s, folded.len()));
            }
            (want, tokens)
        } else {
            (Vec::new(), Vec::new())
        };
        Self { folded, want, tokens, char_len, has_space }
    }

    pub(crate) fn folded(&self) -> &str {
        &self.folded
    }

    pub(crate) fn char_len(&self) -> usize {
        self.char_len
    }

    pub(crate) fn has_space(&self) -> bool {
        self.has_space
    }

    pub(crate) fn tokens(&self) -> impl Iterator<Item = &str> {
        self.tokens.iter().map(|&(a, b)| &self.folded[a..b])
    }

    pub(crate) fn token_count(&self) -> usize {
        self.tokens.len()
    }
}

/// How well `name` matches the folded query `q`: whole name, start, start of a word, anywhere.
/// `None`: no match.
pub fn score(name: &str, q: &str) -> Option<i32> {
    score_with(name, q, false)
}

/// `score`, and for app names also the initials of their words ("vsc" → Visual Studio Code;
/// for page titles and file names that matched too much by chance).
pub(crate) fn score_with(name: &str, q: &str, initials: bool) -> Option<i32> {
    score_parsed(name, &ParsedQuery::new(q.to_string()), initials)
}

/// [`score_with`] for a query that is read already ([`ParsedQuery`]).
fn score_parsed(name: &str, q: &ParsedQuery, initials: bool) -> Option<i32> {
    score_folded(&fold(name), q, initials)
}

/// [`score_with`] for a name that is folded already (a list of many names folds them once and compares at every keystroke).
pub(crate) fn score_folded(n: &str, parsed: &ParsedQuery, initials: bool) -> Option<i32> {
    let q = parsed.folded();
    if q.is_empty() {
        return Some(0);
    }
    let short = (40 - n.chars().count() as i32).max(0);
    if n == q {
        return Some(1000);
    }
    if n.starts_with(q) {
        return Some(800 + short);
    }
    let is_start = |i: usize| i == 0 || !n[..i].chars().next_back().is_some_and(char::is_alphanumeric);
    // one walk over where the query sits in the name: a word's start anywhere wins over the first
    // place it sits, so the first place is only kept until the walk is done
    let mut first = None;
    for (i, _) in n.match_indices(q) {
        if is_start(i) {
            return Some(600 + short);
        }
        first.get_or_insert(i);
    }
    if let Some(i) = first {
        return Some(400 - (i as i32).min(100) + short / 2);
    }
    if initials && parsed.char_len() >= 2 {
        // initials: each query letter starts a word, in order, read off the name as they are needed
        let mut want = q.chars();
        let mut next = want.next();
        let mut after_letter = false;
        for c in n.chars() {
            let starts = !after_letter;
            after_letter = c.is_alphanumeric();
            if starts && next == Some(c) {
                next = want.next();
                if next.is_none() {
                    break;
                }
            }
        }
        if next.is_none() {
            return Some(300 + short / 2);
        }
    }
    // A query typed with spaces still finds a name written as one word. Issue 2395.
    // The spaces go out of the query and the name loses its separators. The match
    // must start where a word of the name starts so it stays below every older match.
    if parsed.has_space() && parsed.want.len() >= 2 {
        let want = &parsed.want;
        let mut after_letter = false;
        for (i, c) in n.char_indices() {
            let starts = !after_letter;
            after_letter = c.is_alphanumeric();
            if starts && after_letter && c == want[0] && n[i..].chars().filter(|c| c.is_alphanumeric()).take(want.len()).eq(want.iter().copied()) {
                return Some(200 + short / 2);
            }
        }
    }
    None
}

/// [`score`] for a file's name: a query of several words that is nowhere in the name as it was typed also finds the names that hold
/// every one of its words, in any order. "26h2 .iso" found nothing beside "Windows11 26H2.iso", as the space was looked for too.
/// Such a name stays below every other match.
pub(crate) fn file_score(name: &str, q: &ParsedQuery) -> Option<i32> {
    let n = fold(name);
    score_folded(&n, q, false).or_else(|| {
        (q.has_space() && q.tokens().all(|w| n.contains(w))).then(|| 100 + (40 - n.chars().count() as i32).max(0) / 2)
    })
}

/// What the file index is asked for: it looks for one text, so of several words it gets the longest and [`file_score`] picks from
/// what comes back. A pattern goes to it as it is, and so do `ext:` words.
fn index_query(query: &str) -> &str {
    let query = query.trim();
    if query.contains(['*', '?']) || rf_core::namefilter::has_ext_word(query) {
        return query;
    }
    query.split_whitespace().rev().max_by_key(|w| w.chars().count()).unwrap_or(query)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Target {
    App { id: String, name: String },
    Path { path: PathBuf, dir: bool },
    Url { url: String },
    Web { query: String },
    /// A page of Windows' Settings, a setting on one, or a Control Panel task or tool (`settings_rows.rs`): how it is opened, as
    /// `rf_win::settingscat::Launch` writes it, and its name.
    Setting { launch: String, name: String },
    /// The answer to a typed calculation (`calc.rs`): copied, never opened or remembered.
    Calc { result: String },
    /// The Recycle Bin (issue 3208): none of the search's sources stands for it, so it is offered
    /// by its own name and opens in rustyfiles.
    RecycleBin,
    /// A command for the open folder (`commands.rs`): nothing to remember, it depends on where it was typed.
    Command { does: commands::Does },
}

impl Target {
    pub(crate) fn key(&self) -> String {
        match self {
            Target::App { id, .. } => format!("app:{id}"),
            Target::Path { path, .. } => format!("path:{}", path.to_string_lossy().to_lowercase()),
            Target::Url { url } => format!("url:{url}"),
            Target::Web { query } => format!("web:{query}"),
            Target::Setting { launch, name } => format!("setting:{launch}:{}", name.to_lowercase()),
            Target::Calc { result } => format!("calc:{result}"),
            Target::RecycleBin => "recycle-bin".to_string(),
            Target::Command { does } => format!("command:{does:?}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section {
    /// A command for the open folder (`commands.rs`): typed for exactly this.
    Command,
    /// In the folder of the rustyfiles window the search was opened from (`Settings::quick_search_here`).
    Here,
    Recent,
    /// The answer to a typed calculation: above everything else, without a header.
    Calc,
    /// The one item the picks speak for most for this query (`merge_with`): first, whatever its kind.
    Best,
    Apps,
    /// Windows' settings and tools: before the files, as Windows' own search has them (seven files named like the query would push
    /// the page the user wants out of sight).
    Settings,
    Files,
    Bookmarks,
    Web,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub target: Target,
    pub title: String,
    pub detail: String,
    pub section: Section,
    pub score: i32,
}

/// Everything found for one query, in the order shown.
pub struct Found {
    pub items: Vec<Item>,
    /// The file index is still being built: files may be missing.
    pub index_building: bool,
    /// No file index (turned off in Settings): no files at all.
    pub index_off: bool,
}

pub(crate) fn web_url(engine: WebSearch, q: &str) -> String {
    let enc: String = q
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            b' ' => "+".to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    match engine {
        // (off, there is no row that would ask for the address)
        WebSearch::Google | WebSearch::Off => format!("https://www.google.com/search?q={enc}"),
        WebSearch::Bing => format!("https://www.bing.com/search?q={enc}"),
        WebSearch::DuckDuckGo => format!("https://duckduckgo.com/?q={enc}"),
        WebSearch::Brave => format!("https://search.brave.com/search?q={enc}"),
        WebSearch::Yandex => format!("https://yandex.com/search/?text={enc}"),
    }
}

pub(crate) fn engine_name(engine: WebSearch) -> &'static str {
    match engine {
        WebSearch::Google => "Google",
        WebSearch::Bing => "Bing",
        WebSearch::DuckDuckGo => "DuckDuckGo",
        WebSearch::Brave => "Brave Search",
        WebSearch::Yandex => "Yandex",
        WebSearch::Off => "",
    }
}

pub(crate) fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.to_string_lossy().into_owned())
}

/// Recognizes a whole web address without turning a file name or search phrase into a URL.
fn direct_web_url(query: &str) -> Option<String> {
    let query = query.trim();
    if query.chars().any(|c| c.is_whitespace() || c.is_control() || c == '\\') {
        return None;
    }
    let inferred_scheme = query.get(..4).is_some_and(|prefix| prefix.eq_ignore_ascii_case("www."));
    let url = if inferred_scheme {
        format!("https://{query}")
    } else {
        let (scheme, _) = query.split_once("://")?;
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return None;
        }
        query.to_string()
    };
    // Parse for authority validation but keep the original spelling, including any fragment.
    let uri = url.parse::<ureq::http::Uri>().ok()?;
    let authority = uri.authority()?;
    let host = authority.host();
    if authority.as_str().contains('@')
        || !host.chars().any(|c| c.is_ascii_alphanumeric())
        || (host.len() < authority.as_str().len() && authority.port_u16().is_none())
        || (inferred_scheme && host.eq_ignore_ascii_case("www."))
    {
        return None;
    }
    Some(url)
}

/// `%NAME%` replaced by that environment variable's value; a name that is not set stays as written, and so does a lone `%`.
fn expand_percent_vars(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.contains('%') {
        return std::borrow::Cow::Borrowed(s);
    }
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%').map(|end| (end, std::env::var(&after[..end]))) {
            Some((end, Ok(value))) if end > 0 => {
                out.push_str(&value);
                rest = &after[end + 1..];
            }
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    std::borrow::Cow::Owned(out)
}

/// The drive path a query spells out, whether it exists or not.
fn typed_drive_path(query: &str) -> Option<PathBuf> {
    let query = query.trim();
    // Explorer copies paths in double quotes, and PowerShell can quote them either way.
    let query = query.strip_prefix('"').and_then(|path| path.strip_suffix('"'))
        .or_else(|| query.strip_prefix('\'').and_then(|path| path.strip_suffix('\'')))
        .unwrap_or(query);
    // "%appdata%" and "%temp%\logs" are paths too, as in Win+R and the address bar (Discord, 2026-12-17: they went to the web search)
    let query = expand_percent_vars(query);
    let path = Path::new(&*query);
    // A popup has no current folder to resolve relative paths against. A pasted network share
    // can stall on an offline server, so only drive paths are looked up here.
    if !path.is_absolute() || !matches!(path.components().next(), Some(std::path::Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_))) {
        return None;
    }
    Some(path.to_path_buf())
}

fn path_item(path: PathBuf, dir: bool) -> Item {
    Item {
        title: file_name(&path),
        detail: path.parent().map(|parent| parent.display().to_string()).unwrap_or_default(),
        target: Target::Path { path, dir },
        section: Section::Files,
        score: 0,
    }
}

/// The letter of a query that names a whole drive: "C:", and "C:\" with it.
#[cfg(windows)]
fn typed_drive(query: &str) -> Option<char> {
    let mut letters = query.trim().chars();
    let letter = letters.next().filter(char::is_ascii_alphabetic)?;
    matches!(letters.as_str(), ":" | ":\\" | ":/").then_some(letter)
}

/// How long a typed drive may take to tell its name.
#[cfg(windows)]
const DRIVE_WAIT: Duration = Duration::from_millis(300);

/// The drive a query names, under its name in the sidebar. WHY "C:" too: it is what a drive is called, and it found only the web
/// search. (For Windows it is the folder the program was last in on that drive, which a search box has none of.)
#[cfg(windows)]
fn typed_drive_item(query: &str) -> Option<Item> {
    let drive = rf_win::drives::drive_within(typed_drive(query)?, DRIVE_WAIT)?;
    Some(Item { title: crate::places::drive_name(&drive), ..path_item(drive.root, true) })
}

/// Resolve a complete drive path directly, even when it has not been indexed.
fn direct_file_path(query: &str) -> Option<Item> {
    #[cfg(windows)]
    if typed_drive(query).is_some() {
        return typed_drive_item(query);
    }
    let path = typed_drive_path(query)?;
    let metadata = std::fs::metadata(&path).ok()?;
    (metadata.is_file() || metadata.is_dir()).then(|| path_item(path, metadata.is_dir()))
}

/// The most rows shown for a typed path that does not exist (yet).
const MAX_NEAR_PATHS: usize = 8;

/// What a typed drive path that does not exist comes closest to: the entries of its folder that start with its last part (it is still
/// being typed), else the nearest folder above it that is there. Such a path had nothing but the web search (Discord, 2026-12-26).
fn near_paths(query: &str) -> Vec<Item> {
    let Some(path) = typed_drive_path(query) else { return Vec::new() };
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else { return Vec::new() };
    let start = name.to_string_lossy().to_lowercase();
    let mut near: Vec<(bool, String, PathBuf)> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_lowercase();
            name.starts_with(&start).then(|| (!e.path().is_dir(), name, e.path()))
        })
        .collect();
    if near.is_empty() {
        return folder.ancestors().find(|a| a.is_dir()).map(|a| path_item(a.to_path_buf(), true)).into_iter().collect();
    }
    // folders first, then by name
    near.sort();
    near.truncate(MAX_NEAR_PATHS);
    near.into_iter().map(|(file, _, path)| path_item(path, !file)).collect()
}

/// Searches every source for `query` (blocks: run off the UI thread).
/// `here`: the folder the commands are for, when they are on (`Settings::quick_search_commands`); `None` in it: no folder is open.
/// `first`: the folder whose items come first, when that is on (`Settings::quick_search_here`).
fn search(query: &str, engine: WebSearch, with_bookmarks: bool, index_on: bool, show_recent: bool, here: Option<Option<&commands::Here>>, first: Option<&commands::Here>) -> Found {
    if let Some(url) = direct_web_url(query) {
        let item = Item { title: url.clone(), detail: t!("Tarayıcıda aç").to_string(), target: Target::Url { url }, section: Section::Web, score: 0 };
        return Found { items: vec![item], index_building: false, index_off: false };
    }
    if let Some(item) = direct_file_path(query) {
        return Found { items: vec![item], index_building: false, index_off: false };
    }
    let near = near_paths(query);
    if !near.is_empty() {
        let ranking = Ranking::for_query(query);
        let items = near.into_iter().chain(search_local_with(query, engine, false, &[], &ranking)).collect();
        return Found { items, index_building: false, index_off: false };
    }
    if fold(query.trim()).is_empty() {
        // nothing typed: what was opened most lately, unless the setting says to show nothing (`quick_search_recent`)
        return Found { items: if show_recent { recent() } else { Vec::new() }, index_building: false, index_off: false };
    }
    let commands = here.map(|here| commands::found(query, here)).unwrap_or_default();
    if commands.alone {
        return Found { items: commands.rows, index_building: false, index_off: false };
    }
    // one ranking for the whole query: the local rows, the open folder's, the files, the near apps and the merge all lift by the same
    // snapshot
    let ranking = Ranking::for_query(query);
    let mut local = search_local_with(query, engine, with_bookmarks, &[], &ranking);
    // (both ask the file index: at the same time, so that the list does not come later for it)
    let (mut near, mut files) = std::thread::scope(|s| {
        let near = first.map(|first| s.spawn(|| search_here(query, first, index_on, &ranking)));
        let files = search_files_ranked(query, index_on, &ranking);
        (near.and_then(|t| t.join().ok()).unwrap_or_default(), files)
    });
    let answer = crate::calc::answer(query);
    // the apps stand above the files: one that is only nearly what was typed comes when nothing at all is exactly it
    if !files.exact && near.is_empty() && answer.is_none() && local.iter().all(|i| i.section == Section::Web) {
        local.splice(0..0, near_apps(query, files.near, &ranking));
    }
    // the "*" of a multiplication is not a wildcard: what the index matched with it is noise
    if answer.is_some() && query.contains('*') {
        files.items.clear();
        near.clear();
    }
    // (listed once, where it is first)
    if !near.is_empty() {
        let listed: std::collections::HashSet<String> = near.iter().map(|i| i.target.key()).collect();
        local.retain(|i| !listed.contains(&i.target.key()));
        files.items.retain(|i| !listed.contains(&i.target.key()));
    }
    near.extend(merge_with(ranking.weights(), local, files.items));
    let mut items = commands::with(commands, near);
    if let Some(result) = answer {
        items.insert(0, calc_item(result));
    }
    Found { items, index_building: files.index_building, index_off: files.index_off }
}

/// The most rows for the open folder: what else is found stays in sight below them.
const MAX_HERE: usize = 6;

/// What matches in the open folder, its own items before what lies in its folders (those need the file index).
fn search_here(query: &str, here: &commands::Here, index_on: bool, ranking: &Ranking) -> Vec<Item> {
    let q = ParsedQuery::new(fold(query.trim()));
    let glob = query.contains(['*', '?']).then(|| rf_win::search::name_matcher(query));
    let rank = |name: &str| match &glob {
        Some(matches) => matches(name).then_some(500),
        None => file_score(name, &q),
    };
    let row = |score: i32, path: PathBuf, dir: bool, detail: String| {
        let title = file_name(&path);
        let target = Target::Path { path, dir };
        Item { score: score + ranking.lift(&target), title, detail, section: Section::Here, target }
    };
    let best = |mut rows: Vec<Item>, most: usize| {
        rows.sort_by_key(|i| std::cmp::Reverse(i.score));
        rows.truncate(most);
        rows
    };
    let mut own: Vec<(i32, &rf_core::Entry)> = here.shown().filter_map(|e| Some((rank(&e.name)?, e))).collect();
    own.sort_by_key(|(s, _)| std::cmp::Reverse(*s));
    // (cut before the paths are made: a letter is in most names of a large folder)
    own.truncate(MAX_FILE_RESULT_LIMIT);
    let mut items = best(own.into_iter().map(|(s, e)| row(s, here.folder.join(&*e.name), e.is_dir(), String::new())).collect(), MAX_HERE);
    if index_on && items.len() < MAX_HERE {
        let hidden = INCLUDE_HIDDEN.load(std::sync::atomic::Ordering::Relaxed);
        let below = rf_win::indexer::search_ranked_entries(index_query(query), &here.folder, hidden, false, MAX_FILE_RESULT_LIMIT, &rank).unwrap_or_default();
        let below = below.into_iter().filter_map(|(s, path, dir)| {
            let place = place_below(&here.folder, &path)?;
            Some(row(s - path.components().count() as i32 * 4, path, dir, place))
        });
        items.extend(best(below.collect(), MAX_HERE - items.len()));
    }
    items
}

/// Where `path`, found by the index under `folder`, lies from there on. None for what the folder shows itself, and for the folder: the
/// index answers with that one too. Counted, not compared: the folder may have been typed in another case than the disk's.
fn place_below(folder: &Path, path: &Path) -> Option<String> {
    let between: PathBuf = path.parent()?.components().skip(folder.components().count()).collect();
    (!between.as_os_str().is_empty()).then(|| between.display().to_string())
}

/// The row of a typed calculation's answer.
pub(crate) fn calc_item(result: String) -> Item {
    Item { title: result.clone(), detail: t!("Panoya kopyala").to_string(), target: Target::Calc { result }, section: Section::Calc, score: 0 }
}

/// Whether the app `id` is among the installed apps. An empty list (not read yet, or the read failed) keeps everything: nothing is
/// taken away on a guess.
fn still_installed(id: &str, installed: &[rf_win::apps::App]) -> bool {
    installed.is_empty() || installed.iter().any(|a| a.id.eq_ignore_ascii_case(id))
}

/// IDs and last use only. The Dock resolves these against its current list of installed apps.
#[cfg(windows)]
pub(crate) fn recent_app_ids() -> Vec<(u64, String)> {
    with_usage(|m| m.values().filter_map(|u| match &u.target {
        Target::App { id, .. } => Some((u.last, id.clone())),
        _ => None,
    }).collect())
}

/// What was opened most lately, for an empty query.
pub(crate) fn recent() -> Vec<Item> {
    let used: HashMap<String, Use> = with_usage(|m| m.clone());
    let mut v: Vec<&Use> = used.values().filter(|u| !matches!(u.target, Target::Web { .. })).collect();
    v.sort_by_key(|u| std::cmp::Reverse(boost(u)));
    // a file deleted since is left out, and so is an app that is no longer installed (the usage memory kept FL Studio 2025 after it was replaced by 2026)
    let installed = apps();
    v.into_iter()
        .filter(|u| !matches!(&u.target, Target::Path { path, .. } if !path.exists()))
        .filter(|u| match &u.target {
            Target::App { id, .. } => still_installed(id, &installed),
            _ => true,
        })
        .take(8)
        .map(|u| Item { target: u.target.clone(), title: u.title.clone(), detail: u.detail.clone(), section: Section::Recent, score: 0 })
        .collect()
}

/// The list for the window's first frame, or `None` when it is not there within `limit`: a file on a sleeping or network drive, or the
/// very first list of the apps, must not hold the window back. `read` runs on a thread of its own, as [`recent`] may block.
fn list_within(limit: Duration, read: impl FnOnce() -> Vec<Item> + Send + 'static) -> Option<Vec<Item>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(read());
    });
    rx.recv_timeout(limit).ok()
}

/// The Recycle Bin as a search result when the query matches its name: the interface language's
/// name, and the English and Turkish names beside it, so "recycle" finds it in any language.
/// `q` is folded, as in [`search_local`].
fn recycle_bin_item(q: &ParsedQuery, lift: &impl Fn(&Target) -> i32) -> Option<Item> {
    let title = t!("Geri dönüşüm kutusu");
    let s = [title, "Recycle Bin", "Geri dönüşüm kutusu"].iter().filter_map(|name| score_parsed(name, q, true)).max()?;
    let target = Target::RecycleBin;
    Some(Item { score: s + lift(&target), title: title.to_string(), detail: t!("Klasör").to_string(), section: Section::Apps, target })
}

/// How well an app matches the folded query: by its display name, or a little lower by the file name of its program or a short
/// name it is known by (`run_names.rs`).
fn app_score(id: &str, name: &str, q: &ParsedQuery) -> Option<i32> {
    let by_file = crate::run_names::app_file_stem(id).and_then(|stem| score_parsed(&stem, q, false));
    let by_known = crate::run_names::known_names(id).iter().filter_map(|known| score_parsed(known, q, false)).max();
    score_parsed(name, q, true).max(by_file.max(by_known).map(|s| s - FILE_NAME_MATCH))
}

/// The apps that match, `listed` before the shortcuts pinned to Start (`pinned`, issue 4730), so that with equal points the app comes
/// first. A shortcut named as an app is left out: the app stands for it, as it does for a Start menu shortcut.
fn app_items(listed: &[rf_win::apps::App], pinned: &[rf_win::apps::App], q: &ParsedQuery, lift: &impl Fn(&Target) -> i32) -> Vec<Item> {
    let found = |app: &rf_win::apps::App| {
        let t = Target::App { id: app.id.clone(), name: app.name.clone() };
        let s = app_score(&app.id, &app.name, q)?;
        Some(Item { score: s + lift(&t), title: app.name.clone(), detail: String::new(), section: Section::Apps, target: t })
    };
    let mut items: Vec<Item> = listed.iter().filter_map(found).collect();
    let an_app_has_it = |name: &str| listed.iter().any(|a| a.name.trim().to_lowercase() == name.trim().to_lowercase());
    items.extend(pinned.iter().filter_map(found).filter(|i| !an_app_has_it(&i.title)));
    items
}

/// The sources that need no file index and answer at once: installed apps, bookmarks (when asked for) and the web search, in that
/// order. The dock's search shows these on every keystroke and the files when they arrive. `query` must not be blank.
pub(crate) fn search_local(query: &str, engine: WebSearch, with_bookmarks: bool) -> Vec<Item> {
    search_local_with(query, engine, with_bookmarks, &[], &Ranking::for_query(query))
}

/// What Start's search shows before the files come: the place a typed path names (`C:\Tools`, `%appdata%`), as HyperSearch has it, or
/// [`search_local_with`]. WHY: the path was looked up by HyperSearch alone, and Start offered to search the web for `%appdata%`
/// (Discord, 2026-12-30).
pub(crate) fn search_start(query: &str, engine: WebSearch, with_bookmarks: bool, pinned: &[rf_win::apps::App], ranking: &Ranking) -> Vec<Item> {
    if let Some(item) = direct_file_path(query) {
        return vec![item];
    }
    near_paths(query).into_iter().chain(search_local_with(query, engine, with_bookmarks, pinned, ranking)).collect()
}

/// [`search_local`] with the shortcuts pinned to Start among the apps.
pub(crate) fn search_local_with(query: &str, engine: WebSearch, with_bookmarks: bool, pinned: &[rf_win::apps::App], ranking: &Ranking) -> Vec<Item> {
    let q = ParsedQuery::new(fold(query.trim()));
    let lift = |t: &Target| ranking.lift(t);
    let mut items = Vec::new();
    // apps: by their display name, and by the file name of their program (`cmd` finds "Komut İstemi"; see `run_names.rs`). A match on
    // the program's name ranks a little below the same kind of match on the display name.
    let listed = apps();
    let mut a = app_items(&listed, pinned, &q, &lift);
    // a run command, as Windows' search and the Run box have it: the query IS the name of a program (`dxdiag`, `regedit`,
    // `services.msc`). Not offered when an app in the list is that very program (the app's own row stands for it).
    if let Some(exe) = crate::run_names::resolve(query.trim()) {
        let wanted = crate::run_names::stem_of(query.trim());
        let an_app_is_it = listed.iter().any(|app| crate::run_names::app_file_stem(&app.id).is_some_and(|s| s == wanted) || crate::run_names::known_names(&app.id).contains(&wanted.as_str()));
        if !an_app_is_it {
            let folder = exe.parent().map(|d| d.display().to_string()).unwrap_or_default();
            let t = Target::Path { path: exe.clone(), dir: false };
            a.push(Item { score: RUN_COMMAND + lift(&t), title: file_name(&exe), detail: format!("{} · {folder}", t!("Komut")), section: Section::Apps, target: t });
        }
    }
    a.sort_by_key(|i| std::cmp::Reverse(i.score));
    items.extend(a.into_iter().take(MAX_APPS));
    // the Recycle Bin by its name (issue 3208): it is no app, setting, bookmark or file, so no
    // source above offers it and Start search could not find it at all
    if let Some(item) = recycle_bin_item(&q, &lift) {
        items.push(item);
    }
    // Windows' settings and tools, from Windows' own catalogue (read in the background the first time: no rows until it is there)
    items.extend(crate::settings_rows::find(&q, &lift));
    // bookmarks
    if with_bookmarks {
        let mut b: Vec<Item> = bookmarks()
            .iter()
            .filter_map(|bm| {
                let host = bm.url.split("://").nth(1).unwrap_or("").split('/').next().unwrap_or("").trim_start_matches("www.");
                let s = score_parsed(&bm.name, &q, false).or_else(|| score_parsed(host, &q, false).map(|s| s - 100))?;
                let t = Target::Url { url: bm.url.clone() };
                Some(Item { score: s + lift(&t), title: bm.name.clone(), detail: host.to_string(), section: Section::Bookmarks, target: t })
            })
            .collect();
        b.sort_by_key(|i| std::cmp::Reverse(i.score));
        items.extend(b.into_iter().take(MAX_BOOKMARKS));
    }
    items.extend(web_item(query, engine));
    items
}

/// The web search, always last; none with it off in Settings (issue 7283).
fn web_item(query: &str, engine: WebSearch) -> Option<Item> {
    (engine != WebSearch::Off).then(|| Item {
        target: Target::Web { query: query.trim().to_string() },
        title: query.trim().to_string(),
        detail: engine_name(engine).to_string(),
        section: Section::Web,
        score: 0,
    })
}

/// What the file index found for a query.
pub(crate) struct FilesFound {
    pub items: Vec<Item>,
    /// Some of them match as typed; false: none was found, or only names that are nearly it.
    pub exact: bool,
    /// How near the nearest of the names that are only nearly it is ([`rf_core::loose::Loose::rank`]).
    near: Option<i32>,
    /// The file index is still being built: files may be missing.
    pub index_building: bool,
    /// No file index (turned off in Settings): no files at all.
    pub index_off: bool,
}

/// Files and folders from the name index, every indexed drive, ranked (blocks: off the UI thread). Needs the index, which only the
/// main app loads. `query` must not be blank.
/// Whether HyperSearch finds hidden items too: the file manager's "Show hidden items" (`Settings::show_hidden`), set with the
/// settings. Off, everything under a hidden folder was left out, AppData with it: issue 1230 could not find the Bluetooth
/// shortcut of SendTo (`%APPDATA%\Microsoft\Windows\SendTo`) that Everything finds.
static INCLUDE_HIDDEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// Both the HyperSearch popup and the Dock search for files off the UI thread.
static FILE_RESULT_LIMIT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(DEFAULT_FILE_RESULT_LIMIT);

/// `Settings::quick_search_typos`.
static TYPOS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn typos_wanted() -> bool {
    TYPOS.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn set_file_search_options(include_hidden: bool, result_limit: usize, typos: bool) {
    TYPOS.store(typos, std::sync::atomic::Ordering::Relaxed);
    INCLUDE_HIDDEN.store(include_hidden, std::sync::atomic::Ordering::Relaxed);
    FILE_RESULT_LIMIT.store(result_limit, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn search_files(query: &str, index_on: bool) -> FilesFound {
    search_files_ranked(query, index_on, &Ranking::for_query(query))
}

/// [`search_files`] lifting by a ranking the caller already made for this query.
fn search_files_ranked(query: &str, index_on: bool, ranking: &Ranking) -> FilesFound {
    let limit = FILE_RESULT_LIMIT.load(std::sync::atomic::Ordering::Relaxed);
    let q = ParsedQuery::new(fold(query.trim()));
    let lift = |t: &Target| ranking.lift(t);
    let mut index_building = false;
    let status = rf_win::indexer::status();
    // on in Settings but not started yet (it starts a few seconds after rustyfiles): coming
    let index_off = !index_on;
    if index_on && status.is_empty() {
        index_building = true;
    }
    // a wildcard query ("*.psd") is the index's glob: its hits all match equally
    let glob = query.contains(['*', '?']);
    let mut hits: Vec<(i32, PathBuf)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut add = |p: PathBuf, hits: &mut Vec<(i32, PathBuf)>| {
        if !seen.insert(p.clone()) {
            return;
        }
        let s = if glob { Some(500) } else { file_score(&file_name(&p), &q) };
        if let Some(s) = s {
            // a shallower path is likelier what is meant
            let depth = p.components().count() as i32;
            hits.push((s - depth * 4, p));
        }
    };
    for (root, state, _, _) in status {
        match state {
            rf_win::indexer::State::Ready => {}
            rf_win::indexer::State::Building => {
                index_building = true;
                continue;
            }
            _ => continue,
        }
        // the best names first, whatever their place in the index (a common fragment matches
        // tens of thousands of files)
        let rank = |name: &str| if glob { Some(500) } else { file_score(name, &q) };
        let hidden = INCLUDE_HIDDEN.load(std::sync::atomic::Ordering::Relaxed);
        if let Some(found) = rf_win::indexer::search_ranked(index_query(query), &root, hidden, MAX_FILE_RESULT_LIMIT, &rank) {
            for (_, p) in found {
                add(p, &mut hits);
            }
        }
    }
    for path in matching_history(&ranking.used, query, &q) {
        if path.exists() {
            add(path.clone(), &mut hits);
        }
    }
    let row = |(s, p): (i32, PathBuf)| {
        let target = Target::Path { path: p.clone(), dir: false };
        Item { score: s + lift(&target), title: file_name(&p), detail: p.parent().map(|d| d.display().to_string()).unwrap_or_default(), section: Section::Files, target }
    };
    let mut f: Vec<Item> = hits.into_iter().map(row).collect();
    f.sort_by_key(|i| std::cmp::Reverse(i.score));
    f.truncate(limit);
    let exact = !f.is_empty();
    let mut nearest = None;
    // the rows left: names that are nearly what was typed. WHY only then: they cost a look at every name there is, and with enough
    // names that hold the text as it was typed nobody misses them.
    if let Some(near) = near_query(query, typos_wanted()).filter(|_| f.len() < limit) {
        let hidden = INCLUDE_HIDDEN.load(std::sync::atomic::Ordering::Relaxed);
        // (a name that matches as typed is in the list already)
        let rank = |name: &str| near.rank(name).filter(|_| file_score(name, &q).is_none());
        let mut n: Vec<Item> = rf_win::indexer::status()
            .into_iter()
            .filter(|(_, state, _, _)| *state == rf_win::indexer::State::Ready)
            .filter_map(|(root, _, _, _)| rf_win::indexer::search_every_name(&root, hidden, limit, &rank))
            .flatten()
            .filter(|(_, p)| seen.insert(p.clone()))
            .map(|(s, p)| (s * 4 - p.components().count() as i32 * 4, p))
            .map(row)
            .collect();
        n.sort_by_key(|i| std::cmp::Reverse(i.score));
        n.truncate(limit - f.len());
        nearest = n.iter().filter_map(|i| near.rank(&i.title)).max();
        // (after every name that matches, whatever its own score)
        f.extend(n);
    }
    for i in &mut f {
        if let Target::Path { path, dir } = &mut i.target {
            *dir = std::fs::metadata(&*path).is_ok_and(|m| m.is_dir());
        }
    }
    FilesFound { items: f, exact, near: nearest, index_building, index_off }
}

/// Whether an app this near to what was typed may stand above the files, the nearest of which is `file`. One that is close always, as an
/// app does whose name matches; one that only has the letters in their order when no file is nearer: "raport" gave the app "Mixed Reality
/// Portal" above the folder "Reports". Pure.
fn app_comes(app: i32, file: Option<i32>) -> bool {
    app >= rf_core::loose::CLOSE || file.is_none_or(|f| app > f)
}

/// The apps whose names are nearly `query`, best first; `file`: how near the nearest file is.
fn near_apps(query: &str, file: Option<i32>, ranking: &Ranking) -> Vec<Item> {
    let Some(near) = near_query(query, typos_wanted()) else { return Vec::new() };
    let lift = |t: &Target| ranking.lift(t);
    let mut a: Vec<Item> = apps()
        .iter()
        .filter_map(|app| {
            let t = Target::App { id: app.id.clone(), name: app.name.clone() };
            Some(Item { score: near.rank(&app.name).filter(|r| app_comes(*r, file))? + lift(&t), title: app.name.clone(), detail: String::new(), section: Section::Apps, target: t })
        })
        .collect();
    a.sort_by_key(|i| std::cmp::Reverse(i.score));
    a.truncate(MAX_APPS);
    a
}

/// `query` as the names that are nearly it are looked for, if they are `wanted` (`Settings::quick_search_typos`). Not for a pattern or
/// an `ext:` word: those say exactly what is meant.
fn near_query(query: &str, wanted: bool) -> Option<rf_core::loose::Loose> {
    if !wanted || query.contains(['*', '?']) || rf_core::namefilter::has_ext_word(query) {
        return None;
    }
    rf_core::loose::Loose::new(query)
}

/// History can include a file beyond the index's result cap. Only probe matching paths on disk.
fn matching_history<'a>(used: &'a HashMap<String, Use>, query: &str, q: &'a ParsedQuery) -> impl Iterator<Item = &'a PathBuf> {
    // Index hits already matched the wildcard, but a history entry has not.
    let glob = query.contains(['*', '?']).then(|| rf_win::search::name_matcher(query));
    used.values().filter_map(move |u| match &u.target {
        Target::Path { path, .. } => {
            let name = file_name(path);
            glob.as_ref().map_or_else(|| file_score(&name, q).is_some(), |matches| matches(&name)).then_some(path)
        }
        _ => None,
    })
}

/// What lifts an item for one query, made once and shared by every source that answers it: what was opened before (for the
/// candidates it adds), how often it is opened ([`boost`]) and whether it was chosen for these letters ([`pick_points`], the
/// weights [`merge_with`] puts the best match first by). Made fresh for every query, never kept for the next one: making it is
/// what reads the store again when the other rustyfiles process has written it since ([`with_store`]), so a choice made in the
/// dock's Start counts in the main app's search at the next keystroke. The maps sit behind an `Arc` so the dock can hand the one
/// ranking it made for a keystroke to its worker thread and to every rebuild of the rows without copying them again.
#[derive(Clone, Default)]
pub(crate) struct Ranking {
    used: Arc<HashMap<String, Use>>,
    weights: Arc<HashMap<String, f64>>,
}

impl Ranking {
    /// The ranking for a query as typed, from the store as it stands now.
    pub(crate) fn for_query(query: &str) -> Ranking {
        let q = pick_query(query);
        with_store(|u| Ranking { used: Arc::new(u.map.clone()), weights: Arc::new(pick_weights(&u.picks, &q, now_secs())) })
    }

    /// What use and the picks lift `target` by for this query.
    fn lift(&self, target: &Target) -> i32 {
        let key = target.key();
        self.used.get(&key).map_or(0, boost) + self.weights.get(&key).map_or(0, |w| pick_points(*w))
    }

    /// What the picks say for this query ([`pick_weights`]), for [`merge_with`].
    pub(crate) fn weights(&self) -> &HashMap<String, f64> {
        &self.weights
    }

    /// Whether the item the picks speak for most, for this query, is a file or a folder: the dock's search gets its files a moment
    /// after the rest, and Enter in that moment must wait for them (the first row is about to change).
    #[cfg(windows)]
    pub(crate) fn best_is_a_file(&self) -> bool {
        best_key(&self.weights).is_some_and(|k| k.starts_with("path:"))
    }
}

/// Puts the sources' answers in the order shown, by the weights of the query's [`Ranking`]. The item the picks speak for most (from [`BEST_MIN`] on; never the web
/// search) leaves its section and becomes the first row, under "En iyi eşleşme".
pub(crate) fn merge_with(weights: &HashMap<String, f64>, local: Vec<Item>, files: Vec<Item>) -> Vec<Item> {
    let mut all = local;
    all.extend(files);
    let best = all
        .iter()
        .enumerate()
        .filter(|(_, i)| !matches!(i.target, Target::Web { .. }))
        .filter_map(|(ix, i)| weights.get(&i.target.key()).map(|w| (ix, *w, i.score)))
        .filter(|(_, w, _)| *w >= BEST_MIN)
        .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal).then(a.2.cmp(&b.2)).then(b.0.cmp(&a.0)))
        .map(|(ix, _, _)| ix);
    if let Some(ix) = best {
        all[ix].section = Section::Best;
    }
    all.sort_by_key(|i| i.section);
    all
}

// ---------------------------------------------------------------------------------------------
// The window

struct Host {
    window: Option<WindowHandle<QuickSearch>>,
    images: Option<Entity<ImageCache>>,
}
impl Global for Host {}

fn host(cx: &mut App) -> &mut Host {
    if !cx.has_global::<Host>() {
        cx.set_global(Host { window: None, images: None });
    }
    cx.global_mut::<Host>()
}

pub(crate) fn window_open(cx: &App) -> bool {
    cx.try_global::<Host>().and_then(|h| h.window).is_some_and(|h| cx.windows().iter().any(|w| w.window_id() == h.window_id()))
}

pub fn close(cx: &mut App) {
    if let Some(w) = host(cx).window.take() {
        let moved = w.update(cx, |this, window, cx| {
            let moved = this.moved_to(window, cx);
            window.remove_window();
            moved
        });
        if let Ok(Some(to)) = moved {
            crate::settings::update(cx, |s| s.quick_search_bar_moved = Some(to));
        }
    }
}

/// DirectLook closed its last preview: a search still open goes back to the topmost band it left for the preview (issue 4399), so
/// the Dock or another topmost window does not cover it while it holds the keyboard.
pub fn preview_closed(cx: &mut App) {
    if let Some(w) = host(cx).window {
        let _ = w.update(cx, |this, _, _| {
            this.previewing = false;
            rf_win::look::win::set_topmost(this.hwnd, true);
        });
    }
}

fn search_background(backdrop: BackdropPref, glassy: bool, opaque: bool) -> WindowBackgroundAppearance {
    use WindowBackgroundAppearance::*;
    if opaque {
        return Opaque;
    }
    match backdrop {
        BackdropPref::Acrylic => Blurred,
        BackdropPref::MicaAlt => MicaAltBackdrop,
        BackdropPref::Glass if glassy => Transparent,
        BackdropPref::Mica | BackdropPref::Solid | BackdropPref::Glass => MicaBackdrop,
    }
}

fn blocked_by_fullscreen(allow_over_fullscreen: bool, foreground_is_fullscreen: bool) -> bool {
    !allow_over_fullscreen && foreground_is_fullscreen
}

/// The hotkey: opens the window, or closes it when it is open.
pub fn toggle(cx: &mut App) {
    if let Some(w) = host(cx).window {
        // (closed some other way, Alt+F4: the press opens a new one)
        if w.update(cx, |_, _, _| ()).is_ok() {
            close(cx);
            return;
        }
        host(cx).window = None;
    }
    // A full screen game or video keeps the screen unless the user opts in (issues 4248, 5667). Closing an open
    // window above still works. A maximised window is not full screen and still opens the search.
    let allow_over_fullscreen = cx.try_global::<Settings>().is_some_and(|s| s.quick_search_allow_fullscreen);
    if blocked_by_fullscreen(allow_over_fullscreen, rf_win::dock::fullscreen::foreground_is_fullscreen()) {
        log::info!("quick search: a full screen program is in front and the window stays closed");
        return;
    }
    // (the file index is let go of while nobody searches: it is read again while the window comes up)
    rf_win::indexer::wake();
    let here = commands::Here::of(cx);
    let outside = if here.is_none() { commands::Here::window_outside(cx) } else { None };
    let images = match host(cx).images.clone() {
        Some(i) => i,
        None => {
            let i = cx.new(ImageCache::new);
            host(cx).images = Some(i.clone());
            i
        }
    };
    // centered on the screen under the pointer, in its upper part (where the eyes are)
    let work = rf_win::look::win::work_area_at_cursor();
    let bar = cx.try_global::<Settings>().is_some_and(|s| s.quick_search_bar);
    let (origin, max_h) = if bar {
        let moved = cx.global::<Settings>().quick_search_bar_moved.unwrap_or_default();
        let (x, y, max_h) = bar_look::place(work, moved);
        (point(px(x - bar_look::MARGIN), px(y - bar_look::MARGIN)), max_h)
    } else {
        (point(px(work[0] + (work[2] - WIDTH) / 2.), px(work[1] + work[3] * 0.22)), (work[3] * 0.78 - 24.).max(200.))
    };
    // The recent list is read before the window is made, and the window opens as tall as it: opened with the search box alone, it
    // showed an empty box of the full height for a frame or two while it grew. The bar opens with an animation of its own.
    let show_recent = cx.try_global::<Settings>().is_some_and(|s| s.quick_search_recent);
    let ready = if bar || !show_recent { None } else { list_within(FIRST_LIST_WAIT, recent) };
    let first = if bar {
        size(px(bar_look::WIDTH + 2. * bar_look::MARGIN), px(bar_look::FIELD_H + 2. * bar_look::MARGIN))
    } else {
        size(px(WIDTH), px(first_height(max_h, ready.as_ref().map_or(0, Vec::len))))
    };
    let display_id = cx
        .displays()
        .into_iter()
        .find(|d| {
            let b = d.visible_bounds();
            (f32::from(b.origin.x) - work[0]).abs() < 2.0 && (f32::from(b.origin.y) - work[1]).abs() < 2.0
        })
        .map(|d| d.id());
    // automated UI tests: shown without taking the foreground from the user
    let test = std::env::var_os("RUSTYFILES_QUICK_SEARCH_NOACTIVATE").is_some();
    // Match the file manager's material and tint (issue 1796).
    let backdrop = cx.try_global::<Settings>().map_or(BackdropPref::Mica, Settings::backdrop_in_use);
    let black = theme::black_popups();
    // (the bar look is a card of its own in a transparent window: no material, no glass)
    let glassy = backdrop == BackdropPref::Glass && crate::settings::glass_available() && !black && !bar;
    let opaque = (black || theme::cleartype_solid()) && !bar;
    // (the glass needs a window on the screen to start behind, and the bar is transparent until its card is drawn)
    let drawn_first = cfg!(windows) && !bar && !glassy && !test;
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, first))),
        display_id,
        titlebar: None,
        focus: !test,
        show: !drawn_first,
        kind: WindowKind::PopUp,
        is_movable: bar,
        is_resizable: false,
        is_minimizable: false,
        // (opaque with "ClearType text" while the material is Solid; Windows rounds its corners)
        window_background: if bar { WindowBackgroundAppearance::Transparent } else { theme::window_material(search_background(backdrop, glassy, opaque)) },
        ..Default::default()
    };
    match cx.open_window_sync(opts, move |window, cx| {
        let hwnd = if bar {
            // the card draws its own corners and edge: the system's would be around the transparent margin
            let hwnd = crate::look::window::hwnd_of(window);
            #[cfg(windows)]
            rf_win::window::set_no_system_frame(hwnd);
            hwnd
        } else {
            theme::style_popup(window, cx, Palette::for_window(window).dark, false)
        };
        if opaque {
            rf_win::window::set_rounded_no_border(hwnd);
            if black {
                // black on black needs an edge: the palette's border (white at 14%) over black
                rf_win::window::set_border_color(hwnd, 0x0024_2424);
            }
        }
        crate::glass::keep_out_of_capture(hwnd);
        // (the dock is another process: it finds the open search by this, issue 5321)
        #[cfg(windows)]
        rf_win::dock::searchmark::mark(hwnd);
        // summoned from another app: take the keyboard (the hotkey press allows it)
        if drawn_first {
            // A hidden window draws its first frame as it is shown, before it is on the screen, but only while the app is free. From
            // here it is not, and the window stood there as an outline or an empty box for a few frames. Cloaked meanwhile, not even
            // one empty frame gets through.
            let handle = window.window_handle();
            cx.spawn(async move |cx| {
                if handle.update(cx, |_, _, _| ()).is_ok() {
                    rf_win::window::set_cloaked(hwnd, true);
                    rf_win::window::bring_to_front(hwnd);
                    rf_win::window::set_cloaked(hwnd, false);
                }
            })
            .detach();
        } else if !test {
            rf_win::window::bring_to_front(hwnd);
        }
        cx.new(|cx| QuickSearch::new(images, ready, max_h, glassy, bar, origin, here, outside, window, cx))
    }) {
        Ok(w) => host(cx).window = Some(w),
        Err(e) => log::warn!("quick search window: {e:#}"),
    }
}

/// Opens a rustyfiles tab that searches every drive for `query`.
fn search_everywhere(query: String, cx: &mut App) {
    let msg = format!("{}{query}", crate::workspace::SEARCH_PREFIX);
    cx.defer(move |cx| crate::workspace::route_ipc(msg, cx));
}

struct DragPress {
    ix: usize,
    child: usize,
    item: Item,
    origin: Point<Pixels>,
    button: MouseButton,
}

pub struct QuickSearch {
    input: Entity<InputState>,
    images: Entity<ImageCache>,
    items: Vec<Item>,
    index_building: bool,
    index_off: bool,
    selected: usize,
    generation: u64,
    /// The search `items` came from: Enter pressed before the newest results arrive waits
    /// for them (it would open the previous query's result).
    items_generation: u64,
    /// The text of the last search.
    searched: Option<SharedString>,
    pending: Option<How>,
    menu_requested: bool,
    /// The window's tallest size (from its top to the screen's bottom): the list scrolls past it.
    max_h: f32,
    scroll: ScrollHandle,
    /// The keyboard moved the selection: bring it into view.
    reveal: bool,
    drag_press: Option<DragPress>,
    dragging: bool,
    suppress_click: bool,
    /// The glass behind the window, when HyperGlass is the app's backdrop (`None`: Windows' acrylic).
    glass: Option<crate::glass_watch::PopupGlass>,
    /// The search window: a preview asked from it is let above it (issue 4399).
    hwnd: isize,
    /// The "bar" look (`bar_look`), as the setting was when the window opened.
    bar: bool,
    /// When the bar began to open; `None` at rest (or with the animations off).
    opening: Option<Instant>,
    /// Where the bar's window was put: it is elsewhere when the user has moved it.
    placed: Point<Pixels>,
    /// From the window's own corner ([`Self::corner`]) to `placed`, which leaves out Windows' invisible resize frame. Measured when the
    /// bar is first taken by its icon: the window does not have its place yet when this view is made.
    frame: Option<Point<Pixels>>,
    /// Where the pointer was last seen over the bar's rows: a row that comes to lie under a pointer at rest is not picked.
    pointer: Option<Point<Pixels>>,
    /// DirectLook shows a row of this list (until [`preview_closed`]).
    previewing: bool,
    /// When the user's own keys opened the preview, while they are still down ([`Self::preview_let_go`]).
    preview_held: Option<Instant>,
    /// They were pressed before the rows for the last letter came: the preview opens with them.
    preview_wanted: bool,
    /// A result was opened and the window stays for the next one (`quick_search_stay_open`): what was opened takes the foreground,
    /// and that does not close it.
    kept: bool,
    _glass_watch: Option<Task<()>>,
    /// The open folder, for the commands.
    here: Option<commands::Here>,
    /// The folder of the desktop or the Explorer window in front is being asked for; Enter waits, "mkdir name" would search the web.
    asking: Option<Task<()>>,
    _search: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl QuickSearch {
    #[allow(clippy::too_many_arguments)]
    fn new(images: Entity<ImageCache>, ready: Option<Vec<Item>>, max_h: f32, glassy: bool, bar: bool, asked: Point<Pixels>, here: Option<commands::Here>, outside: Option<(TargetKind, isize)>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Uygulama, dosya ya da web'de ara")));
        let mut subs = vec![cx.subscribe_in(&input, window, |this: &mut Self, input, ev: &InputEvent, _, cx| {
            if ev.changes_search() {
                // typed into while it still opens: the card is there at once, so that the letters are seen
                this.opening = None;
                // (an arrow key ends a composed syllable that was searched for already: a second search would put the selection back
                // on the first row, issue 7824)
                if this.searched.as_ref() != Some(&input.read(cx).search_text()) {
                    this.run_search(cx);
                }
            }
        })];
        subs.push(cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                if this.kept || this.dragging || rf_win::dnd::our_drag_running() {
                    return;
                }
                let wid = window.window_handle().window_id();
                if crate::fluent_menu::is_open_for(wid, cx) {
                    crate::fluent_menu::on_dismiss_for(wid, close, cx);
                    return;
                }
                // Issue 1283 ("HyperSearch intermittently closes while I am typing"): the foreground is looked at again a moment later.
                // It may have come back (a window of the system passing through, or none at all for an instant), and then the search
                // stays; otherwise it closes, and the log says which window took the foreground, so that the next report names it.
                let me = crate::look::window::hwnd_of(window);
                cx.spawn(async move |this, cx| {
                    // (up to half a second: the foreground back to the search keeps it; another window's closes it; nobody's waits)
                    let mut front = 0;
                    for _ in 0..4 {
                        cx.background_executor().timer(Duration::from_millis(120)).await;
                        front = rf_win::window::foreground();
                        if front != 0 {
                            break;
                        }
                    }
                    if rf_win::dnd::our_drag_running() || this.read_with(cx, |me, _| me.dragging || me.kept).unwrap_or(false) {
                        return;
                    }
                    if stays_open(me, front) {
                        log::info!("quick search: the foreground went away for a moment and came back: the window stays");
                        return;
                    }
                    log::info!("quick search: the window lost the foreground to {} and closes", window_owner(front));
                    // (only this window: one closed and opened again in the meantime is a new one, and stays)
                    cx.update(|cx| {
                        if host(cx).window.is_some_and(|w| w.window_id() == wid) {
                            close(cx);
                        }
                    });
                })
                .detach();
            }
        }));
        subs.push(cx.observe(&images, |_, _, cx| cx.notify()));
        input.update(cx, |s, cx| s.focus(window, cx));
        let glass = glassy.then(|| crate::glass_watch::PopupGlass::start_panel(crate::look::window::hwnd_of(window), Palette::for_window(window).dark));
        let glass_watch = glass.is_some().then(|| crate::glass_watch::watch(cx, |this: &mut Self| this.glass.as_mut()));
        let mut this = Self {
            input,
            images,
            items: Vec::new(),
            index_building: false,
            index_off: false,
            selected: 0,
            generation: 0,
            items_generation: 0,
            searched: None,
            pending: None,
            menu_requested: false,
            max_h,
            scroll: ScrollHandle::new(),
            reveal: false,
            drag_press: None,
            dragging: false,
            suppress_click: false,
            glass,
            hwnd: crate::look::window::hwnd_of(window),
            bar,
            opening: (bar && crate::settings::animations()).then(Instant::now),
            placed: asked,
            frame: None,
            pointer: None,
            previewing: false,
            preview_held: None,
            preview_wanted: false,
            kept: false,
            _glass_watch: glass_watch,
            here,
            asking: None,
            _search: None,
            _subs: subs,
        };
        if let Some(window) = outside {
            this.ask_outside(window, cx);
        }
        match ready {
            Some(items) => this.items = items,
            None => this.run_search(cx),
        }
        this
    }

    /// The window's top left corner, logical px.
    fn corner(&self, window: &Window) -> Point<Pixels> {
        #[cfg(windows)]
        if let Some(([l, t, ..], _)) = rf_win::window::rect(self.hwnd) {
            return point(px(l as f32 / window.scale_factor()), px(t as f32 / window.scale_factor()));
        }
        window.bounds().origin
    }

    /// How far the user has moved the bar from its own place on the screen it is on now; `None` when it was not moved.
    fn moved_to(&self, window: &Window, cx: &App) -> Option<[f32; 2]> {
        let at = self.corner(window) + self.frame?;
        let still = |a: Pixels, b: Pixels| (f32::from(a) - f32::from(b)).abs() < 2.;
        if still(at.x, self.placed.x) && still(at.y, self.placed.y) {
            return None;
        }
        let b = window.display(cx)?.visible_bounds();
        let work = [b.origin.x, b.origin.y, b.size.width, b.size.height].map(f32::from);
        let (x, y, _) = bar_look::place(work, [0., 0.]);
        Some([f32::from(at.x) + bar_look::MARGIN - x, f32::from(at.y) + bar_look::MARGIN - y].map(f32::round))
    }

    /// A double click on the bar's icon: back to its own place, now and from now on.
    fn move_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(display) = window.display(cx) else { return };
        let b = display.visible_bounds();
        let (x, y, _) = bar_look::place([b.origin.x, b.origin.y, b.size.width, b.size.height].map(f32::from), [0., 0.]);
        let home = point(px(x - bar_look::MARGIN), px(y - bar_look::MARGIN));
        #[cfg(windows)]
        if let Some(([l, t, r, b], _)) = rf_win::window::rect(self.hwnd) {
            let by = (home - self.corner(window) - self.frame.unwrap_or_default()).map(|d| (f32::from(d) * window.scale_factor()).round() as i32);
            let hwnd = self.hwnd;
            // (outside the update: moving the window calls back into GPUI)
            cx.spawn(async move |_, _| rf_win::window::place_quietly(hwnd, [l + by.x, t + by.y, r + by.x, b + by.y])).detach();
        }
        self.placed = home;
        // (elsewhere an open window cannot be moved from here: it stays until it closes, and opens in its own place the next time)
        #[cfg(not(windows))]
        {
            self.placed = self.corner(window) + self.frame.unwrap_or_default();
        }
        cx.defer(|cx| crate::settings::update(cx, |s| s.quick_search_bar_moved = None));
    }

    fn ask_outside(&mut self, window: (TargetKind, isize), cx: &mut Context<Self>) {
        let found = cx.background_spawn(async move { commands::Here::outside(window) });
        // (Explorer may not answer: Enter is not held for longer)
        let late = cx.background_executor().timer(OUTSIDE_WAIT);
        self.asking = Some(cx.spawn(async move |this, cx| {
            let found = match futures::future::select(found, late).await {
                futures::future::Either::Left((found, _)) => found,
                futures::future::Either::Right(_) => None,
            };
            let _ = this.update(cx, |this, cx| {
                (this.here, this.asking) = (found, None);
                if commands::names_one(&this.input.read(cx).value()) {
                    this.run_search(cx);
                }
            });
        }));
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        self.menu_requested = false;
        self.drag_press = None;
        let generation = self.generation;
        let query = self.input.read(cx).search_text();
        self.searched = Some(query.clone());
        let s = cx.global::<Settings>();
        let (engine, with_bookmarks, index_on, show_recent) = (s.web_search, s.quick_search_bookmarks, s.name_index, s.quick_search_recent);
        let (commands_on, here_first, here) = (s.quick_search_commands, s.quick_search_here, self.here.clone());
        let work = cx.background_spawn(async move {
            // (outside rustyfiles only the names are known, for the commands)
            let first = here.as_ref().filter(|h| here_first && !h.outside);
            search(&query, engine, with_bookmarks, index_on, show_recent, commands_on.then_some(here.as_ref()), first)
        });
        self._search = Some(cx.spawn(async move |this, cx| {
            let found = work.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.items = found.items;
                this.index_building = found.index_building;
                this.index_off = found.index_off;
                this.items_generation = generation;
                this.selected = 0;
                this.reveal = true;
                this.follow_preview(cx);
                cx.notify();
                if std::mem::take(&mut this.preview_wanted) && !this.previewing {
                    let held = this.preview_held;
                    this.toggle_preview(cx);
                    this.preview_held = held;
                }
                if let Some(how) = this.pending.take() {
                    // (kept once more while the folder of a command is not known yet)
                    this.activate(how, cx);
                }
            });
        }));
    }

    /// Enter (`how` = Open), Ctrl+Enter (ShowInFolder), Shift+Enter (Preview).
    /// Takes a recent item (`Some(row)`) or all of them off the list and out of the memory ([`forget`]); the rows go at once.
    fn forget_recent(&mut self, row: Option<usize>, cx: &mut Context<Self>) {
        match row {
            Some(ix) => {
                let Some(item) = self.items.get(ix).filter(|i| i.section == Section::Recent) else { return };
                forget(Some(&item.target.key()));
                self.items.remove(ix);
            }
            None => {
                forget(None);
                self.items.retain(|i| i.section != Section::Recent);
            }
        }
        self.selected = self.selected.min(self.items.len().saturating_sub(1));
        cx.notify();
    }

    /// The user's own keys for it (`Settings::quick_search_preview_keys`): the preview of the selected file, and the same keys close
    /// it, as Space does in a folder. Only for files and folders: Shift+Enter starts an app, and a key that says "preview" must not.
    fn toggle_preview(&mut self, cx: &mut Context<Self>) {
        if self.previewing {
            // (not only when DirectLook says it closed: that word goes to the first rustyfiles that runs, and one that missed it would
            // take every later Esc for the preview's)
            self.previewing = false;
            rf_win::look::win::set_topmost(self.hwnd, true);
            crate::look::ipc::send(crate::look::ipc::Msg::Close, false);
        } else if self.items_generation != self.generation {
            // (the rows of the last letter are not there yet, and their first may be an app: looked at again when they come)
            self.preview_wanted = !self.preview_wanted;
            self.preview_held = self.preview_wanted.then(Instant::now);
            crate::folder_view::QUICK_LOOK_USED.store(false, std::sync::atomic::Ordering::Relaxed);
        } else if self.items.get(self.selected).is_some_and(|i| matches!(i.target, Target::Path { .. })) {
            self.activate(How::Preview, cx);
            self.preview_held = Some(Instant::now());
            crate::folder_view::QUICK_LOOK_USED.store(false, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// The preview's own keys were let go: held for a while, they showed it only for that long, as a held Space does in a folder.
    fn preview_let_go(&mut self, cx: &mut Context<Self>) {
        let Some(pressed) = self.preview_held.take() else { return };
        let used = crate::folder_view::QUICK_LOOK_USED.load(std::sync::atomic::Ordering::Relaxed);
        if (self.previewing || self.preview_wanted) && crate::folder_view::peek_ends(pressed.elapsed(), used) && crate::look::config::LookSettings::load().look_hold_to_close {
            self.preview_wanted = false;
            if self.previewing {
                self.toggle_preview(cx);
            }
        }
    }

    /// The open preview goes to the row that is selected now, as it follows the selection in a folder.
    fn follow_preview(&self, cx: &App) {
        if self.previewing
            && !cx.global::<Settings>().quick_search_preview_keys.is_empty()
            && let Some(Target::Path { path, .. }) = self.items.get(self.selected).map(|i| &i.target)
        {
            crate::look::ipc::send(crate::look::ipc::Msg::Follow(path.clone()), false);
        }
    }

    fn activate(&mut self, how: How, cx: &mut Context<Self>) {
        if self.items_generation != self.generation || (self.asking.is_some() && commands::names_one(&self.input.read(cx).value())) {
            self.pending = Some(how);
            return;
        }
        let Some(item) = self.items.get(self.selected).cloned() else { return };
        let engine = cx.global::<Settings>().web_search;
        let how = how.for_target(&item.target);
        match (&item.target, how) {
            (target, How::Admin) => run_as_admin(target.clone()),
            (Target::App { id, name }, How::ShowInFolder) => {
                // Ctrl+Enter on an app shows its program in its folder, as Start does (issue 4096: it started the app). The program
                // is found on the shell thread; a Store app has none to show, and is not started instead
                let app = rf_win::apps::App { id: id.clone(), name: name.clone() };
                cx.spawn(async move |_, cx| {
                    let loc = cx.background_executor().spawn(async move { rf_win::dock::startapps::location(&app) }).await;
                    match loc {
                        Some(p) => {
                            let msg = format!("{}{}", crate::workspace::SELECT_HERE_PREFIX, p.display());
                            let _ = cx.update(|cx| crate::workspace::route_ipc(msg, cx));
                        }
                        None => log::info!("quick search: the app has no program to show in its folder"),
                    }
                })
                .detach();
            }
            (Target::App { id, name }, _) => {
                let app = rf_win::apps::App { id: id.clone(), name: name.clone() };
                launch(move || {
                    // through the shell thread, ahead of its queue, as Start starts an app (issue 3234: picks were not started for
                    // minutes while the shell thread was busy, then all at once; a worker thread asking the shell itself is what the
                    // shell thread's own comment warns about)
                    if let Err(e) = rf_win::dock::startapps::launch(&app) {
                        log::warn!("quick search: start {}: {e:#}", app.name);
                    }
                });
            }
            (Target::Path { path, .. }, How::ShowInFolder) => {
                let msg = format!("{}{}", crate::workspace::SELECT_HERE_PREFIX, path.display());
                cx.defer(move |cx| crate::workspace::route_ipc(msg, cx));
            }
            (Target::Path { path, .. }, How::Preview) => {
                // The search window is topmost (a GPUI pop-up) and the preview opens without focus at the top of the ordinary
                // windows, so it sat under the search (issue 4399). The search leaves the topmost band until the preview closes
                // (`preview_closed`); it keeps the keyboard, so the arrows and Shift+Enter still pick the next file, and it still
                // closes when another window takes the foreground
                rf_win::look::win::set_topmost(self.hwnd, false);
                rf_win::look::win::allow_any_foreground();
                self.previewing = true;
                crate::look::ipc::send(crate::look::ipc::Msg::Show(path.clone(), crate::look::ShowOpts::default()), true);
            }
            (Target::Path { path, dir: true }, How::Open) if item.section == Section::Command && self.here.as_ref().is_some_and(|h| !h.outside) => {
                // (".." and "~" go there in the tab they were typed for)
                let (view, to) = (self.here.as_ref().map(|h| h.view.clone()), rf_core::Location::Path(path.clone()));
                cx.defer(move |cx| {
                    if let Some(view) = view.and_then(|v| v.upgrade()) {
                        view.update(cx, |v, cx| v.navigate(to, cx));
                    }
                });
            }
            (Target::Path { path, dir: true }, How::Open) => {
                // a folder opens in rustyfiles
                let msg = path.display().to_string();
                cx.defer(move |cx| crate::workspace::route_ipc(msg, cx));
            }
            (Target::Path { path, dir: false }, How::Open) => {
                let p = path.clone();
                launch(move || {
                    if let Err(e) = rf_win::openrules::open_and_note(&p) {
                        log::warn!("quick search: open {}: {e:#}", p.display());
                    }
                });
            }
            (Target::Url { url }, _) => open_url(url.clone()),
            (Target::Web { query }, _) => open_url(web_url(engine, query)),
            (Target::Setting { launch: what, .. }, _) => {
                let what = what.clone();
                launch(move || {
                    if let Err(e) = crate::settings_rows::open(&what) {
                        log::warn!("quick search: a settings page could not be opened: {e:#}");
                    }
                });
            }
            (Target::Calc { result }, _) => cx.write_to_clipboard(ClipboardItem::new_string(result.clone())),
            (Target::Command { does: commands::Does::Fill(text) }, _) => {
                let text = text.clone();
                // (this view is being updated, and the box needs its window)
                cx.defer(move |cx| {
                    if let Some(w) = host(cx).window {
                        let _ = w.update(cx, |this, window, cx| {
                            this.input.update(cx, |s, cx| s.set_value(text, window, cx));
                            this.run_search(cx);
                        });
                    }
                });
                return;
            }
            (Target::Command { does }, _) => {
                let (does, here) = (does.clone(), self.here.clone());
                cx.defer(move |cx| commands::run(does, here.as_ref(), cx));
            }
            (Target::RecycleBin, _) => {
                let msg = "shell:RecycleBinFolder".to_string();
                cx.defer(move |cx| crate::workspace::route_ipc(msg, cx));
            }
        }
        // (an answer has nothing to preview: every way of choosing it copies and closes)
        if !matches!(how, How::Preview) || matches!(item.target, Target::Calc { .. } | Target::Command { .. }) {
            let query = self.input.read(cx).value().to_string();
            remember_for(&query, &item);
            if opens_something(&item) {
                self.close_or_keep(cx);
            } else {
                close_later(cx);
            }
        }
    }

    /// A result was opened: the window closes, or stays for another one when the user wants that (issue 7283).
    fn close_or_keep(&mut self, cx: &mut Context<Self>) {
        if cx.global::<Settings>().quick_search_stay_open {
            self.kept = true;
        } else {
            close_later(cx);
        }
    }

    fn drag_down(&mut self, ev: &MouseDownEvent) {
        if self.dragging {
            return;
        }
        if ev.button == MouseButton::Left {
            self.suppress_click = false;
        }
        self.drag_press = None;
    }

    fn drag_up(&mut self, ev: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.drag_press.as_ref().is_some_and(|p| p.button == ev.button) {
            let press = self.drag_press.take().unwrap();
            // Right-drag still starts a shell drag. Only a click opens the menu.
            if press.button == MouseButton::Right && !self.dragging && !moved_past_drag_threshold(press.origin, ev.position)
                && self.items.get(press.ix) == Some(&press.item)
            {
                self.show_result_menu(press.ix, press.child, window, cx);
            }
        }
    }

    fn drag_move(&mut self, ev: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.dragging {
            return;
        }
        let Some(press) = self.drag_press.as_ref() else { return };
        if ev.pressed_button != Some(press.button) {
            self.drag_press = None;
            return;
        }
        if !moved_past_drag_threshold(press.origin, ev.position) {
            return;
        }
        let press = self.drag_press.take().unwrap();
        if let Some(path) = drag_path(&press.item.target) {
            self.start_drag(press, path, window, cx);
        }
    }

    fn start_drag(&mut self, press: DragPress, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.dragging = true;
        self.suppress_click = true;
        let wid = window.window_handle().window_id();
        let me_hwnd = crate::look::window::hwnd_of(window);
        let query = self.input.read(cx).value().to_string();
        #[cfg(windows)]
        let ui_thread = unsafe {
            let tid = windows::Win32::System::Threading::GetCurrentThreadId();
            // Release GPUI's mouse capture so the Windows shell OLE drag loop can take over.
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
            tid
        };
        #[cfg(not(windows))]
        let ui_thread = 0u32;
        rf_win::dnd::drag_asked();
        let (tx, rx) = futures::channel::oneshot::channel::<Result<u32, String>>();
        rf_win::sta::run_drag(move |owner| {
            let done = rf_win::dnd::drag_out(owner, ui_thread, &[path]).map(|effect| effect.0).map_err(|e| format!("{e:#}"));
            let _ = tx.send(done);
        });
        let item = press.item;
        cx.spawn(async move |this, cx| {
            let answer = rx.await;
            let _ = this.update(cx, |me, cx| {
                me.dragging = false;
                let effect = match answer {
                    Ok(Ok(effect)) => effect,
                    Ok(Err(e)) => {
                        log::warn!("quick search: drag: {e}");
                        0
                    }
                    Err(_) => {
                        log::warn!("quick search: drag: shell thread gave no answer");
                        0
                    }
                };
                if effect != 0 {
                    remember_for(&query, &item);
                }
                if should_close_after_drag(effect, me_hwnd, rf_win::window::foreground()) && host(cx).window.is_some_and(|w| w.window_id() == wid) {
                    close_later(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[derive(Clone, Copy, PartialEq)]
enum How {
    Open,
    ShowInFolder,
    Preview,
    Admin,
}

impl How {
    /// What Enter or a click does with these keys held, as in Windows' Start.
    fn from_keys(ctrl: bool, shift: bool) -> How {
        match (ctrl, shift) {
            (true, true) => How::Admin,
            (true, false) => How::ShowInFolder,
            (false, true) => How::Preview,
            (false, false) => How::Open,
        }
    }

    /// Ctrl+Shift+Enter runs apps and programs as administrator (issue 5525); on anything else it does what Ctrl+Enter does, as
    /// it did for every result before.
    fn for_target(self, target: &Target) -> How {
        if self == How::Admin && !runs_as_admin(target) { How::ShowInFolder } else { self }
    }
}

#[cfg(windows)]
fn runs_as_admin(target: &Target) -> bool {
    match target {
        Target::App { .. } => true,
        Target::Path { path, dir: false } => path.extension().and_then(|e| e.to_str()).is_some_and(|e| rf_win::dock::startpane::is_program_ext(&e.to_ascii_lowercase())),
        _ => false,
    }
}

#[cfg(not(windows))]
fn runs_as_admin(_target: &Target) -> bool {
    false
}

/// Windows shows its own consent prompt: the user asked for it with the keys. "No" there is not an error.
#[cfg(windows)]
fn run_as_admin(target: Target) {
    use rf_win::dock::startapps;
    launch(move || {
        let started = match target {
            Target::App { id, name } => startapps::launch_as_admin(&rf_win::apps::App { id, name }),
            Target::Path { path, .. } => startapps::launch_file_as_admin(&path),
            _ => return,
        };
        if let Err(e) = started
            && !startapps::is_cancelled(&e)
        {
            log::warn!("quick search: run as administrator: {e:#}");
        }
    });
}

#[cfg(not(windows))]
fn run_as_admin(_target: Target) {}

fn open_url(url: String) {
    launch(move || {
        if let Err(e) = rf_win::shell::open(Path::new(&url)) {
            log::warn!("quick search: open url: {e:#}");
        }
    });
}

/// Whether the search window stays after losing the foreground: it has it again (`front`, the window in front after the wait, is
/// itself). No window in front at all after the wait closes it too: a search without the keyboard is no use.
fn stays_open(me: isize, front: isize) -> bool {
    front == me && me != 0
}

/// Whether choosing this row opens a thing one may have to look for again. An answer that is copied and a command for the open
/// folder are done once chosen, and close the window whatever `quick_search_stay_open` says.
fn opens_something(item: &Item) -> bool {
    item.section != Section::Command && !matches!(item.target, Target::Calc { .. } | Target::Command { .. })
}

fn drag_path(target: &Target) -> Option<PathBuf> {
    match target {
        // `rf_win::dnd::data_object` requires a parent folder, so drive roots (e.g. `C:\`) cannot be dragged as items.
        Target::Path { path, .. } if path.parent().is_some() => Some(path.clone()),
        _ => None,
    }
}

// Linux has no OLE drag loop (#3920). Give GPUI the result that was pressed,
// even if new search results arrive before the pointer leaves the window.
#[cfg(target_os = "linux")]
fn result_drag_files(target: &Target) -> Option<FileDragPaths> {
    let Target::Path { path, dir } = target else { return None };
    if !path.is_absolute() || path.parent().is_none() {
        return None;
    }
    Some(FileDragPaths::new([(path.clone(), *dir)]))
}

fn moved_past_drag_threshold(origin: Point<Pixels>, pos: Point<Pixels>) -> bool {
    (pos.x - origin.x).abs() + (pos.y - origin.y).abs() > px(DRAG_THRESHOLD_PX)
}

fn should_close_after_drag(effect: u32, me: isize, front: isize) -> bool {
    effect != 0 || !stays_open(me, front)
}

/// The class and the program of a window, for the log: "Chrome_WidgetWin_1 of chrome.exe".
#[cfg(windows)]
fn window_owner(hwnd: isize) -> String {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetWindowThreadProcessId};
    if hwnd == 0 {
        return "no window".into();
    }
    let h = HWND(hwnd as *mut _);
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut buf) }.max(0) as usize;
    let class = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    let exe = rf_win::switcher::source::exe_of(pid).and_then(|p| p.file_name().map(|f| f.to_string_lossy().into_owned())).unwrap_or_else(|| format!("pid {pid}"));
    format!("{class} of {exe}")
}

#[cfg(not(windows))]
fn window_owner(_hwnd: isize) -> String {
    "no window".into()
}

/// The key of a shortcut, without its modifiers ("ctrl--" is Ctrl and minus).
fn last_key(keys: &str) -> &str {
    if keys.ends_with('-') { "-" } else { keys.rsplit('-').next().unwrap_or(keys) }
}

/// Whether the preview can have these keys: not those the search box needs for typing and editing, nor those that already do something
/// in the list. Shift+Space is the one that would type and is let through: a space needs no Shift.
pub(crate) fn preview_can_have(keys: &str) -> bool {
    let key = last_key(keys);
    let list = ["enter", "escape", "tab", "up", "down", "left", "right", "home", "end", "pageup", "pagedown", "backspace", "delete", "insert", "menu", "apps"];
    let edits = ["ctrl-a", "ctrl-c", "ctrl-v", "ctrl-x", "ctrl-y", "ctrl-z", "ctrl-shift-z", "shift-f10"];
    // (Ctrl+Alt with a character is AltGr, which types on many keyboards)
    let altgr = keys.contains("ctrl-") && keys.contains("alt-") && key.chars().count() == 1;
    keys == "shift-space" || !(altgr || crate::actions::types_text(keys) || list.contains(&key) || edits.contains(&keys))
}

fn close_later<T>(cx: &mut Context<T>) {
    cx.defer(close);
}

pub(crate) fn section_title(s: Section) -> &'static str {
    match s {
        Section::Command => t!("Komutlar"),
        Section::Here => t!("Bu klasörde"),
        Section::Recent => t!("Son kullanılanlar"),
        Section::Best => t!("En iyi eşleşme"),
        Section::Apps => t!("Uygulamalar"),
        Section::Files => t!("Dosyalar ve klasörler"),
        Section::Settings => t!("Ayarlar"),
        Section::Bookmarks => t!("Yer imleri"),
        Section::Web => t!("Web"),
        // (no header: see `render`)
        Section::Calc => "",
    }
}

impl QuickSearch {
    fn icon(&self, item: &Item, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let img = match &item.target {
            Target::App { id, name } => {
                let parsing = rf_win::apps::App { id: id.clone(), name: name.clone() }.parsing();
                self.images.update(cx, |c, cx| c.shell_icon(&parsing, crate::image_cache::ICON_PX, cx))
            }
            Target::Path { path, dir } => {
                let name = file_name(path);
                let e = rf_core::Entry::new(&name, if *dir { rf_core::EntryKind::Dir } else { rf_core::EntryKind::File }, 0, 0, 0, 0);
                let parent = path.parent().map(Path::to_path_buf).unwrap_or_default();
                self.images.update(cx, |c, cx| match dir {
                    // (no attributes here: the folder itself is asked, so Downloads keeps its own icon, issue 5893)
                    true => c.found_folder_icon(&parent, &e, crate::image_cache::ICON_PX, cx),
                    false => c.icon_sized(&parent, &e, crate::image_cache::ICON_PX, cx),
                })
            }
            _ => None,
        };
        let fallback = match &item.target {
            Target::App { .. } => L::AppWindow,
            Target::Path { dir: true, .. } => L::Folder,
            Target::Path { .. } => L::File,
            Target::Url { .. } => L::Globe,
            Target::Web { .. } => L::Search,
            Target::Setting { .. } => L::Settings,
            Target::Calc { .. } => L::Copy,
            Target::RecycleBin => L::Trash,
            Target::Command { does } => does.icon(),
        };
        let bar = self.bar;
        div()
            .size(px(if bar { 30. } else { 28. }))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .when(bar && img.is_none(), |d| d.rounded(px(8.)).bg(bar_look::tile(p)))
            .map(|d| match img {
                Some(i) => d.child(img_el(i)).into_any_element(),
                None => d.child(Icon::new(fallback).size(if bar { icon::MD } else { icon::XL }).text_color(p.text_secondary)).into_any_element(),
            })
    }
}

fn img_el(i: Arc<RenderImage>) -> impl IntoElement {
    gpui::img(i).size(px(28.)).object_fit(ObjectFit::Contain)
}

/// Whether the result list has room under it: with results, and under the note that the index is being built (the bar's note has
/// none). With neither, the room was an empty strip under the search box, and the field stood above the middle of the window.
fn list_has_foot(bar: bool, n: usize, index_building: bool) -> bool {
    n > 0 || (index_building && !bar)
}

/// How tall the result list may grow: the screen sets one limit and [`LIST_ROWS`] the other, and the
/// section titles get room on top of the rows, so a raised entry count still shows [`LIST_ROWS`]
/// results instead of fewer (issue 2287).
fn list_height(max_h: f32, notes: f32, titles: usize) -> f32 {
    list_height_under(max_h - 61. - 31., notes, titles)
}

/// [`list_height`] with `room` left under the search box and over the key hints.
fn list_height_under(room: f32, notes: f32, titles: usize) -> f32 {
    (room - notes).min(ROW_H * LIST_ROWS + TITLE_H * titles as f32).max(ROW_H * 2.)
}

/// How tall the window opens with `rows` recent items: the search box, the line under it, the list with its title and foot, and the
/// key hints, as `render` lays them out. Its first layout corrects a difference.
fn first_height(max_h: f32, rows: usize) -> f32 {
    if rows == 0 {
        return 60.;
    }
    // (the title is a 12 px line, 1.618 high, with 8 px over it and 4 under it; `TITLE_H` is only what the list's limit gives it)
    let title = 12. * 1.618 + 12.;
    let list = (title + ROW_H * rows as f32 + 8.).min(list_height(max_h, 0., 1));
    (61. + list + 30.).ceil().min(max_h)
}

/// Small rustyfiles mark shown in the HyperSearch box so users know which app owns the Alt+Space overlay (issue 2295).
fn hypersearch_logo() -> Option<AnyElement> {
    static LOGO: std::sync::OnceLock<Option<Arc<RenderImage>>> = std::sync::OnceLock::new();
    let img = LOGO.get_or_init(|| crate::brand::small_logo_image(40)).clone()?;
    Some(
        div()
            .id("qs-brand")
            .flex_shrink_0()
            .opacity(0.85)
            .tooltip(|_, cx| rf_ui::tooltip::label("rustyfiles HyperSearch", cx))
            .child(gpui::img(img).size(px(20.)).object_fit(ObjectFit::Contain))
            .into_any_element(),
    )
}

impl Render for QuickSearch {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let bar = self.bar;
        let query = self.input.read(cx).value().to_string();
        let n = self.items.len();
        // (the bar: room above an answer, which has no title over it)
        let mut list = v_flex().px_2().when(list_has_foot(bar, n, self.index_building), |d| d.pb_2()).when(bar && self.items.first().is_some_and(|i| i.section == Section::Calc), |d| d.pt_2());
        let mut last: Option<Section> = None;
        let items = self.items.clone();
        // the selected row's place among the list's children (section headers in between)
        let mut child = 0;
        let mut selected_child = 0;
        for (ix, item) in items.iter().enumerate() {
            if last != Some(item.section) {
                last = Some(item.section);
                if item.section == Section::Recent {
                    // "Temizle": the recent list and what was typed are forgotten (issue 1230)
                    list = list.child(
                        h_flex()
                            .px_2()
                            .pt_2()
                            .pb_1()
                            .text_xs()
                            .text_color(p.text_tertiary)
                            .child(div().flex_1().child(section_title(item.section)))
                            .child(
                                rf_ui::a11y::button(div().id("qs-forget-all"), t!("Temizle"))
                                    .px_1()
                                    .rounded(theme::RADIUS_SM)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(p.hover).text_color(p.text))
                                    .child(t!("Temizle"))
                                    .on_click(cx.listener(|this, _, _, cx| this.forget_recent(None, cx))),
                            ),
                    );
                    child += 1;
                } else if item.section != Section::Calc {
                    list = list.child(div().px_2().pt_2().pb_1().text_xs().text_color(p.text_tertiary).child(section_title(item.section)));
                    child += 1;
                }
            }
            let row = child;
            if ix == self.selected {
                selected_child = row;
            }
            child += 1;
            let sel = ix == self.selected;
            let title: SharedString = match &item.target {
                Target::Web { query } => format!("\u{201c}{query}\u{201d} {}", t!("için webde ara")).into(),
                _ => item.title.clone().into(),
            };
            let hint = if sel && bar {
                "\u{21b5}"
            } else if sel {
                match &item.target {
                    Target::Path { .. } => t!("Ctrl+Enter: klasörde göster"),
                    _ => "Enter",
                }
            } else {
                ""
            };
            let icon = self.icon(item, &p, cx);
            let recent = item.section == Section::Recent;
            list = list.child(
                rf_ui::a11y::option(h_flex().id(("qs", ix)), title.clone(), sel)
                    .group("qs-row")
                    .relative()
                    .h(px(ROW_H))
                    // the list has a max height and scrolls: a row that may shrink is pressed down to its icon instead when
                    // the results are taller than the list (a letter or two typed), and the rows touch (issue 4416)
                    .flex_shrink_0()
                    .px_2()
                    .gap_3()
                    .items_center()
                    .rounded(if bar { px(bar_look::ROW_RADIUS) } else { theme::RADIUS_SM })
                    .when(sel && !bar, |d| d.bg(p.selection).child(theme::selection_pill(&p)))
                    .when(bar, |d| d.border_1().border_color(if sel { p.accent.opacity(0.45) } else { transparent_black() }))
                    .when(sel && bar, |d| d.bg(p.accent.opacity(0.14)))
                    // the bar has one marked row: the pointer moves the selection
                    .when(bar, |d| {
                        d.on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
                            let moved = this.pointer.replace(ev.position).is_some_and(|at| at != ev.position);
                            if moved && this.selected != ix {
                                this.selected = ix;
                                cx.notify();
                            }
                        }))
                    })
                    .when(!sel, |d| d.hover(|s| s.bg(p.hover)))
                    .child(icon)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .when(bar, |d| d.child(bar_look::title(title.clone(), &query, &p)))
                            .when(!bar, |d| d.child(div().text_sm().truncate().child(title)))
                            .when(!item.detail.is_empty(), |d| d.child(div().text_xs().text_color(p.text_tertiary).truncate().child(item.detail.clone()))),
                    )
                    .when(!hint.is_empty(), |d| d.child(div().flex_shrink_0().map(|d| if bar { d.text_base() } else { d.text_xs() }).text_color(p.text_tertiary).child(hint)))
                    // a recent item can be taken off the list: its × under the pointer, Shift+Delete on the selected row (issue 1230)
                    .when(recent, |d| {
                        d.child(
                            rf_ui::a11y::button(div().id(("qs-forget", ix)), t!("Listeden kaldır (Shift+Delete)"))
                                .flex_shrink_0()
                                .p_1()
                                .rounded(theme::RADIUS_SM)
                                .when(!sel, |d| d.opacity(0.).group_hover("qs-row", |s| s.opacity(1.)))
                                .hover(|s| s.bg(p.hover))
                                .child(Icon::new(L::X).size(icon::XS).text_color(p.text_secondary))
                                .tooltip(|_, cx| rf_ui::tooltip::label(t!("Listeden kaldır (Shift+Delete)"), cx))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.forget_recent(Some(ix), cx);
                                })),
                        )
                    })
                    .child(
                        rf_ui::a11y::menu_button(div().id(("qs-actions", ix)), t!("Eylemler"), true)
                            .flex_shrink_0()
                            .p_1()
                            .rounded(theme::RADIUS_SM)
                            .cursor_pointer()
                            .when(!sel, |d| d.opacity(0.).group_hover("qs-row", |s| s.opacity(1.)))
                            .hover(|s| s.bg(p.hover))
                            .child(Icon::new(L::ChevronRight).size(px(14.)).text_color(p.text_secondary))
                            .tooltip(|_, cx| rf_ui::tooltip::text(format!("{}  →", t!("Eylemler")), cx))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.show_result_menu(ix, row, window, cx);
                            })),
                    )
                    .when(drag_path(&item.target).is_some(), |d| {
                        // (Linux: GPUI drags the pressed result itself, see `result_drag_files`)
                        #[cfg(target_os = "linux")]
                        let d = d.when_some(result_drag_files(&item.target), |row, files| {
                            row.on_drag(files, |_, _, _, cx| cx.new(|_| Empty))
                                .external_drag_payload(|files: &FileDragPaths, _, _| Some(ExternalDragPayload::Files(files.clone())))
                        });
                        #[cfg(not(target_os = "linux"))]
                        let d = d.on_mouse_down(MouseButton::Left, cx.listener(move |this, ev: &MouseDownEvent, _, _| {
                            this.press_result(ix, row, ev);
                        }));
                        d
                    })
                    .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        this.press_result(ix, row, ev);
                        cx.notify();
                    }))
                    .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                        if this.dragging || std::mem::take(&mut this.suppress_click) {
                            return;
                        }
                        this.selected = ix;
                        let m = ev.modifiers();
                        this.activate(How::from_keys(m.control, m.shift), cx);
                    })),
            );
        }
        // Let the list lay out the current results and scroll to the selection before anchoring the popup.
        if self.menu_requested && self.generation == self.items_generation {
            self.menu_requested = false;
            let (me, ix, generation) = (cx.entity().downgrade(), self.selected, self.generation);
            window.on_next_frame(move |window, cx| {
                let _ = me.update(cx, |this, cx| {
                    if this.generation == generation && this.selected == ix {
                        this.show_result_menu(ix, selected_child, window, cx);
                    }
                });
            });
        }
        // the section titles are list children too: the height they take is not a result row's
        let titles = child - n;
        let on_answer = matches!(self.items.get(self.selected), Some(Item { target: Target::Calc { .. }, .. }));
        // (a command has no folder to be shown in and nothing to preview)
        let on_command = matches!(self.items.get(self.selected), Some(Item { target: Target::Command { .. }, .. }));
        let margin = if bar { bar_look::MARGIN } else { 0. };
        let width = if bar { bar_look::WIDTH + 2. * margin } else { WIDTH };
        let vh = window.viewport_size().height;
        let max_h = self.max_h;
        // what is left for the list under the search box, the notes and the key hints
        let notes = if self.index_building || self.index_off { 26. } else { 0. };
        // (at most LIST_ROWS rows tall, then it scrolls: with the number of files raised to 60 the window grew to most of the
        // screen's height, issue 2287)
        let list_max = if bar { list_height_under(max_h - bar_look::FIELD_H - bar_look::FOOTER_H - 3., notes, titles).min(bar_look::LIST_MAX) } else { list_height(max_h, notes, titles) };
        if std::mem::take(&mut self.reveal) {
            self.scroll.scroll_to_item(selected_child);
        }
        // over glass a wash, or the plain fill until the glass runs (never a see-through window with nothing behind it)
        let mut tint = p.window_bg;
        if !crate::settings::materials_available() || theme::cleartype_solid() || theme::black_popups() {
            tint.a = 1.;
        }
        let fill = self.glass.as_ref().map_or(tint, |g| p.popup_fill(rf_ui::look::Popup::Glass, Some(g)));
        // the opening bar: the shape of this frame, for the height the window has by now
        let card_h = f32::from(vh) - 2. * margin;
        let shape = self.opening.and_then(|t| bar_look::opening(t.elapsed().as_secs_f32() * 1000., card_h));
        if shape.is_some() {
            window.request_animation_frame();
        } else {
            self.opening = None;
        }
        let keys = cx.global::<Settings>().quick_search_keys.clone();
        let preview_keys = cx.global::<Settings>().quick_search_preview_keys.clone();
        let held_key = last_key(&preview_keys).to_string();
        // (the preview keys are asked first: with Ctrl+F for them, the hint would name a key that does something else)
        let find_hint = preview_keys != "ctrl-f";
        let preview_hint: SharedString = if preview_keys.is_empty() {
            t!("Shift+Enter: önizle").into()
        } else {
            t!("{keys}: önizle").replace("{keys}", &crate::keymap_editor::pretty(&preview_keys)).into()
        };
        v_flex()
            .size_full()
            .children(rf_ui::wheel_pan::in_window(window, cx))
            .when(!bar, |d| d.bg(fill))
            // the transparent margin around the card is not the search: a click there closes it, as a click beside it does
            .when(bar, |d| {
                d.on_mouse_down(MouseButton::Left, move |ev, window, cx| {
                    let all = window.viewport_size();
                    let m = px(margin);
                    if ev.position.x < m || ev.position.y < m || ev.position.x > all.width - m || ev.position.y > all.height - m {
                        cx.defer(close);
                    }
                })
            })
            .text_color(p.text)
            // The search box binds Right to its own cursor, and a key that a binding took never reaches `capture_key_down`, so Right
            // opens the menu from here (the Menu key and Shift+F10 are not bound there). Only when it has nowhere to go in the text: after
            // Left or Home to fix a typo it moves the caret, as in any other field.
            .capture_action(cx.listener(move |this, edit: &rf_ui::input::Edit, window, cx| {
                let right = *edit == rf_ui::input::Edit::Move { key: "right", extend: false };
                if right && !this.input.read(cx).right_moves() && !this.dragging && crate::fluent_menu::current(window, cx).is_none() && (n > 0 || this.items_generation != this.generation) {
                    cx.stop_propagation();
                    this.menu_requested = true;
                    cx.notify();
                }
            }))
            // (whichever of them comes up first: Shift may be let go before Space)
            .capture_key_up(cx.listener(move |this, ev: &KeyUpEvent, _, cx| {
                if this.preview_held.is_some() && ev.keystroke.key == held_key {
                    this.preview_let_go(cx);
                }
            }))
            .capture_key_down(cx.listener(move |this, ev: &KeyDownEvent, window, cx| {
                if this.dragging {
                    cx.stop_propagation();
                    return;
                }
                if crate::fluent_menu::current(window, cx).is_some() {
                    return;
                }
                let m = &ev.keystroke.modifiers;
                let key = ev.keystroke.key.as_str();
                if result_menu::menu_key(key, m) && (n > 0 || this.items_generation != this.generation) {
                    cx.stop_propagation();
                    this.menu_requested = true;
                    cx.notify();
                    return;
                }
                if !preview_keys.is_empty() && crate::keymap_editor::keys_of(&ev.keystroke).as_deref() == Some(preview_keys.as_str()) {
                    cx.stop_propagation();
                    // (a held key repeats: one preview per press)
                    if !ev.is_held {
                        this.toggle_preview(cx);
                    }
                    return;
                }
                match key {
                    "down" if n > 0 => {
                        this.selected = (this.selected + 1) % n;
                        this.reveal = true;
                        this.follow_preview(cx);
                        // the keyboard stays in the search box while it walks the list, so typing keeps working (issue 2287)
                        this.input.update(cx, |s, cx| s.focus(window, cx));
                        cx.stop_propagation();
                        cx.notify();
                    }
                    "up" if n > 0 => {
                        this.selected = (this.selected + n - 1) % n;
                        this.reveal = true;
                        this.follow_preview(cx);
                        this.input.update(cx, |s, cx| s.focus(window, cx));
                        cx.stop_propagation();
                        cx.notify();
                    }
                    // Tab and Shift+Tab walk the results as the arrows do (#2743)
                    "tab" if n > 0 && !m.control && !m.alt && !m.platform => {
                        this.selected = (this.selected + if m.shift { n - 1 } else { 1 }) % n;
                        this.reveal = true;
                        this.follow_preview(cx);
                        cx.stop_propagation();
                        cx.notify();
                    }
                    // the words to a rustyfiles window, which searches every drive for them (the key hints name it)
                    "f" if m.control && !m.shift && !m.alt => {
                        cx.stop_propagation();
                        let query = this.input.read(cx).value().trim().to_string();
                        if !query.is_empty() {
                            search_everywhere(query, cx);
                            close_later(cx);
                        }
                    }
                    "delete" if m.shift && this.items.get(this.selected).is_some_and(|i| i.section == Section::Recent) => {
                        cx.stop_propagation();
                        let ix = this.selected;
                        this.forget_recent(Some(ix), cx);
                    }
                    "enter" => {
                        cx.stop_propagation();
                        this.activate(How::from_keys(m.control, m.shift), cx);
                    }
                    // (the preview first, then the search)
                    "escape" if !preview_keys.is_empty() && this.previewing => {
                        cx.stop_propagation();
                        this.toggle_preview(cx);
                    }
                    "escape" => {
                        cx.stop_propagation();
                        close_later(cx);
                    }
                    _ => {}
                }
            }))
            .child({
                let content = div().relative().w_full().child(
                    v_flex()
                        .w_full()
                        .child(
                            h_flex()
                                .h(px(if bar { bar_look::FIELD_H } else { 60. }))
                                .px_4()
                                .gap_3()
                                .items_center()
                                .relative()
                                // the New Year's frost (seasonal.rs), rounded like the window's top (8 px on Windows 11, none on 10)
                                .when(crate::seasonal::on(cx), |d| {
                                    let corner = if bar {
                                        bar_look::RADIUS
                                    } else if rf_win::osver::build() >= 22000 { f32::from(theme::RADIUS) } else { 0. };
                                    d.child(crate::seasonal::frost_corners(corner, 0., p.dark))
                                })
                                .when(!bar, |d| d.child(Icon::new(L::Search).size(icon::XL).text_color(p.text_secondary)))
                                .when(bar, |d| {
                                    // the icon is the bar's handle: a drag moves the bar, a double click puts it back
                                    d.child(div().id("qs-handle").flex_shrink_0().cursor_grab().children(hypersearch_logo()).on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                                            cx.stop_propagation();
                                            if this.frame.is_none() {
                                                this.frame = Some(this.placed - this.corner(window));
                                            }
                                            if ev.click_count >= 2 { this.move_home(window, cx) } else { window.start_window_move() }
                                        }),
                                    ))
                                })
                                .child(div().flex_1().map(|d| if bar { d.ml(px(-10.)).text_size(px(16.)) } else { d.text_lg() }).child(crate::text_menu::input(&self.input).appearance(false)))
                                .when(!bar, |d| d.children(hypersearch_logo()))
                                .when(bar && !query.is_empty(), |d| {
                                    d.child(
                                        rf_ui::a11y::button(div().id("qs-clear"), t!("Temizle"))
                                            .flex_shrink_0()
                                            .cursor_pointer()
                                            .opacity(0.7)
                                            .hover(|s| s.opacity(1.))
                                            .child(Icon::new(L::CircleX).size(px(15.)).text_color(p.text_tertiary))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.input.update(cx, |s, cx| {
                                                    s.set_value("", window, cx);
                                                    s.focus(window, cx);
                                                });
                                                this.run_search(cx);
                                            })),
                                    )
                                }),
                        )
                        .when(n > 0 || self.index_building, |d| d.child(div().h(px(1.)).w_full().bg(p.divider)))
                        .when(self.index_building, |d| {
                            d.child(div().px_4().pt_2().text_xs().text_color(p.text_tertiary).child(t!("Dosya dizini hazırlanıyor: bazı dosyalar henüz çıkmayabilir")))
                        })
                        .when(self.index_off && n > 0, |d| {
                            d.child(div().px_4().pt_2().text_xs().text_color(p.text_tertiary).child(t!("Dosya araması kapalı: Ayarlar'da ad dizinini açın")))
                        })
                        // (the list itself is the scrolled element: the scroll handle indexes its children, the section
                        // titles and the rows, so bringing the selected row into view works past the first one, issue 2287)
                        .child(list.id("qs-list").max_h(px(list_max)).overflow_y_scroll().track_scroll(&self.scroll))
                        .when(n > 0 && bar, |d| {
                            let mut hints: Vec<SharedString> = Vec::new();
                            if on_answer {
                                hints.push(format!("\u{21b5} {}", t!("Panoya kopyala")).into());
                            } else if !on_command {
                                hints.push(t!("Ctrl+Enter: klasörde göster").into());
                                hints.push(preview_hint.clone());
                            }
                            if find_hint {
                                hints.push(format!("Ctrl+F: {}", t!("Her yerde ara")).into());
                            }
                            hints.push("\u{2191}\u{2193}  \u{21b5}  Esc".into());
                            d.child(bar_look::footer(crate::keymap_editor::pretty(&keys), hints, &p))
                        })
                        .when(n > 0 && !bar, |d| {
                            d.child(
                                h_flex()
                                    .h(px(30.))
                                    .px_4()
                                    .gap_4()
                                    .items_center()
                                    .border_t_1()
                                    .border_color(p.divider)
                                    .text_xs()
                                    .text_color(p.text_tertiary)
                                    .when(on_command, |d| d.child(t!("Enter: çalıştır")))
                                    .when(!on_answer && !on_command, |d| d.child(t!("Enter: aç")).child(t!("Ctrl+Enter: klasörde göster")).child(preview_hint.clone()))
                                    .when(on_answer, |d| d.child(format!("Enter: {}", t!("Panoya kopyala"))))
                                    .when(find_hint && !query.trim().is_empty(), |d| d.child(format!("Ctrl+F: {}", t!("Her yerde ara"))))
                                    .child(t!("Esc: kapat")),
                            )
                        }),
                )
                // the window follows the content's height
                .child({
                    let me = cx.entity().downgrade();
                    canvas(
                        move |b, window, _| {
                            // (the bar's card has an edge of 1 px above and below its content)
                            let edge = if bar { 2. } else { 0. };
                            let h = (b.size.height + px(edge)).ceil().min(px(max_h)) + px(2. * margin);
                            if (f32::from(h) - f32::from(vh)).abs() > 1. {
                                window.on_next_frame(move |w, _| w.resize(size(px(width), h)));
                            }
                        },
                        move |_, _, window, _| {
                            let v = me.clone();
                            window.on_mouse_event(move |ev: &MouseDownEvent, phase, _, cx| {
                                if phase == DispatchPhase::Capture {
                                    let _ = v.update(cx, |this, _| this.drag_down(ev));
                                }
                            });
                            let v = me.clone();
                            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                                if phase == DispatchPhase::Capture {
                                    let _ = v.update(cx, |this, cx| this.drag_move(ev, window, cx));
                                }
                            });
                            let v = me.clone();
                            window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
                                if phase == DispatchPhase::Capture {
                                    let _ = v.update(cx, |this, cx| this.drag_up(ev, window, cx));
                                }
                            });
                        },
                    )
                    .absolute()
                    .inset_0()
                });
                if bar { bar_look::card(shape, &p, content.into_any_element()) } else { content }
            })
            .children(crate::fluent_menu::current(window, cx))
    }
}

#[cfg(test)]
mod tests {
    /// Issue 9362: an event in the Start menu's folders that changes no shortcut does not have the apps listed again.
    #[test]
    fn only_a_shortcut_that_came_went_or_differs_is_a_change() {
        let root = std::env::temp_dir().join(format!("rf-start-shortcuts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Folder")).unwrap();
        let (a, b) = (root.join("a.lnk"), root.join("Folder").join("b.lnk"));
        std::fs::write(&a, b"one").unwrap();
        let dirs = [root.clone(), root.join("not there")];
        let mut seen = std::collections::HashMap::new();
        assert!(super::shortcuts_changed(&dirs, &mut seen), "the first look");
        assert!(!super::shortcuts_changed(&dirs, &mut seen), "nothing happened");
        // the same file written again, with another time
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        std::fs::write(&a, b"one").unwrap();
        std::fs::File::options().write(true).open(&a).unwrap().set_modified(later).unwrap();
        assert!(!super::shortcuts_changed(&dirs, &mut seen), "the same content");
        std::fs::write(&a, b"another").unwrap();
        assert!(super::shortcuts_changed(&dirs, &mut seen), "another content");
        std::fs::write(&b, b"two").unwrap();
        assert!(super::shortcuts_changed(&dirs, &mut seen), "a new one in a folder");
        std::fs::remove_file(&b).unwrap();
        assert!(super::shortcuts_changed(&dirs, &mut seen), "one that went");
        assert!(!super::shortcuts_changed(&dirs, &mut seen));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bookmarks_are_found_by_the_profile_folders() {
        let root = std::env::temp_dir().join(format!("rf-bookmark-profiles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for profile in ["Profile 2", "Default", "Crashpad"] {
            std::fs::create_dir_all(root.join(profile)).unwrap();
        }
        // (a `Local State` that names other profiles changes nothing: it is not read)
        std::fs::write(root.join("Local State"), br#"{"profile":{"info_cache":{"Profile 9":{}}}}"#).unwrap();
        for profile in ["Profile 2", "Default"] {
            std::fs::write(root.join(profile).join("Bookmarks"), b"{}").unwrap();
        }
        let got = super::bookmark_files_in(&root);
        let missing = super::bookmark_files_in(&root.join("no such folder"));
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(got, [root.join("Default").join("Bookmarks"), root.join("Profile 2").join("Bookmarks")]);
        assert!(missing.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn ctrl_shift_enter_runs_only_programs_as_administrator() {
        use super::{How, Target};
        assert!(How::from_keys(true, true) == How::Admin && How::from_keys(true, false) == How::ShowInFolder);
        assert!(How::from_keys(false, true) == How::Preview && How::from_keys(false, false) == How::Open);
        let path = |p: &str, dir| Target::Path { path: p.into(), dir };
        let app = Target::App { id: "id".into(), name: "Notepad".into() };
        assert!([app, path(r"C:\t\tool.EXE", false), path(r"C:\t\run.cmd", false)].iter().all(|t| How::Admin.for_target(t) == How::Admin));
        // a document, a folder and a page do what Ctrl+Enter does
        let others = [path(r"C:\t\a.exe.pdf", false), path(r"C:\t\folder.exe", true), Target::Url { url: "https://example.com".into() }];
        assert!(others.iter().all(|t| How::Admin.for_target(t) == How::ShowInFolder));
        assert!(How::Preview.for_target(&others[0]) == How::Preview, "the other keys are not touched");
    }

    #[test]
    fn the_section_titles_do_not_take_result_rows_away() {
        use super::{LIST_ROWS, ROW_H, TITLE_H, list_height};
        // a full list: best match, apps, settings, files, bookmarks, web
        let titles = 6;
        let entries = |h: f32| ((h - TITLE_H * titles as f32) / ROW_H).floor();
        assert_eq!(entries(list_height(1600., 0., titles)), LIST_ROWS, "a raised entry count shows every visible row");
        // a short screen still sets the height, and two rows stay
        assert!(list_height(400., 0., titles) <= 400. - 61. - 31.);
        assert_eq!(list_height(150., 26., titles), ROW_H * 2.);
    }

    #[test]
    fn the_window_opens_as_tall_as_its_recent_list() {
        use super::first_height;
        // nothing to show: the search box alone
        assert_eq!(first_height(800., 0), 60.);
        // measured on the screen with eight items: 60 for the search box, 1 for the line, 407 for the list, 30 for the hints. A
        // difference of more than 1 px makes the window change its size after it is shown.
        assert!((first_height(800., 8) - 498.).abs() <= 1., "{}", first_height(800., 8));
        // a low screen: the list scrolls and the window stays on it
        let low = first_height(300., 8);
        assert!(low > 60. && low <= 300., "{low}");
    }

    #[test]
    fn a_slow_recent_list_does_not_hold_the_window_back() {
        use std::time::{Duration, Instant};
        assert_eq!(super::list_within(Duration::from_secs(20), Vec::new).map(|l| l.len()), Some(0));
        let asked = Instant::now();
        let slow = super::list_within(Duration::from_millis(20), || {
            std::thread::sleep(Duration::from_secs(5));
            Vec::new()
        });
        assert!(slow.is_none() && asked.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn an_empty_list_takes_no_room_under_the_search_box() {
        use super::list_has_foot;
        for bar in [false, true] {
            assert!(!list_has_foot(bar, 0, false), "nothing under the box: the field stands in the middle of the window, bar {bar}");
            assert!(list_has_foot(bar, 1, false), "room under the last result, bar {bar}");
        }
        assert!(list_has_foot(false, 0, true), "the note that the index is being built does not touch the window's edge");
    }

    #[test]
    fn the_search_uses_the_file_managers_backdrop() {
        use super::{BackdropPref, search_background};
        use super::WindowBackgroundAppearance::*;

        assert!(matches!(search_background(BackdropPref::Mica, false, false), MicaBackdrop));
        assert!(matches!(search_background(BackdropPref::MicaAlt, false, false), MicaAltBackdrop));
        assert!(matches!(search_background(BackdropPref::Acrylic, false, false), Blurred));
        assert!(matches!(search_background(BackdropPref::Solid, false, false), MicaBackdrop));
        assert!(matches!(search_background(BackdropPref::Solid, false, true), Opaque));
        assert!(matches!(search_background(BackdropPref::Glass, true, false), Transparent));
        assert!(matches!(search_background(BackdropPref::Glass, false, false), MicaBackdrop));
    }

    // (not `super::*`: gpui's own `test` attribute would come with it)
    use super::{Bookmark, ParsedQuery, Section, Target, WebSearch, app_score, direct_web_url, drag_path, file_score, fold, index_query, parse_bookmarks, recycle_bin_item, score, score_with, search, web_url};

    #[test]
    fn the_saved_list_of_apps_comes_back_as_it_was_and_a_broken_or_empty_one_is_no_list() {
        use super::{apps_from_json, apps_to_json};
        use rf_win::apps::App;
        let list = vec![
            App { name: "Hesap Makinesi".into(), id: "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into() },
            App { name: "Say \"hi\"".into(), id: r"C:\ProgramData\Start Menu\Programs\hi.lnk".into() },
        ];
        assert_eq!(apps_from_json(&apps_to_json(&list)), Some(list));
        for broken in ["", "[]", "{}", r#"[["Paint","#] {
            assert_eq!(apps_from_json(broken.as_bytes()), None, "{broken}");
        }
    }

    #[test]
    fn punctuation_in_a_web_query_does_not_bring_back_unrelated_files() {
        use super::{ParsedQuery, Use, matching_history};
        let target = Target::Path { path: "Report7.PDF".into(), dir: false };
        let used = [(target.key(), Use { count: 50, last: 1, title: String::new(), detail: String::new(), target })].into();
        for query in ["what is rust?", "why * here", "*.txt", "report??.pdf", "report* ext:txt"] {
            assert_eq!(matching_history(&used, query, &ParsedQuery::new(fold(query.trim()))).count(), 0, "{query}");
        }
        for query in ["report", "*.pdf", "REPORT?.pdf", "report* ext:pdf", "*"] {
            assert_eq!(matching_history(&used, query, &ParsedQuery::new(fold(query.trim()))).count(), 1, "{query}");
        }
        assert_eq!(web_url(WebSearch::Google, "why? *"), "https://www.google.com/search?q=why%3F+%2A");
    }

    #[test]
    fn forgetting_one_item_takes_its_use_and_its_choices_and_nothing_else() {
        use super::{Pick, Picks, Target, Use, forget_in};
        use std::collections::HashMap;
        let used = |id: &str| Use { count: 3, last: 1, title: id.into(), detail: String::new(), target: Target::App { id: id.into(), name: id.into() } };
        let mut map: HashMap<String, Use> = [("app:a".to_string(), used("a")), ("app:b".to_string(), used("b"))].into_iter().collect();
        let pick = Pick { count: 1, last: 1 };
        let mut picks: Picks = HashMap::new();
        picks.entry("ph".into()).or_default().insert("app:a".into(), pick);
        picks.entry("ph".into()).or_default().insert("app:b".into(), pick);
        picks.entry("x".into()).or_default().insert("app:a".into(), pick);
        forget_in(&mut map, &mut picks, Some("app:a"));
        assert!(!map.contains_key("app:a") && map.contains_key("app:b"));
        assert!(!picks.contains_key("x"), "a query left with no choice goes");
        assert_eq!(picks["ph"].keys().collect::<Vec<_>>(), ["app:b"]);
        forget_in(&mut map, &mut picks, None);
        assert!(map.is_empty() && picks.is_empty());
    }

    #[test]
    fn folding_and_scores() {
        assert_eq!(fold("Şarkılar İçin"), "sarkilar icin");
        // whole > start > word start > anywhere > initials
        let whole = score("Chrome", "chrome").unwrap();
        let start = score("Chrome Remote Desktop", "chrome").unwrap();
        let word = score("Google Chrome", "chrome").unwrap();
        let inside = score("Mychromeapp", "chrome").unwrap();
        let initials = score_with("Visual Studio Code", "vsc", true).unwrap();
        assert_eq!(score("Visual Studio Code", "vsc"), None);
        assert!(whole > start && start > word && word > inside && inside > initials, "{whole} {start} {word} {inside} {initials}");
        assert_eq!(score("Notepad", "xyz"), None);
        assert!(score("Şarkı listesi", "sarki").is_some());
        assert!(score("أحمد", &fold("احمد")).is_some());
        // spaces in the query still find a name written as one word
        let spaced = score_with("OneNote", "one note", true).unwrap();
        assert!(spaced < initials);
        assert!(score("OneNote", "one note").is_some());
        assert!(score_with("Windows PowerShell", "power shell", true).is_some());
        assert!(score("Notepad", "note pad").is_some());
        // the match must start at a word of the name
        assert_eq!(score("PhoneNotes", "one note"), None);
        // a file is found by its words too, wherever they are in the name, below what holds the text as it was typed
        assert_eq!(score("Windows11 26H2.iso", "26h2 .iso"), None);
        let words = file_score("Windows11 26H2.iso", &ParsedQuery::new("26h2 .iso".into())).unwrap();
        assert!(file_score("Windows11 26H2.iso", &ParsedQuery::new("iso windows".into())).is_some());
        assert!(file_score("Şarkı listesi 2026.txt", &ParsedQuery::new(fold("2026 şarkı"))).is_some());
        assert_eq!(file_score("Windows11 26H2.iso", &ParsedQuery::new("26h2 .zip".into())), None);
        assert_eq!(file_score("Windows11 26H2.iso", &ParsedQuery::new("zip".into())), None);
        assert!(words < file_score("one note.txt", &ParsedQuery::new("one note".into())).unwrap());
        assert!(words < score("OneNote", "one note").unwrap());
        // the index is asked for the longest word; one word, a pattern and `ext:` go to it as they were typed
        assert_eq!(index_query(" 26h2 .iso "), "26h2");
        assert_eq!(index_query("a windows b"), "windows");
        assert_eq!(index_query("report"), "report");
        assert_eq!(index_query("26h2 *.iso"), "26h2 *.iso");
        assert_eq!(index_query("ext:pdf my report"), "ext:pdf my report");
    }

    #[test]
    fn the_preview_gets_no_keys_that_type_or_that_the_list_has() {
        for keys in ["shift-space", "ctrl-space", "ctrl-p", "alt-q", "f3", "ctrl-shift-c"] {
            assert!(super::preview_can_have(keys), "{keys}");
        }
        for keys in ["space", "a", "shift-a", "-", "enter", "ctrl-enter", "escape", "down", "shift-tab", "delete", "ctrl-v", "ctrl-shift-z", "ctrl-alt-l", "shift-f10"] {
            assert!(!super::preview_can_have(keys), "{keys}");
        }
        assert_eq!(["shift-space", "f3", "ctrl--", "ctrl-shift-p"].map(super::last_key), ["space", "f3", "-", "p"]);
    }

    /// Issue 4730: the shortcuts pinned to Start are found by their names, each one, and never beside an app of the same name.
    #[test]
    fn a_pinned_shortcut_is_found_after_the_apps_and_not_beside_one_of_its_name() {
        let app = |name: &str, id: &str| rf_win::apps::App { name: name.into(), id: id.into() };
        let listed = [app("Phone Link", "phone!App"), app("Firefox", "ff"), app("Paint", "paint!App")];
        let own = |file: &str| format!(r"C:\cfg\start-pins\{file}.lnk");
        let pinned = [app("Phone tablet", &own("Phone tablet")), app("firefox ", &own("firefox")), app("Phone", &own("Phone")), app("Phone", &own("Phone (2)"))];
        let ids = |pinned: &[rf_win::apps::App], q: &str| -> Vec<String> {
            super::app_items(&listed, pinned, &super::ParsedQuery::new(q.into()), &|_: &super::Target| 0).into_iter().map(|i| if let super::Target::App { id, .. } = i.target { id } else { String::new() }).collect()
        };
        assert_eq!(ids(&pinned, "phone"), ["phone!App".to_string(), own("Phone tablet"), own("Phone"), own("Phone (2)")]);
        assert_eq!(ids(&pinned, "firefox"), ["ff"]);
        assert_eq!(ids(&[], "phone"), ["phone!App"], "nothing pinned: the apps alone, as before");
    }

    #[test]
    fn nearly_right_names_are_looked_for_only_when_wanted_and_never_for_a_pattern() {
        use super::{Settings, near_query};
        assert!(!Settings::default().quick_search_typos && near_query("projrep", false).is_none(), "off by default");
        for q in ["projrep", "win tool"] {
            assert!(near_query(q, true).is_some(), "{q}");
        }
        for q in ["*.pdf", "proj?ep", "ext:pdf report", "abc"] {
            assert!(near_query(q, true).is_none(), "{q}");
        }
    }

    #[test]
    fn a_loosely_similar_app_does_not_stand_above_a_nearer_file() {
        let comes = |q: &str, app: &str, file: Option<&str>| {
            let near = super::near_query(q, true).unwrap();
            super::app_comes(near.rank(app).unwrap(), file.map(|f| near.rank(f).unwrap()))
        };
        assert!(!comes("raport", "Mixed Reality Portal", Some("Reports")));
        assert!(!comes("reprot", "Repeater Host", Some("report January.docx")));
        // an app that is meant stays first, also where a file or folder of its name is as near
        assert!(comes("notpad", "Notepad", Some("not paid.pdf")) && comes("notpad", "Notepad", Some("Notepad")));
        assert!(comes("photshop", "Adobe Photoshop 2026", Some("Photoshop")));
        assert!(comes("raport", "Mixed Reality Portal", None), "nothing else was found");
    }

    #[test]
    fn remote_desktop_is_found_by_its_short_names_in_any_language() {
        let id = "Microsoft.Windows.RemoteDesktop";
        for name in ["Remote Desktop Connection", "Uzak Masaüstü Bağlantısı"] {
            for q in ["rdp", "mstsc", "mst"] {
                assert!(app_score(id, name, &ParsedQuery::new(q.into())).is_some(), "{name}: {q}");
            }
        }
        assert_eq!(app_score("Microsoft.Windows.Explorer", "File Explorer", &ParsedQuery::new("rdp".into())), None);
        // the display name still ranks above the program's name
        assert!(app_score(r"{GUID}\cmd.exe", "cmd", &ParsedQuery::new("cmd".into())) > app_score(r"{GUID}\cmd.exe", "Command Prompt", &ParsedQuery::new("cmd".into())));
    }

    #[test]
    fn bookmarks_from_browser_json() {
        let json = br#"{"checksum":"x","roots":{"bookmark_bar":{"type":"folder","name":"Bar","children":[
            {"type":"url","name":"GitHub","url":"https://github.com/"},
            {"type":"folder","name":"Dev","children":[{"type":"url","name":"","url":"https://docs.rs/"}]},
            {"type":"url","name":"Bookmarklet","url":"javascript:alert(1)"}]},
            "other":{"type":"folder","children":[]},"synced":{"type":"folder","children":[]}},"version":1}"#;
        let b = parse_bookmarks(json);
        assert_eq!(b, vec![Bookmark { name: "GitHub".into(), url: "https://github.com/".into() }, Bookmark { name: "https://docs.rs/".into(), url: "https://docs.rs/".into() }]);
    }

    #[test]
    fn pasted_file_and_folder_paths_find_the_exact_target_without_an_index() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let folder = std::env::temp_dir().join(format!("rustyfiles path test {} {stamp}", std::process::id()));
        let file = folder.join("sample image.png");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(&file, []).unwrap();

        let look_up = |path: &std::path::Path, dir| {
            let path_text = path.display();
            [path_text.to_string(), format!("  \"{path_text}\"  "), format!("'{path_text}'")]
                .map(|query| (search(&query, WebSearch::Google, false, false, false, None, None), path.to_path_buf(), dir))
        };
        let results = look_up(&file, false).into_iter().chain(look_up(&folder, true));
        let missing = super::direct_file_path(&folder.join("missing.png").display().to_string());

        std::fs::remove_file(&file).unwrap();
        std::fs::remove_dir(&folder).unwrap();

        for (found, path, dir) in results {
            assert_eq!(found.items.len(), 1);
            assert_eq!(found.items[0].section, Section::Files);
            assert_eq!(found.items[0].target, Target::Path { path, dir });
            assert!(!found.index_building && !found.index_off);
        }
        assert!(missing.is_none());
        assert!(super::direct_file_path(r"sample image.png").is_none());
        assert!(super::direct_file_path(r"C:sample image.png").is_none());
    }

    #[test]
    #[cfg(windows)]
    fn a_drive_is_found_by_its_letter_and_colon() {
        let letter = std::env::var("SystemDrive").unwrap().to_ascii_uppercase();
        let root = std::path::PathBuf::from(format!("{letter}\\"));
        for query in [letter.clone(), letter.to_lowercase(), format!(" {letter} "), format!("{letter}\\"), format!("{letter}/")] {
            let found = search(&query, WebSearch::Google, false, false, false, None, None).items;
            assert_eq!(found[0].target, Target::Path { path: root.clone(), dir: true }, "{query:?}");
            assert!(found[0].title.contains(&format!("({letter})")), "{:?}", found[0].title);
        }
        // a letter alone, and a name after the colon, are left to the search
        for query in ["c", ":", "1:", "cc:", "C:x", "C::"] {
            assert_eq!(super::typed_drive(query), None, "{query:?}");
        }
    }

    /// Start had only the web search for a path (Discord, 2026-12-30).
    #[test]
    fn start_opens_a_typed_path_too() {
        let start = |q: &str| super::search_start(q, crate::settings::WebSearch::Google, false, &[], &super::Ranking::for_query(q));
        let root = std::path::PathBuf::from(std::env::var("SystemRoot").unwrap());
        let found = start("%systemroot%");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].target, Target::Path { path: root.clone(), dir: true });
        // still being typed: the folder it is on the way to, and the web search stays
        let near = start(r"%systemroot%\System3");
        assert_eq!(near[0].target, Target::Path { path: root.join("System32"), dir: true });
        assert!(near.iter().any(|i| matches!(i.target, Target::Web { .. })));
        assert!(start("50% off").iter().all(|i| !matches!(i.target, Target::Path { .. })));
    }

    #[test]
    fn a_path_written_with_an_environment_variable_is_found() {
        let root = std::env::var("SystemRoot").unwrap();
        let found = super::direct_file_path("%systemroot%").unwrap();
        assert_eq!(found.target, Target::Path { path: std::path::PathBuf::from(&root), dir: true });
        let inside = super::direct_file_path(r" %SystemRoot%\System32 ").unwrap();
        assert_eq!(inside.target, Target::Path { path: std::path::Path::new(&root).join("System32"), dir: true });
        // a name that is not set, a lone sign and a percent in a plain search stay as they were typed
        assert_eq!(super::expand_percent_vars(r"%no such name here%\a"), r"%no such name here%\a");
        assert_eq!(super::expand_percent_vars("100% done"), "100% done");
        assert_eq!(super::expand_percent_vars("%%"), "%%");
        assert!(super::direct_file_path(r"%no such name here%\a").is_none());
        assert!(super::direct_file_path("50% off").is_none());
    }

    #[test]
    #[cfg(windows)]
    fn a_path_that_is_not_there_offers_what_is_nearest() {
        let root = std::env::temp_dir().join(format!("rf-near-path-{}", std::process::id()));
        std::fs::create_dir_all(root.join("Reports")).unwrap();
        std::fs::write(root.join("report.txt"), "a").unwrap();
        std::fs::write(root.join("other.txt"), "a").unwrap();
        let paths = |q: &str| super::near_paths(q).into_iter().map(|i| i.target).collect::<Vec<_>>();
        // half a name: what starts with it, folders first
        assert_eq!(
            paths(&root.join("REP").display().to_string()),
            [Target::Path { path: root.join("Reports"), dir: true }, Target::Path { path: root.join("report.txt"), dir: false }]
        );
        // nothing like it: the nearest folder that is there, however far up
        let above = [Target::Path { path: root.clone(), dir: true }];
        assert_eq!(paths(&root.join("shell-startup.log").display().to_string()), above);
        assert_eq!(paths(&root.join(r"no\such\folder").display().to_string()), above);
        // the web search stays, below them
        let found = search(&root.join("nope").display().to_string(), WebSearch::Google, false, false, false, None, None);
        assert_eq!(found.items[0].target, above[0]);
        assert_eq!(found.items.last().unwrap().section, Section::Web);
        // and what is no drive path is left to the search
        assert!(paths("report").is_empty() && paths("50% off").is_empty() && paths(r"\\server\share\x").is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_pasted_web_address_is_the_direct_result() {
        for (query, url) in [
            (" https://example.com/path?q=a%20b&key=2#part \r\n", "https://example.com/path?q=a%20b&key=2#part"),
            ("HTTP://localhost:8080", "HTTP://localhost:8080"),
            ("http://[::1]:8080/test", "http://[::1]:8080/test"),
            ("www.example.com/path", "https://www.example.com/path"),
        ] {
            let found = search(query, WebSearch::Google, false, false, false, None, None);
            assert_eq!(found.items.len(), 1);
            let item = &found.items[0];
            assert_eq!(item.section, Section::Web);
            assert!(matches!(&item.target, Target::Url { url: actual } if actual == url));
            assert!(!found.index_building && !found.index_off);
        }
    }

    #[test]
    fn only_whole_http_and_https_addresses_open_directly() {
        for query in [
            "release.notes", "search https://example.com", "https://example.com another word",
            "https://example.com\nhttps://example.org", "file:///C:/notes.txt", "javascript:alert(1)",
            "ms-settings://display", "https://", "https:///path", "https://:443",
            "https://example.com:notaport", "https://name@example.com", r"https://example.com\path", "www.",
        ] {
            assert_eq!(direct_web_url(query), None, "{query}");
        }
    }

    #[test]
    fn the_recycle_bin_is_found_by_its_name_in_any_language() {
        // issue 3208: Start search offered no Recycle Bin, because no source stands for it
        for q in ["recycle", "recycle bin", "geri", "geri donusum"] {
            let item = recycle_bin_item(&ParsedQuery::new(fold(q)), &|_| 0).unwrap_or_else(|| panic!("{q} finds the Recycle Bin"));
            assert_eq!(item.target, Target::RecycleBin);
            assert_eq!(item.target.key(), "recycle-bin");
        }
        assert!(recycle_bin_item(&ParsedQuery::new(fold("notepad")), &|_| 0).is_none());
        assert_eq!(drag_path(&Target::RecycleBin), None);
    }

    #[test]
    fn the_web_search_can_be_turned_off() {
        assert!(super::web_item("rust", WebSearch::Off).is_none());
        assert_eq!(super::web_item(" rust ", WebSearch::Bing).unwrap().target, Target::Web { query: "rust".into() });
        // an address typed whole is still opened: it is no search
        assert!(direct_web_url("https://example.com").is_some());
    }

    #[test]
    fn web_search_urls() {
        assert_eq!(web_url(WebSearch::Google, "rust gpui"), "https://www.google.com/search?q=rust+gpui");
        assert_eq!(web_url(WebSearch::DuckDuckGo, "ç&="), "https://duckduckgo.com/?q=%C3%A7%26%3D");
        assert_eq!(web_url(WebSearch::Brave, "rust gpui ç"), "https://search.brave.com/search?q=rust+gpui+%C3%A7");
    }

    #[test]
    fn start_menu_program_dirs_include_user_and_system_programs() {
        let dirs = super::start_menu_program_dirs();
        assert!(!dirs.is_empty());
        assert!(dirs.iter().all(|d| d.ends_with(r"Microsoft\Windows\Start Menu\Programs")));
    }

    #[test]
    fn brave_is_kept_in_the_settings_file_by_its_name() {
        #[derive(serde::Serialize, serde::Deserialize)]
        struct File {
            web_search: WebSearch,
        }
        assert_eq!(toml::to_string(&File { web_search: WebSearch::Brave }).unwrap().trim(), "web_search = \"brave\"");
        assert_eq!(toml::from_str::<File>("web_search = \"brave\"").unwrap().web_search, WebSearch::Brave);
    }
}

#[cfg(test)]
mod pick_tests {
    use std::collections::HashMap;
    use std::path::PathBuf;

    use super::{BEST_MIN, Item, MAX_PICK_QUERIES, MAX_PICKS_PER_QUERY, Pick, Picks, Section, Target, best_key, merge_with, note_pick, parse_picks, pick_points, pick_query, pick_weights, score_with};

    const DAY: u64 = 86_400;
    const NOW: u64 = 1_800_000_000;

    fn app(name: &str, score: i32) -> Item {
        Item { target: Target::App { id: format!("id-{name}"), name: name.into() }, title: name.into(), detail: String::new(), section: Section::Apps, score }
    }
    fn file(path: &str, score: i32) -> Item {
        Item { target: Target::Path { path: PathBuf::from(path), dir: false }, title: path.into(), detail: String::new(), section: Section::Files, score }
    }
    fn web(q: &str) -> Item {
        Item { target: Target::Web { query: q.into() }, title: q.into(), detail: String::new(), section: Section::Web, score: 0 }
    }

    #[test]
    fn a_result_can_keep_the_window_an_answer_or_a_command_never_does() {
        use super::{calc_item, opens_something};
        assert!(opens_something(&file("C:\\t\\report.pdf", 1)));
        assert!(opens_something(&app("Notepad", 1)));
        assert!(!opens_something(&calc_item("4".into())));
        // (".." and "~" are folders, but they are commands for the open tab)
        assert!(!opens_something(&Item { section: Section::Command, ..file("C:\\t", 1) }));
    }

    #[test]
    fn a_choice_is_kept_under_the_letters_it_was_made_with_folded_like_the_matching() {
        let mut p = Picks::new();
        assert!(note_pick(&mut p, "  PH ", "app:photoshop", NOW));
        assert!(note_pick(&mut p, "ph", "app:photoshop", NOW + 5));
        assert!(note_pick(&mut p, "Şarkı", "path:c:\\sarki.mp3", NOW));
        assert!(!note_pick(&mut p, "   ", "app:x", NOW), "nothing typed: nothing to learn");
        assert_eq!(p.len(), 2);
        assert_eq!(p["ph"]["app:photoshop"], Pick { count: 2, last: NOW + 5 });
        assert!(p.contains_key("sarki"));
        assert_eq!(pick_query(&"x".repeat(200)).chars().count(), 48, "a sentence is not a habit");
    }

    #[test]
    fn one_choice_puts_the_chosen_app_above_a_better_match_by_name() {
        // "ph": Phone Link begins with it, Photoshop only has a word that does
        let (phone, shop) = (score_with("Phone Link", "ph", true).unwrap(), score_with("Adobe Photoshop 2026", "ph", true).unwrap());
        assert!(phone > shop);
        let mut p = Picks::new();
        note_pick(&mut p, "ph", "app:shop", NOW);
        let w = pick_weights(&p, "ph", NOW);
        assert!(shop + pick_points(w["app:shop"]) > phone, "one choice is enough");
        assert_eq!(pick_points(0.0), 0);
        assert!(pick_points(1.0) >= 270);
        assert_eq!(pick_points(1_000.0), 800, "never more than a whole step of the matching and a half");
    }

    #[test]
    fn a_choice_counts_in_full_for_its_own_letters_less_for_shorter_or_longer_ones_and_not_for_others() {
        let mut p = Picks::new();
        note_pick(&mut p, "pho", "app:shop", NOW);
        let at = |q: &str| pick_weights(&p, q, NOW).get("app:shop").copied().unwrap_or(0.0);
        assert!((at("pho") - 1.0).abs() < 1e-9);
        assert!((at("ph") - 0.6).abs() < 1e-9, "typed more then, less now");
        assert!((at("p") - 0.6).abs() < 1e-9);
        assert!((at("photo") - 0.4).abs() < 1e-9, "typed less then, more now");
        assert_eq!(at("x"), 0.0);
        assert_eq!(at("hop"), 0.0, "not the same beginning");
        assert!(pick_weights(&p, "", NOW).is_empty(), "no query: nothing");
    }

    #[test]
    fn choices_add_up_and_fade_without_use() {
        let mut p = Picks::new();
        for i in 0..3 {
            note_pick(&mut p, "ra", "path:c:\\rapor.xlsx", NOW + i);
        }
        let w = |now: u64| pick_weights(&p, "ra", now)["path:c:\\rapor.xlsx"];
        assert!((w(NOW + 2) - 3.0).abs() < 1e-3);
        assert!((w(NOW + 60 * DAY) - 1.5).abs() < 0.01, "half after two months");
        assert!(w(NOW + 120 * DAY) >= BEST_MIN, "three choices are remembered for a season");
        assert!(w(NOW + 365 * DAY) < BEST_MIN, "and not for ever");
    }

    #[test]
    fn the_item_the_picks_speak_for_most_becomes_the_first_row_whatever_its_kind() {
        let local = vec![app("Rapor Aracı", 840), app("Radyo", 830), web("ra")];
        let files = vec![file("C:\\rapor.xlsx", 700), file("C:\\raf.txt", 650)];
        // nothing learned: the sections in their order, as before
        let plain = merge_with(&HashMap::new(), local.clone(), files.clone());
        assert_eq!(plain.iter().map(|i| i.section).collect::<Vec<_>>(), [Section::Apps, Section::Apps, Section::Files, Section::Files, Section::Web]);
        // the file was opened for these letters: it is the first row, under a heading of its own, and the rest keeps its order
        let mut p = Picks::new();
        note_pick(&mut p, "ra", "path:c:\\rapor.xlsx", NOW);
        let got = merge_with(&pick_weights(&p, "ra", NOW), local.clone(), files.clone());
        assert_eq!((got[0].title.as_str(), got[0].section), ("C:\\rapor.xlsx", Section::Best));
        assert_eq!(got.iter().skip(1).map(|i| i.title.as_str()).collect::<Vec<_>>(), ["Rapor Aracı", "Radyo", "C:\\raf.txt", "ra"]);
        // an app chosen more often for the same letters is the best match instead; there is only ever one
        note_pick(&mut p, "ra", "app:id-Radyo", NOW);
        note_pick(&mut p, "ra", "app:id-Radyo", NOW);
        let got = merge_with(&pick_weights(&p, "ra", NOW), local.clone(), files.clone());
        assert_eq!((got[0].title.as_str(), got[0].section), ("Radyo", Section::Best));
        assert_eq!(got.iter().filter(|i| i.section == Section::Best).count(), 1);
        assert_eq!(got.len(), 5, "nothing is lost and nothing shown twice");
        // a weak hint is not a best match (one choice for a single letter, long ago), and what is not among the rows cannot be one
        let mut weak = Picks::new();
        note_pick(&mut weak, "r", "app:id-Radyo", NOW - 200 * DAY);
        assert!(merge_with(&pick_weights(&weak, "ra", NOW), local.clone(), files.clone()).iter().all(|i| i.section != Section::Best));
        let mut gone = Picks::new();
        note_pick(&mut gone, "ra", "app:id-Silinmiş", NOW);
        assert!(merge_with(&pick_weights(&gone, "ra", NOW), local, files).iter().all(|i| i.section != Section::Best));
    }

    #[test]
    fn the_web_search_is_never_the_best_match() {
        let mut w = HashMap::new();
        w.insert("web:ra".to_string(), 9.0);
        let got = merge_with(&w, vec![app("Radyo", 830), web("ra")], Vec::new());
        assert!(got.iter().all(|i| i.section != Section::Best));
    }

    #[test]
    fn the_best_key_is_the_heaviest_from_the_threshold_on() {
        let mut w = HashMap::new();
        assert_eq!(best_key(&w), None);
        w.insert("app:a".to_string(), BEST_MIN - 0.01);
        assert_eq!(best_key(&w), None);
        w.insert("path:c:\\x".to_string(), 2.0);
        w.insert("app:b".to_string(), 1.0);
        assert_eq!(best_key(&w).map(String::as_str), Some("path:c:\\x"));
    }

    #[test]
    fn the_list_of_choices_stays_small() {
        let mut p = Picks::new();
        for i in 0..20u64 {
            note_pick(&mut p, "a", &format!("app:{i}"), NOW + i);
        }
        assert_eq!(p["a"].len(), MAX_PICKS_PER_QUERY);
        assert!(p["a"].contains_key("app:19"), "the newest choice stays");
        for i in 0..(MAX_PICK_QUERIES as u64 + 50) {
            note_pick(&mut p, &format!("q{i}"), "app:x", NOW + 100 + i);
        }
        assert!(p.len() <= MAX_PICK_QUERIES);
        assert!(p.contains_key(&format!("q{}", MAX_PICK_QUERIES + 49)), "the newest query stays");
        assert!(!p.contains_key("a"), "the oldest went");
    }

    #[test]
    fn a_picks_file_is_read_entry_by_entry_and_comes_back_as_it_was_written() {
        let mut p = Picks::new();
        note_pick(&mut p, "ph", "app:shop", NOW);
        assert_eq!(parse_picks(&serde_json::to_vec(&p).unwrap()), p);
        // an entry of another shape does not cost the others; rubbish is an empty list
        let mixed = br#"{"ph":{"app:shop":{"count":2,"last":5}},"x":"not a map","y":{"k":{"count":"many"}}}"#;
        let got = parse_picks(mixed);
        assert_eq!(got.len(), 1);
        assert_eq!(got["ph"]["app:shop"], Pick { count: 2, last: 5 });
        assert!(parse_picks(b"not json").is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_result_drag_preserves_paths_and_folder_flags() {
        use super::{FileDragPaths, Target, result_drag_files};
        use std::path::PathBuf;
        for (name, dir) in [("/tmp/звіт 1.txt", false), ("/tmp/photos", true)] {
            let path = PathBuf::from(name);
            let target = Target::Path { path: path.clone(), dir };
            assert_eq!(result_drag_files(&target), Some(FileDragPaths::new([(path, dir)])));
        }
        for name in ["/", "relative.txt"] {
            assert_eq!(result_drag_files(&Target::Path { path: name.into(), dir: false }), None);
        }
        assert_eq!(result_drag_files(&Target::RecycleBin), None);
    }

    #[test]
    fn only_file_and_folder_targets_can_be_dragged_out() {
        use super::{Target, drag_path};
        use std::path::PathBuf;
        let file = PathBuf::from(r"C:\docs\report.pdf");
        let dir = PathBuf::from(r"C:\docs");
        assert_eq!(drag_path(&Target::Path { path: file.clone(), dir: false }), Some(file));
        assert_eq!(drag_path(&Target::Path { path: dir.clone(), dir: true }), Some(dir));
        assert_eq!(drag_path(&Target::Path { path: PathBuf::from(r"C:\"), dir: true }), None);
        assert_eq!(drag_path(&Target::App { id: "app".into(), name: "App".into() }), None);
        assert_eq!(drag_path(&Target::Url { url: "https://example.com".into() }), None);
        assert_eq!(drag_path(&Target::Web { query: "rust".into() }), None);
        assert_eq!(drag_path(&Target::Setting { launch: "ms-settings:display".into(), name: "Display".into() }), None);
        assert_eq!(drag_path(&Target::Calc { result: "42".into() }), None);
    }

    #[test]
    fn drag_starts_only_past_the_threshold() {
        use super::moved_past_drag_threshold;
        use gpui::{point, px};
        let origin = point(px(100.), px(200.));
        assert!(!moved_past_drag_threshold(origin, origin));
        assert!(!moved_past_drag_threshold(origin, point(px(108.), px(200.))));
        assert!(!moved_past_drag_threshold(origin, point(px(104.), px(204.))));
        assert!(moved_past_drag_threshold(origin, point(px(109.), px(200.))));
        assert!(moved_past_drag_threshold(origin, point(px(105.), px(204.))));
    }

    #[test]
    fn drag_completion_closes_on_drop_or_lost_focus() {
        use super::should_close_after_drag;
        assert!(should_close_after_drag(1, 42, 42), "dropped onto a target");
        assert!(!should_close_after_drag(0, 42, 42), "cancelled while quick search still has focus");
        assert!(should_close_after_drag(0, 42, 7), "cancelled after another window took focus");
        assert!(should_close_after_drag(0, 0, 0));
    }
}

#[cfg(test)]
mod installed_tests {
    #[test]
    fn the_search_stays_only_when_the_foreground_came_back_to_it() {
        assert!(super::stays_open(42, 42));
        assert!(!super::stays_open(42, 7), "another window took it");
        assert!(!super::stays_open(42, 0), "nobody has it after the wait");
        assert!(!super::stays_open(0, 0));
    }

    use super::still_installed;

    #[test]
    fn an_app_that_is_gone_is_not_offered_again() {
        let app = |id: &str| rf_win::apps::App { id: id.into(), name: String::new() };
        let list = vec![app(r"{6D809377-6AF0-444B-8957-A3773F02200E}\Image-Line\FL Studio 2026\FL64.exe")];
        assert!(!still_installed(r"{6D809377-6AF0-444B-8957-A3773F02200E}\Image-Line\FL Studio 2025\FL64.exe", &list));
        assert!(still_installed(r"{6d809377-6af0-444b-8957-a3773f02200e}\Image-Line\FL Studio 2026\FL64.exe", &list), "letters' case does not matter");
        assert!(still_installed("anything", &[]), "no list yet: nothing is taken away");
    }

    #[test]
    fn fullscreen_only_blocks_when_the_setting_is_off() {
        assert!(super::blocked_by_fullscreen(false, true));
        assert!(!super::blocked_by_fullscreen(false, false));
        assert!(!super::blocked_by_fullscreen(true, true));
        assert!(!super::blocked_by_fullscreen(true, false));
    }

    #[test]
    fn dirty_refresh_runs_one_background_job_at_a_time_and_resets_after_panic() {
        use std::sync::atomic::AtomicBool;
        use std::time::Duration;
        static FLAG: AtomicBool = AtomicBool::new(false);
        let (release, held) = std::sync::mpsc::channel::<()>();
        let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
        assert!(super::spawn_dirty_refresh_with(&FLAG, move || {
            let _ = started_tx.send(());
            let _ = held.recv_timeout(Duration::from_secs(5));
        }));
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        // A second ask while the first is running is coalesced.
        assert!(!super::spawn_dirty_refresh_with(&FLAG, || {}));
        let _ = release.send(());
        // Wait for the guard to release the flag, then verify a panicking job also releases it.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while FLAG.load(std::sync::atomic::Ordering::Acquire) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(super::spawn_dirty_refresh_with(&FLAG, || panic!("simulated refresh panic")));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while FLAG.load(std::sync::atomic::Ordering::Acquire) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!FLAG.load(std::sync::atomic::Ordering::Acquire), "flag resets even when the refresh panics");
    }
}
