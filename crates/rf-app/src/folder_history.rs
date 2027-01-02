//! The folders the user went to, kept across runs (`%LOCALAPPDATA%\rustyfiles\folder_history.json`), so they can be found again
//! by a few letters: in the command palette (Ctrl+Shift+P, unless `palette_folder_history` is off) and in the folder-only search
//! (Ctrl+P, `SearchFolderHistory`). The sidebar's recent folders are the last of them ([`listed`]).
//!
//! A folder a tab lands on is recorded by [`record`]; the list is written a moment later on a worker, merged with what the file
//! holds by then, so two rustyfiles processes keep each other's visits. [`rank`] orders the list for what was typed. Folders on
//! `history_excluded` are never in it ([`set_excluded`]).

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use rf_core::Location;
use serde::{Deserialize, Serialize};

/// How many folders are kept (the least recently visited go first).
const KEEP: usize = 500;
const FILE: &str = "folder_history.json";
/// A burst of visits is written once, this long after the first of them.
const SAVE_AFTER: Duration = Duration::from_secs(2);
/// A folder left within this time for one inside it was only on the way there: the sidebar does not list it.
const PASSING_MS: i64 = 5000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Visit {
    #[serde(serialize_with = "rf_core::tags::path_as_text")]
    pub path: PathBuf,
    /// When it was last visited (ms since the Unix epoch).
    pub last_ms: i64,
    /// How many times it was visited.
    pub count: u32,
    /// The path's comparison key ([`key`]), kept beside it so a folder open does not remake every remembered
    /// folder's key to find one. Not written to the file; filled again when the file is read.
    #[serde(skip)]
    pub key: String,
}

impl Visit {
    pub fn new(path: PathBuf, last_ms: i64, count: u32) -> Visit {
        let key = key(&path);
        Visit { path, last_ms, count, key }
    }
}

#[derive(Default)]
struct Store {
    /// Most recently visited first.
    visits: Vec<Visit>,
    loaded: bool,
    save_pending: bool,
    /// The sidebar's recent folders, as listed last.
    listed: Vec<PathBuf>,
    /// What [`forget`] took out in this run: a [`key`] ("" for every folder) and when.
    forgotten: Vec<(String, i64)>,
    /// `history_excluded`: folders that, with all below them, are never kept (issue 5722).
    excluded: Vec<String>,
}

static STORE: LazyLock<Mutex<Store>> = LazyLock::new(|| Mutex::new(Store::default()));

fn file() -> Option<PathBuf> {
    // tests load folders too: they must not read or write the user's own history
    if cfg!(test) {
        return None;
    }
    crate::settings::local_data_dir().map(|d| d.join(FILE))
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

fn read_file() -> Vec<Visit> {
    let mut visits: Vec<Visit> = file().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    for v in &mut visits {
        v.key = key(&v.path);
    }
    visits
}

fn loaded(st: &mut Store) -> &mut Vec<Visit> {
    if !st.loaded {
        take_in(st, read_file());
    }
    &mut st.visits
}

/// The file's list into the one in memory, without what was taken out since.
fn take_in(st: &mut Store, on_disk: Vec<Visit>) {
    st.loaded = true;
    st.visits = merge(std::mem::take(&mut st.visits), on_disk);
    let Store { visits, forgotten, excluded, .. } = st;
    // (another process's file may still hold a folder left out since)
    let excluded_keys: Vec<String> = excluded.iter().filter(|e| !e.is_empty()).map(|e| key(Path::new(e))).collect();
    visits.retain(|v| !is_excluded_key(&v.key, &excluded_keys));
    // The forgotten folders by key, latest first: the list only grows in a run, and checking
    // every visit against every one of them got slower with every folder taken out. Nothing is
    // dropped from the list: another process can still write a forgotten folder back, and it
    // has to be taken out again then.
    if forgotten.len() < 32 {
        visits.retain(|v| !forgotten.iter().any(|(fk, at)| v.last_ms <= *at && (fk.is_empty() || *fk == v.key)));
    } else {
        let mut latest: std::collections::HashMap<&str, i64> = std::collections::HashMap::new();
        let mut all: Option<i64> = None;
        for (k, at) in forgotten.iter() {
            if k.is_empty() {
                all = Some(all.map_or(*at, |a: i64| a.max(*at)));
            } else {
                latest.entry(k.as_str()).and_modify(|a| *a = (*a).max(*at)).or_insert(*at);
            }
        }
        visits.retain(|v| {
            let forgotten_at = all.into_iter().chain(latest.get(v.key.as_str()).copied()).max();
            !forgotten_at.is_some_and(|at| v.last_ms <= at)
        });
    }
}

/// The same folder whatever its case or a trailing separator (Windows paths). On Linux "Work" and "work" are two folders.
fn key(p: &Path) -> String {
    let s = p.to_string_lossy();
    if cfg!(target_os = "linux") && s.starts_with('/') {
        return s.trim_end_matches('/').to_string();
    }
    s.trim_end_matches(['\\', '/']).to_lowercase()
}

/// Notes a visit to `loc` (folders on disk or the network only; a path carrying a password is never kept).
pub fn record(loc: &Location) {
    let Location::Path(p) = loc else { return };
    let s = p.to_string_lossy();
    if s.is_empty() || rf_core::history::redact_credentials(&s) != s {
        return;
    }
    let mut st = STORE.lock();
    // only the list in memory: this runs on the UI thread at every folder load, the first one during the start, so the file is read
    // by the save below on its worker (a visit made before that merges with what the file holds)
    if !visit_in(&mut st, p, now_ms()) {
        return;
    }
    if !st.save_pending {
        st.save_pending = true;
        let _ = std::thread::Builder::new().name("rf-history-save".into()).spawn(|| {
            std::thread::sleep(SAVE_AFTER);
            save();
        });
    }
}

fn touch(visits: &mut Vec<Visit>, p: &Path, now: i64) {
    let k = key(p);
    match visits.iter().position(|v| v.key == k) {
        Some(i) => {
            let mut v = visits.remove(i);
            // the folder that is already the latest again (a refresh, a reload) is not another visit
            if i != 0 {
                v.count = v.count.saturating_add(1);
            }
            v.last_ms = now;
            v.path = p.to_path_buf();
            visits.insert(0, v);
        }
        None => {
            visits.insert(0, Visit { path: p.to_path_buf(), last_ms: now, count: 1, key: k });
            visits.truncate(KEEP);
        }
    }
}

/// Whether `p` is one of the `excluded` folders or lies below one.
fn is_excluded(p: &Path, excluded: &[String]) -> bool {
    let keys: Vec<String> = excluded.iter().filter(|e| !e.is_empty()).map(|e| key(Path::new(e))).collect();
    is_excluded_key(&key(p), &keys)
}

fn is_excluded_key(k: &str, excluded_keys: &[String]) -> bool {
    excluded_keys.iter().any(|e| {
        // whole names only: C:\Foo is not C:\Foobar
        k.strip_prefix(e.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with(['\\', '/']))
    })
}

/// A visit into the list in memory, unless the folder is left out of the history.
fn visit_in(st: &mut Store, p: &Path, now: i64) -> bool {
    if is_excluded(p, &st.excluded) {
        return false;
    }
    touch(&mut st.visits, p, now);
    true
}

/// Takes the new list of left-out folders and drops what it covers; `true` when the list changed.
fn exclude_in(st: &mut Store, excluded: &[String]) -> bool {
    if st.excluded == excluded {
        return false;
    }
    st.excluded = excluded.to_vec();
    let keys: Vec<String> = excluded.iter().filter(|e| !e.is_empty()).map(|e| key(Path::new(e))).collect();
    st.visits.retain(|v| !is_excluded_key(&v.key, &keys));
    true
}

/// `history_excluded` as the settings have it now (at the start and on every change). What a new entry covers leaves the file
/// too, on a worker (issue 5722).
pub fn set_excluded(excluded: &[String]) {
    let changed = exclude_in(&mut STORE.lock(), excluded);
    if changed && !excluded.is_empty() {
        std::thread::spawn(save);
    }
}

/// Puts `dir` on the list of folders left out, once.
pub fn leave_out(list: &mut Vec<String>, dir: &Path) {
    let d = dir.to_string_lossy().trim_end_matches('\\').to_string();
    if !d.is_empty() && !list.iter().any(|e| key(Path::new(e)) == key(dir)) {
        list.push(d);
    }
}

/// Both lists in one: a folder in both keeps its latest visit and its larger count; most recent first, at most [`KEEP`].
fn merge(a: Vec<Visit>, b: Vec<Visit>) -> Vec<Visit> {
    let mut out: Vec<Visit> = Vec::with_capacity(a.len().max(b.len()));
    for v in a.into_iter().chain(b) {
        match out.iter_mut().find(|o| o.key == v.key) {
            Some(o) => {
                if v.last_ms > o.last_ms {
                    o.last_ms = v.last_ms;
                    o.path = v.path;
                }
                o.count = o.count.max(v.count);
            }
            None => out.push(v),
        }
    }
    out.sort_by(|x, y| y.last_ms.cmp(&x.last_ms));
    out.truncate(KEEP);
    out
}

fn save() {
    let Some(path) = file() else { return };
    // what another process wrote meanwhile is kept; the file is read before the lock is taken, so a visit never waits for the disk
    let on_disk = read_file();
    let mut st = STORE.lock();
    st.save_pending = false;
    take_in(&mut st, on_disk);
    let all = st.visits.clone();
    drop(st);
    let Ok(json) = serde_json::to_vec(&all) else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // written beside and moved over, so a crash mid-write cannot leave half a file
    let tmp = path.with_extension("json.tmp");
    if let Err(e) = std::fs::write(&tmp, json).and_then(|_| std::fs::rename(&tmp, &path)) {
        log::warn!("folder history save: {e}");
    }
}

/// The remembered folders, most recently visited first.
pub fn snapshot() -> Vec<Visit> {
    loaded(&mut STORE.lock()).clone()
}

/// Reads the file, for [`listed`]. On a worker.
pub fn load() {
    let on_disk = read_file();
    let mut st = STORE.lock();
    if !st.loaded {
        take_in(&mut st, on_disk);
    }
}

/// The sidebar's recent folders: the `n` visited last that are not in `pins`. `None` before the file was read ([`load`]).
pub fn listed(n: usize, pins: &[PathBuf]) -> Option<Vec<PathBuf>> {
    let mut st = STORE.lock();
    if !st.loaded {
        return None;
    }
    st.listed = in_place(&st.listed, latest(&st.visits, n, pins));
    Some(st.listed.clone())
}

pub fn is_listed(p: &Path) -> bool {
    STORE.lock().listed.iter().any(|l| l == p)
}

/// Remembers a forgotten folder, once: forgetting the same folder again keeps only the latest
/// time, and forgetting all of them makes the earlier entries redundant. Nothing else is
/// trimmed, for the reason in [`take_in`].
fn remember_forgotten(st: &mut Store, k: String, now: i64) {
    if k.is_empty() {
        st.forgotten.retain(|(_, at)| *at > now);
    } else {
        st.forgotten.retain(|(fk, _)| *fk != k);
    }
    st.forgotten.push((k, now));
}

/// Takes a folder out of the history, or all of them.
pub fn forget(folder: Option<&Path>) {
    let k = folder.map(key).unwrap_or_default();
    let mut st = STORE.lock();
    st.visits.retain(|v| !k.is_empty() && v.key != k);
    remember_forgotten(&mut st, k, now_ms());
    drop(st);
    std::thread::spawn(save);
}

/// Those of `visits` that were moved, renamed or deleted since. Reads the disk: on a worker. A folder is only gone when that is certain:
/// one on the network is not asked for, and one on a drive that is not there now (a USB stick, a locked disk) may come back.
pub fn gone(visits: &[Visit]) -> Vec<PathBuf> {
    let missing = |p: &Path| std::fs::symlink_metadata(p).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    // (Linux mounts a disk into a folder: there the folder's own parent has to be there)
    let place = |p: &Path| if cfg!(target_os = "linux") { p.parent().map(Path::to_path_buf) } else { p.ancestors().last().map(Path::to_path_buf) };
    visits
        .iter()
        .map(|v| &v.path)
        .filter(|p| !rf_win::localized::is_network(p) && missing(p) && place(p).is_some_and(|r| r != **p && r.is_dir()))
        .cloned()
        .collect()
}

/// Takes the folders [`gone`] found out of the history.
pub fn forget_gone(folders: &[PathBuf]) {
    if folders.is_empty() {
        return;
    }
    let keys: Vec<String> = folders.iter().map(|p| key(p)).collect();
    let set: std::collections::HashSet<&str> = keys.iter().map(String::as_str).collect();
    let mut st = STORE.lock();
    st.visits.retain(|v| !set.contains(v.key.as_str()));
    let now = now_ms();
    for k in keys {
        remember_forgotten(&mut st, k, now);
    }
    drop(st);
    std::thread::spawn(save);
}

/// The `n` folders visited last: no drive, none of `pins`, and none that was only on the way to one inside it.
fn latest(visits: &[Visit], n: usize, pins: &[PathBuf]) -> Vec<PathBuf> {
    let pins: std::collections::HashSet<String> = pins.iter().map(|p| key(p)).collect();
    let mut after: Option<(&str, i64)> = None;
    visits
        .iter()
        .filter(|v| {
            let k = v.key.as_str();
            let passed = after.is_some_and(|(next, ms)| ms - v.last_ms < PASSING_MS && next != k && Path::new(next).starts_with(k));
            // ("c:", and "" for the root on Linux: those are under Drives)
            let keep = !passed && !k.is_empty() && !k.ends_with(':') && !pins.contains(k);
            after = Some((k, v.last_ms));
            keep
        })
        .take(n)
        .map(|v| v.path.clone())
        .collect()
}

/// `latest` as the sidebar shows it: a folder that is listed already keeps its row, so that rows do not move under the pointer.
/// One visited since goes first; an older one that gets the place of a removed one goes last.
fn in_place(shown: &[PathBuf], mut latest: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut rest = latest.split_off(latest.iter().position(|p| shown.contains(p)).unwrap_or(latest.len()));
    rest.sort_by_key(|p| shown.iter().position(|s| s == p).unwrap_or(usize::MAX));
    latest.append(&mut rest);
    latest
}

/// Each visit's name and path in lower case, beside the visits: made once when the palette
/// opens, so a keystroke does not lowercase up to 500 folders again ([`rank`]).
pub fn lowered(visits: &[Visit]) -> Vec<(String, String)> {
    visits.iter().map(|v| (rf_core::history::display_name(&v.path).to_lowercase(), v.path.to_string_lossy().to_lowercase())).collect()
}

/// The folders matching `q` (any case; empty: all of them), best first, each with how well its name or path matches (comparable
/// with the command palette's command scores). Among equal matches the more recent and the more visited come first.
/// `lower` is [`lowered`] of the same visits, in the same order.
pub fn rank<'a>(visits: &'a [Visit], lower: &[(String, String)], q: &str) -> Vec<(i32, &'a Visit)> {
    let q = q.trim().to_lowercase();
    let mut v: Vec<(i32, i32, usize)> = visits
        .iter()
        .zip(lower)
        .enumerate()
        .filter_map(|(i, (v, (name, path)))| {
            let matched = if q.is_empty() {
                0
            } else {
                // the folder's own name counts more than a match somewhere in its parents
                let by_name = crate::command_palette::score_lowered(name, &q).map(|s| s + 20);
                let by_path = crate::command_palette::score_lowered(path, &q);
                by_name.max(by_path)?
            };
            let recent = 10 - i.min(10) as i32;
            let often = v.count.clamp(1, 32).ilog2() as i32;
            Some((matched, matched + recent + often, i))
        })
        .collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.2.cmp(&b.2)));
    v.into_iter().map(|(m, _, i)| (m, &visits[i])).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visit(p: &str, last_ms: i64, count: u32) -> Visit {
        Visit::new(PathBuf::from(p), last_ms, count)
    }

    #[test]
    fn a_visit_goes_to_the_front_once_and_a_reload_is_not_counted() {
        let mut v = Vec::new();
        touch(&mut v, Path::new(r"C:\a"), 1);
        touch(&mut v, Path::new(r"C:\b"), 2);
        touch(&mut v, Path::new(r"c:\A\"), 3);
        assert_eq!(v.len(), 2);
        assert_eq!((v[0].path.as_path(), v[0].count), (Path::new(r"c:\A\"), 2));
        touch(&mut v, Path::new(r"C:\a"), 4);
        assert_eq!(v[0].count, 2, "the latest folder again is a reload");
        assert_eq!(v[0].last_ms, 4);
    }

    /// The last visited of the two took the other's place in the list, and leaving one out left out both.
    #[test]
    #[cfg(target_os = "linux")]
    fn folders_that_differ_in_case_are_two_on_linux() {
        let (big, small) = (Path::new("/home/ali/Work"), Path::new("/home/ali/work"));
        let mut v = Vec::new();
        touch(&mut v, big, 1);
        touch(&mut v, small, 2);
        touch(&mut v, Path::new("/home/ali/Work/"), 3);
        assert_eq!(v.iter().map(|v| v.count).collect::<Vec<_>>(), [2, 1]);
        let mut out = Vec::new();
        leave_out(&mut out, small);
        leave_out(&mut out, small);
        assert!(is_excluded(&small.join("a"), &out) && !is_excluded(big, &out));
        leave_out(&mut out, big);
        assert_eq!(out.len(), 2);
    }

    /// A folder moved to another place stayed in the list with its old path (Discord, 2026-12-30).
    #[test]
    fn a_moved_folder_is_gone_and_one_on_a_missing_drive_is_not() {
        let root = std::env::temp_dir().join(format!("rf-history-gone-{}", std::process::id()));
        std::fs::create_dir_all(root.join("a").join("Configs")).unwrap();
        let (old, new) = (root.join("a").join("Configs"), root.join("Configs"));
        let mut v: Vec<Visit> = [&old, &new, &root].iter().map(|p| Visit::new(p.to_path_buf(), 1, 1)).collect();
        assert_eq!(gone(&v), [new.clone()]);
        std::fs::rename(&old, &new).unwrap();
        assert_eq!(gone(&v), [old]);
        #[cfg(windows)]
        if let Some(free) = ('A'..='Z').rev().map(|c| PathBuf::from(format!(r"{c}:\"))).find(|d| !d.exists()) {
            v = vec![visit(&free.join("Photos").to_string_lossy(), 1, 1), visit(&free.to_string_lossy(), 1, 1)];
            assert!(gone(&v).is_empty(), "its drive is not there now");
        }
        v = vec![visit(r"\\no-such-server\share\x", 1, 1)];
        assert!(gone(&v).is_empty(), "the network is not asked");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_kept_key_is_not_written_to_the_file() {
        let json = serde_json::to_string(&[visit(r"C:\a", 5, 1)]).unwrap();
        assert!(!json.contains("key"), "{json}");
        let back: Vec<Visit> = serde_json::from_str(&json).unwrap();
        assert_eq!(back[0].key, "");
    }

    #[test]
    fn merging_keeps_the_latest_visit_and_the_larger_count() {
        let m = merge(vec![visit(r"C:\a", 5, 1), visit(r"C:\b", 1, 9)], vec![visit(r"c:\B", 7, 2), visit(r"C:\c", 3, 1)]);
        let got: Vec<_> = m.iter().map(|v| (v.path.to_string_lossy().into_owned(), v.last_ms, v.count)).collect();
        assert_eq!(got, [(r"c:\B".into(), 7, 9), (r"C:\a".into(), 5, 1), (r"C:\c".into(), 3, 1)]);
    }

    #[test]
    fn the_sidebar_lists_the_last_folders_without_those_on_the_way() {
        let v = [
            visit(r"C:\Work\App\src", 60_000, 1),
            visit(r"C:\Work\App", 59_000, 1),
            visit(r"C:\Work", 58_000, 3),
            visit(r"C:\", 57_000, 9),
            visit(r"D:\Music", 50_000, 1),
            visit(r"C:\Work\Notes", 40_000, 1),
            visit(r"C:\Work\Plans", 30_000, 1),
            visit(r"D:\Old", 1, 1),
        ];
        let of = |n, pins: &[PathBuf]| latest(&v, n, pins).iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(of(3, &[]), [r"C:\Work\App\src", r"D:\Music", r"C:\Work\Notes"]);
        assert_eq!(of(9, &[PathBuf::from(r"d:\music\")]), [r"C:\Work\App\src", r"C:\Work\Notes", r"C:\Work\Plans", r"D:\Old"]);
        // stayed in before going on to the one inside
        let v = [visit(r"C:\Work\App", 60_000, 1), visit(r"C:\Work", 50_000, 1)];
        assert_eq!(latest(&v, 5, &[]).len(), 2);
    }

    #[test]
    fn a_listed_folder_keeps_its_row() {
        let p = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(in_place(&[], p(&["a", "b"])), p(&["a", "b"]));
        assert_eq!(in_place(&p(&["a", "b", "c"]), p(&["c", "a", "b"])), p(&["a", "b", "c"]), "opened from the list");
        assert_eq!(in_place(&p(&["a", "b", "c"]), p(&["new", "c", "a"])), p(&["new", "a", "c"]));
        assert_eq!(in_place(&p(&["a", "b", "c"]), p(&["c", "a", "older"])), p(&["a", "c", "older"]), "b was removed");
    }

    #[test]
    fn a_forgotten_folder_does_not_come_back_from_the_file() {
        let disk = || vec![visit(r"C:\a", 5, 1), visit(r"C:\b", 4, 1)];
        let mut st = Store { forgotten: vec![(key(Path::new(r"C:\A")), 10)], ..Default::default() };
        take_in(&mut st, disk());
        assert_eq!(st.visits, [visit(r"C:\b", 4, 1)]);
        // visited again since: it is back
        st.visits.insert(0, visit(r"C:\a", 11, 1));
        take_in(&mut st, disk());
        assert_eq!(st.visits.len(), 2);
        let mut st = Store { forgotten: vec![(String::new(), 10)], ..Default::default() };
        take_in(&mut st, disk());
        assert!(st.visits.is_empty(), "all of them");
        // forgetting the same folder again keeps one entry, at the latest time; forgetting
        // all of them replaces the earlier entries
        let mut st = Store::default();
        remember_forgotten(&mut st, key(Path::new(r"C:\A")), 10);
        remember_forgotten(&mut st, key(Path::new(r"C:\a")), 20);
        assert_eq!(st.forgotten, [(key(Path::new(r"C:\a")), 20)]);
        remember_forgotten(&mut st, String::new(), 30);
        assert_eq!(st.forgotten, [(String::new(), 30)]);
    }

    #[test]
    fn the_name_beats_the_parents_and_recency_breaks_ties() {
        let v = [visit(r"C:\Users\me\Downloads\old", 3, 1), visit(r"D:\Downloads", 2, 1), visit(r"E:\x", 1, 1)];
        let r: Vec<_> = rank(&v, &lowered(&v), "down").into_iter().map(|(_, v)| v.path.to_string_lossy().into_owned()).collect();
        assert_eq!(r, [r"D:\Downloads", r"C:\Users\me\Downloads\old"]);
        // nothing typed: all of them, most recent first
        let all: Vec<_> = rank(&v, &lowered(&v), "").into_iter().map(|(_, v)| v.last_ms).collect();
        assert_eq!(all, [3, 2, 1]);
        assert!(rank(&v, &lowered(&v), "zzz").is_empty());
    }

    fn left_out(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_left_out_folder_covers_itself_and_what_is_below_it() {
        let of = |p: &str, e: &str| is_excluded(Path::new(p), &left_out(&[e]));
        assert!(of(r"C:\Foo", r"c:\foo"));
        assert!(of(r"c:\FOO\bar\baz", r"C:\Foo"));
        assert!(of(r"C:\Foo\", r"C:\Foo"), "a trailing separator on the folder");
        assert!(of(r"C:\Foo\bar", r"C:\Foo\"), "and on the entry");
        assert!(!of(r"C:\Foobar", r"C:\Foo"), "whole names only");
        assert!(!of(r"C:\", r"C:\Foo"));
        assert!(of(r"D:\", r"D:\"), "a drive");
        assert!(of(r"D:\a\b", r"D:\"));
        assert!(!of(r"C:\a", r"D:\"));
        assert!(of(r"\\Server\Share\x", r"\\server\share"));
        assert!(of(r"\\server\share", r"\\server\share\"));
        assert!(!of(r"\\server\share2", r"\\server\share"));
        assert!(!of(r"C:\a", ""), "an empty entry leaves nothing out");
        assert!(!is_excluded(Path::new(r"C:\a"), &[]));
    }

    #[test]
    fn a_visit_to_a_left_out_folder_is_not_recorded() {
        let mut st = Store::default();
        exclude_in(&mut st, &left_out(&[r"C:\Secret"]));
        assert!(!visit_in(&mut st, Path::new(r"c:\secret\inside"), 1));
        assert!(!visit_in(&mut st, Path::new(r"C:\Secret"), 2));
        assert!(visit_in(&mut st, Path::new(r"C:\Secrets"), 3));
        assert_eq!(st.visits, [visit(r"C:\Secrets", 3, 1)]);
    }

    #[test]
    fn leaving_a_folder_out_drops_it_from_the_list_and_from_the_file() {
        let disk = || vec![visit(r"C:\a\b", 5, 1), visit(r"C:\a", 4, 1), visit(r"C:\ab", 3, 1)];
        let mut st = Store::default();
        take_in(&mut st, disk());
        assert!(exclude_in(&mut st, &left_out(&[r"C:\A"])));
        assert_eq!(st.visits, [visit(r"C:\ab", 3, 1)]);
        // the save merges the file in before writing: what it writes is without them too
        take_in(&mut st, disk());
        assert_eq!(st.visits, [visit(r"C:\ab", 3, 1)]);
        assert!(!exclude_in(&mut st, &left_out(&[r"C:\A"])), "the same list again");
        // off the list: new visits are recorded
        assert!(exclude_in(&mut st, &[]));
        assert!(visit_in(&mut st, Path::new(r"C:\a"), 9));
        assert_eq!(st.visits[0], visit(r"C:\a", 9, 1));
    }

    #[test]
    fn a_path_with_a_password_is_not_kept() {
        let before = snapshot().len();
        record(&Location::Path(PathBuf::from("ftp://user:secret@host/share")));
        assert_eq!(snapshot().len(), before);
    }
}
