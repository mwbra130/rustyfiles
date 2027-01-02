//! The apps used last, for the middle island's "recent apps" (Settings › Dock, off by default): the apps that ran lately and are
//! neither pinned nor running now stand after the running ones, behind a line of their own, the newest first, as the macOS Dock
//! keeps them. Pure, with a small file beside the pin file ([`FILE`]): which apps were seen running and when each was last in front.
//!
//! WHAT IS KEPT. Only apps that can be started again ([`ownpins::pin_from_app`]), at most [`KEPT`] of them, and only while the
//! switch is on (the caller notes nothing when it is off). The file names programs the user ran, so it stays on this PC, beside
//! the settings, and is never part of an export.
//!
//! WHAT IS SHOWN. At most [`SHOWN`] of them, and never an app the island shows already: a pinned app is in its own place, a running
//! one in the running apps, on whichever monitor's dock it runs (`elsewhere` in [`idle`]).

use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::model::{DockApp, DockItem};
use super::ownpins::{self, LaunchRec, OwnPin};

/// The file's name, beside the dock's pin file.
pub const FILE: &str = "dock-recents.json";
/// How many apps are remembered (more than are shown: the newest ones may all be pinned or running).
pub const KEPT: usize = 12;
/// How many the island shows (the macOS Dock shows three).
pub const SHOWN: usize = 3;

/// An app that was seen running.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recent {
    /// The dock's key of the app (`DockApp::key`).
    pub key: String,
    /// How to start it again and its picture, as a pin keeps them.
    pub app: OwnPin,
    /// When it was last in front (Unix ms); when it was first seen, for an app that never was.
    pub used_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct RecentFile {
    #[serde(default)]
    apps: Vec<Recent>,
}

/// What [`note`] changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Noted {
    /// Nothing the file would show differently (at most a newer time of the app that is first already).
    Nothing,
    /// The same apps in another order: worth writing, but not at every change of the window in front.
    Order,
    /// An app came in (or one fell off the end): written at once.
    Apps,
}

/// Whether a name or an identity names a Windows shell surface that is never a recent app. The lock screen carries
/// `LockApp` in its program and its package: locking the PC runs it in front, so without this it is noted like an app
/// the user chose and stands in the recent apps after unlocking (issue 4161). Windows Search carries `SearchHost`
/// the same way: opening Search runs it in front and it then stood in the recent apps (issue 5111). Neither is an
/// app the user chose and neither can be started from the island either.
fn is_never_recent(text: &str) -> bool {
    let text = text.to_lowercase();
    text.contains("lockapp") || text.contains("searchhost") || text.contains("searchapp.exe") || is_installer_label(&text)
}

/// Whether a program's file name (not its parent folder) or display name is an installer or uninstaller (issue 6561).
fn is_installer_label(text: &str) -> bool {
    let file = text.rsplit(['\\', '/']).next().unwrap_or(text);
    let stem = file.strip_suffix(".exe").or_else(|| file.strip_suffix(".lnk")).unwrap_or(file);
    if stem == "msiexec" || stem == "uninst" || stem == "setup" || stem == "install" || stem == "installer" || stem == "uninstall" || stem == "uninstaller" {
        return true;
    }
    // an NSIS uninstaller runs as a copy of itself in the temporary folder, "Un_A.exe" or "Un.exe" (issue 9315)
    if file.ends_with(".exe") && (stem == "un" || stem.strip_prefix("un_").is_some_and(|rest| rest.len() == 1)) {
        return true;
    }
    if let Some(rest) = stem.strip_prefix("unins") {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return true;
        }
    }
    stem.split(|c: char| !c.is_ascii_alphanumeric()).any(|word| matches!(word, "setup" | "installer" | "uninstall" | "uninstaller" | "uninst"))
}

/// Whether the dock app is such a shell surface, by its key or its name or what it starts.
fn app_is_never_recent(app: &DockApp) -> bool {
    is_never_recent(&app.key)
        || is_never_recent(&app.name)
        || app.launch.as_ref().is_some_and(|launch| match launch {
            super::model::Launch::Exe { path, .. } | super::model::Launch::Link(path) => is_never_recent(&path.to_string_lossy()),
            super::model::Launch::Packaged(id) => is_never_recent(id),
        })
}

/// Whether a remembered app is such a shell surface, by its key or the name and identities its pin keeps.
fn recent_is_never_recent(recent: &Recent) -> bool {
    is_never_recent(&recent.key)
        || is_never_recent(&recent.app.name)
        || recent.app.aumid.as_deref().is_some_and(is_never_recent)
        || recent.app.exe.as_deref().is_some_and(is_never_recent)
        || match &recent.app.launch {
            LaunchRec::Exe { path, .. } | LaunchRec::Link { path } => is_never_recent(&path.to_string_lossy()),
            LaunchRec::Packaged { id } => is_never_recent(id),
        }
}

/// Takes the running apps of `items` into `list`: a new one comes in with `now_ms`, the one in front gets `now_ms`. The list stays
/// newest first and at most [`KEPT`] long. An app that cannot be started again is not kept.
pub fn note(list: &mut Vec<Recent>, items: &[DockItem], now_ms: u64) -> Noted {
    let before: Vec<String> = list.iter().map(|r| r.key.clone()).collect();
    // a shell surface entry saved before this rule is dropped rather than kept standing
    list.retain(|r| !recent_is_never_recent(r));
    one_of_each(list);
    for item in items {
        let DockItem::App(app) = item else { continue };
        if !app.running() || app_is_never_recent(app) {
            continue;
        }
        let known = list.iter().position(|r| r.key == app.key).or_else(|| list.iter().position(|r| starts_same(app, r)));
        match known.map(|at| &mut list[at]) {
            Some(known) => {
                if app.active {
                    known.used_ms = now_ms;
                }
            }
            None => {
                if let Some(pin) = ownpins::pin_from_app(app) {
                    list.push(Recent { key: app.key.clone(), app: pin, used_ms: now_ms });
                }
            }
        }
    }
    // (a stable sort: apps of the same moment keep the order they came in)
    list.sort_by(|a, b| b.used_ms.cmp(&a.used_ms));
    list.truncate(KEPT);
    let after: Vec<&str> = list.iter().map(|r| r.key.as_str()).collect();
    if before.iter().map(String::as_str).eq(after.iter().copied()) {
        return Noted::Nothing;
    }
    let mut a: Vec<&str> = before.iter().map(String::as_str).collect();
    let mut b = after;
    a.sort_unstable();
    b.sort_unstable();
    if a == b { Noted::Order } else { Noted::Apps }
}

/// Whether a click on the two starts the same thing: the same program with the same arguments, the same shortcut or package.
fn starts_same(a: &DockApp, r: &Recent) -> bool {
    a.launch.as_ref().is_some_and(|l| *l == r.app.to_pinned().launch)
}

/// Keeps the newest of the entries that start the same thing (`list` is newest first). WHY (issue 9315): one app can come under two
/// keys, its program and its AppUserModelID, and stood in the island twice. Not by the program alone: a browser and the sites
/// installed from it share that and are different apps.
fn one_of_each(list: &mut Vec<Recent>) {
    let mut kept: Vec<LaunchRec> = Vec::with_capacity(list.len());
    list.retain(|r| {
        let new = !kept.contains(&r.app.launch);
        if new {
            kept.push(r.app.launch.clone());
        }
        new
    });
}

/// Whether the island's app `a` is the remembered app `r`: by the dock's key, by the AppUserModelID or the program a pin is known
/// by, or by what the two start.
fn same_app(a: &DockApp, r: &Recent) -> bool {
    a.key == r.key
        || r.app.aumid.as_deref() == Some(a.key.as_str())
        || r.app.exe.as_deref() == Some(a.key.as_str())
        || starts_same(a, r)
}

/// The recent apps to show beside `items`: the newest first, at most `limit`, without those the island shows already (pinned or
/// running) and without those running on another monitor's dock (`elsewhere`: their keys).
pub fn idle(list: &[Recent], items: &[DockItem], elsewhere: &[String], limit: usize) -> Vec<DockApp> {
    let shown: Vec<&DockApp> = items.iter().filter_map(|i| if let DockItem::App(a) = i { Some(a) } else { None }).collect();
    list.iter()
        .filter(|r| !recent_is_never_recent(r) && !elsewhere.contains(&r.key) && !shown.iter().any(|a| same_app(a, r)))
        .take(limit)
        .map(|r| {
            let pin = r.app.to_pinned();
            DockApp { key: r.key.clone(), name: pin.name, pinned: false, launch: Some(pin.launch), icon: pin.icon, windows: Vec::new(), active: false }
        })
        .collect()
}

/// `items` with the `recent` apps after the last app, behind a line of their own; the places and the line before them stay last.
pub fn place(mut items: Vec<DockItem>, recent: Vec<DockApp>) -> Vec<DockItem> {
    if recent.is_empty() {
        return items;
    }
    let places_at = items.iter().position(|i| matches!(i, DockItem::Place(_))).unwrap_or(items.len());
    let lined = places_at > 0 && matches!(items[places_at - 1], DockItem::Separator);
    let at = if lined { places_at - 1 } else { places_at };
    let mut add = Vec::with_capacity(recent.len() + 2);
    if at > 0 && !matches!(items[at - 1], DockItem::Separator) {
        add.push(DockItem::Separator);
    }
    add.extend(recent.into_iter().map(DockItem::App));
    // (places with no line before them: there was no app to part them from, and now there is)
    if !lined && places_at < items.len() {
        add.push(DockItem::Separator);
    }
    items.splice(at..at, add);
    items
}

/// The remembered apps of the file, newest first. A file that is not there or cannot be read is an empty list; an app whose
/// program or shortcut is gone (`exists`) is left out, so the island never offers something that cannot start.
pub fn load(path: &Path, exists: impl Fn(&Path) -> bool) -> Vec<Recent> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    let file: RecentFile = serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap_or_default();
    let mut apps: Vec<Recent> = file
        .apps
        .into_iter()
        .filter(|r| !recent_is_never_recent(r))
        .filter(|r| match &r.app.launch {
            LaunchRec::Exe { path, .. } | LaunchRec::Link { path } => exists(path),
            LaunchRec::Packaged { .. } => true,
        })
        .collect();
    apps.sort_by(|a, b| b.used_ms.cmp(&a.used_ms));
    one_of_each(&mut apps);
    apps.truncate(KEPT);
    apps
}

/// The keys of the remembered apps that were uninstalled since they were noted: the program, or the shortcut that starts it, is no
/// longer on its drive. One on a drive that is away, or on the network, is kept. Blocks (disk): a worker thread.
///
/// WHY (issue 9315): only [`load`] looked, so an app uninstalled while the dock ran stood there until the next start.
pub fn gone(list: &[Recent]) -> Vec<String> {
    list.iter()
        .filter(|r| match &r.app.launch {
            LaunchRec::Exe { path, .. } => crate::apps::program_is_gone(Some(path)),
            // (its folder is asked too: a folder that is not there either may be a drive that is away)
            LaunchRec::Link { path } => matches!(path.try_exists(), Ok(false)) && path.parent().is_some_and(Path::exists),
            LaunchRec::Packaged { .. } => false,
        })
        .map(|r| r.key.clone())
        .collect()
}

/// Writes the list whole to a temporary file next to `path` and renames it over the old one, so a crash in the middle leaves the
/// old list.
pub fn save(path: &Path, list: &[Recent]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string_pretty(&RecentFile { apps: list.to_vec() }).map_err(std::io::Error::other)?;
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dock::model::{IconSource, Launch, Place};
    use std::path::PathBuf;

    fn app(name: &str, pinned: bool, windows: &[isize], active: bool) -> DockItem {
        let path = PathBuf::from(format!(r"c:\apps\{name}.exe"));
        DockItem::App(DockApp {
            key: path.to_string_lossy().to_lowercase(),
            name: name.into(),
            pinned,
            launch: Some(Launch::Exe { path: path.clone(), args: String::new() }),
            icon: IconSource::File(path),
            windows: windows.to_vec(),
            active,
        })
    }

    fn names(items: &[DockItem]) -> Vec<String> {
        items
            .iter()
            .map(|i| match i {
                DockItem::App(a) => a.name.clone(),
                DockItem::Separator => "|".into(),
                DockItem::Place(_) => "place".into(),
            })
            .collect()
    }

    fn keys(list: &[Recent]) -> Vec<&str> {
        list.iter().map(|r| r.app.name.as_str()).collect()
    }

    #[test]
    fn running_apps_are_noted_and_the_one_in_front_is_the_newest() {
        let mut list = Vec::new();
        // two apps come in at the same moment: both new
        assert_eq!(note(&mut list, &[app("a", false, &[1], false), app("b", true, &[2], false)], 100), Noted::Apps);
        assert_eq!(keys(&list), ["a", "b"]);
        // nothing new, nothing in front: nothing to write
        assert_eq!(note(&mut list, &[app("a", false, &[1], false), app("b", true, &[2], false)], 200), Noted::Nothing);
        // b comes to the front: the order changes, the apps do not
        assert_eq!(note(&mut list, &[app("a", false, &[1], false), app("b", true, &[2], true)], 300), Noted::Order);
        assert_eq!(keys(&list), ["b", "a"]);
        // b stays in front: only its time is newer
        assert_eq!(note(&mut list, &[app("b", true, &[2], true)], 400), Noted::Nothing);
        assert_eq!(list[0].used_ms, 400);
        // an app that is not running is not noted, and one that cannot be started again is not kept
        let mut dead = app("ghost", false, &[9], true);
        if let DockItem::App(a) = &mut dead {
            a.launch = None;
        }
        assert_eq!(note(&mut list, &[app("idle", true, &[], false), dead, DockItem::Separator, DockItem::Place(Place::RecycleBin)], 500), Noted::Nothing);
        assert_eq!(keys(&list), ["b", "a"]);
    }

    #[test]
    fn the_lock_screen_is_never_a_recent_app() {
        let mut list = Vec::new();
        // locking the PC puts LockApp in front: it is not noted and the app beside it still is
        assert_eq!(note(&mut list, &[app("LockApp", false, &[1], true), app("a", false, &[2], true)], 100), Noted::Apps);
        assert_eq!(keys(&list), ["a"]);
        assert_eq!(idle(&list, &[], &[], SHOWN).iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["a"]);
        // an entry saved before this rule leaves on the next note and on load
        let mut saved = list[0].clone();
        saved.key = "microsoft.lockapp_cw5n1h2txyewy!lockapp".into();
        saved.app.name = "LockApp".into();
        saved.used_ms = 200;
        list.push(saved);
        assert!(idle(&list, &[], &[], SHOWN).iter().all(|a| a.name != "LockApp"), "never shown");
        let dir = std::env::temp_dir().join(format!("rf-recents-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(FILE);
        save(&path, &list).unwrap();
        assert_eq!(keys(&load(&path, |_| true)), ["a"], "dropped on load");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(note(&mut list, &[], 300), Noted::Apps);
        assert_eq!(keys(&list), ["a"], "dropped on note");
    }

    #[test]
    fn windows_search_is_never_a_recent_app() {
        let mut list = Vec::new();
        // opening Search puts SearchHost in front: it is not noted and the app beside it still is (issue 5111)
        assert_eq!(note(&mut list, &[app("SearchHost", false, &[1], true), app("a", false, &[2], true)], 100), Noted::Apps);
        assert_eq!(keys(&list), ["a"]);
        assert_eq!(idle(&list, &[], &[], SHOWN).iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["a"]);
        // an entry saved before this rule leaves on the next note and on load: its name is Search and only
        // the program it starts carries SearchHost
        let mut saved = list[0].clone();
        saved.key = r"c:\windows\systemapps\microsoftwindows.client.cbs_cw5n1h2txyewy\searchhost.exe".into();
        saved.app.name = "Search".into();
        saved.used_ms = 200;
        list.push(saved);
        assert!(idle(&list, &[], &[], SHOWN).iter().all(|a| a.name != "Search"), "never shown");
        let dir = std::env::temp_dir().join(format!("rf-recents-search-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(FILE);
        save(&path, &list).unwrap();
        assert_eq!(keys(&load(&path, |_| true)), ["a"], "dropped on load");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(note(&mut list, &[], 300), Noted::Apps);
        assert_eq!(keys(&list), ["a"], "dropped on note");
    }

    #[test]
    fn installers_and_uninstallers_are_never_recent_apps() {
        let mut list = Vec::new();
        let items = [
            app("msiexec", false, &[1], true),
            app("unins000", false, &[2], true),
            app("setup", false, &[3], true),
            app("foo-setup", false, &[4], true),
            app("App Installer", false, &[5], true),
            app("Uninstall Foo", false, &[6], true),
            app("firefox", false, &[7], true),
        ];
        assert_eq!(note(&mut list, &items, 100), Noted::Apps);
        assert_eq!(keys(&list), ["firefox"]);
        // A normal app inside a folder named "setup" is still kept.
        assert!(!is_never_recent(r"c:\users\setup\apps\editor.exe"));
        assert!(is_never_recent(r"c:\program files\foo\unins000.exe"));
    }

    #[test]
    fn an_uninstallers_copy_in_the_temporary_folder_is_never_a_recent_app() {
        assert!(is_never_recent(r"c:\users\me\appdata\local\temp\~nsu.tmp\un_a.exe"));
        assert!(is_never_recent(r"C:\Users\me\AppData\Local\Temp\~nsuA.tmp\Un.exe"));
        assert!(!is_never_recent(r"c:\apps\unity.exe"));
        assert!(!is_never_recent(r"c:\apps\un_real.exe"));
        assert!(!is_never_recent("Un"), "a name alone does not tell");
    }

    #[test]
    fn an_app_known_by_two_keys_is_one_recent_app() {
        let chrome = |key: &str, args: &str| {
            let mut item = app("chrome", false, &[1], true);
            if let DockItem::App(a) = &mut item {
                a.key = key.into();
                a.launch = Some(Launch::Exe { path: PathBuf::from(r"c:\apps\chrome.exe"), args: args.into() });
            }
            item
        };
        let mut list = Vec::new();
        note(&mut list, &[chrome(r"c:\apps\chrome.exe", ""), chrome("chrome", "")], 100);
        assert_eq!(list.len(), 1);
        // a site installed from the browser is an app of its own
        note(&mut list, &[chrome("chrome._crx_abc", "--app-id=abc")], 200);
        assert_eq!(list.len(), 2);
        // two entries of one app from before this rule: the newest stays
        let mut twice = list[1].clone();
        twice.key = "chrome".into();
        list.push(twice);
        assert_eq!(note(&mut list, &[], 300), Noted::Apps);
        assert_eq!(list.len(), 2);
    }

    #[test]
    fn an_app_uninstalled_while_the_dock_runs_is_told() {
        let dir = std::env::temp_dir().join(format!("rf-recents-gone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("here.exe"), b"x").unwrap();
        let mut list = Vec::new();
        note(&mut list, &[app("a", false, &[1], false), app("b", false, &[2], false), app("c", false, &[3], false), app("d", false, &[4], false)], 100);
        let exe = |path: PathBuf| LaunchRec::Exe { path, args: String::new() };
        list[0].app.launch = exe(dir.join("here.exe"));
        list[1].app.launch = exe(dir.join("gone.exe"));
        list[2].app.launch = LaunchRec::Link { path: dir.join("gone.lnk") };
        list[3].app.launch = LaunchRec::Link { path: dir.join("no folder").join("gone.lnk") };
        assert_eq!(gone(&list), [list[1].key.clone(), list[2].key.clone()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_the_newest_are_kept() {
        let mut list = Vec::new();
        for n in 0..(KEPT as u64 + 3) {
            note(&mut list, &[app(&format!("app{n}"), false, &[1], true)], 1000 + n);
        }
        assert_eq!(list.len(), KEPT);
        assert_eq!(list[0].app.name, format!("app{}", KEPT + 2), "the newest first");
        assert!(!list.iter().any(|r| r.app.name == "app0"), "the oldest fell off");
    }

    #[test]
    fn recent_apps_are_those_the_island_does_not_show_already() {
        let mut list = Vec::new();
        for (n, name) in ["old", "pinned", "running", "other-monitor", "newest"].iter().enumerate() {
            note(&mut list, &[app(name, false, &[1], true)], 100 + n as u64);
        }
        let items = [app("pinned", true, &[], false), app("running", false, &[5], false)];
        let elsewhere = [r"c:\apps\other-monitor.exe".to_string()];
        let got: Vec<String> = idle(&list, &items, &elsewhere, SHOWN).into_iter().map(|a| a.name).collect();
        assert_eq!(got, ["newest", "old"]);
        // what comes out is an app that is not pinned and has no window: a click starts it
        let first = &idle(&list, &items, &elsewhere, SHOWN)[0];
        assert!(!first.pinned && !first.running() && first.launch.is_some());
        // the limit holds
        assert_eq!(idle(&list, &[], &[], 2).len(), 2);
    }

    #[test]
    fn a_pin_known_by_its_program_or_what_it_starts_is_not_shown_twice() {
        let mut list = Vec::new();
        note(&mut list, &[app("chrome", false, &[1], true)], 100);
        // the pin's key is the program the shortcut starts (lower case), as `merge` gives an idle pin
        let mut by_exe = app("Google Chrome", true, &[], false);
        if let DockItem::App(a) = &mut by_exe {
            a.key = r"c:\apps\chrome.exe".into();
            a.launch = Some(Launch::Link(PathBuf::from(r"c:\pins\Google Chrome.lnk")));
        }
        assert!(idle(&list, &[by_exe], &[], SHOWN).is_empty());
        // another key, but it starts the same program
        let mut by_launch = app("chrome", true, &[], false);
        if let DockItem::App(a) = &mut by_launch {
            a.key = "some.app.id".into();
        }
        assert!(idle(&list, &[by_launch], &[], SHOWN).is_empty());
    }

    #[test]
    fn the_recent_apps_stand_after_the_apps_and_before_the_places() {
        let recent = |names: &[&str]| -> Vec<DockApp> {
            names.iter().filter_map(|n| if let DockItem::App(a) = app(n, false, &[], false) { Some(a) } else { None }).collect()
        };
        let bin = DockItem::Place(Place::RecycleBin);
        // apps, the line, places: a line of their own before them, the places' line after
        let items = vec![app("p", true, &[], false), app("r", false, &[1], false), DockItem::Separator, bin.clone()];
        assert_eq!(names(&place(items.clone(), recent(&["x", "y"]))), ["p", "r", "|", "x", "y", "|", "place"]);
        // nothing recent: untouched
        assert_eq!(place(items.clone(), Vec::new()), items);
        // no places at all: after the apps
        assert_eq!(names(&place(vec![app("p", true, &[], false)], recent(&["x"]))), ["p", "|", "x"]);
        // no apps (the places stand without a line): the recent apps first, then a line
        assert_eq!(names(&place(vec![bin.clone()], recent(&["x"]))), ["x", "|", "place"]);
        // an empty island
        assert_eq!(names(&place(Vec::new(), recent(&["x"]))), ["x"]);
    }

    #[test]
    fn the_file_comes_back_as_it_was_written_without_the_programs_that_are_gone() {
        let dir = std::env::temp_dir().join(format!("rf-recents-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(FILE);
        let mut list = Vec::new();
        note(&mut list, &[app("kept", false, &[1], true)], 100);
        note(&mut list, &[app("gone", false, &[1], true)], 200);
        save(&path, &list).unwrap();
        assert_eq!(load(&path, |_| true), list);
        let left = load(&path, |p| !p.to_string_lossy().contains("gone"));
        assert_eq!(keys(&left), ["kept"]);
        // no file, or a file that is not ours: an empty list
        assert!(load(&dir.join("none.json"), |_| true).is_empty());
        std::fs::write(&path, "not json").unwrap();
        assert!(load(&path, |_| true).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
