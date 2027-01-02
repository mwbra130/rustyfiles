//! Where the app menu gets its jump-list sections (Tasks, an app's own categories, Pinned, Recent or Frequent) and how an entry is run.
//!
//! THIS FILE IS THE SEAM between the menu and the jump-list reader (`rf_win::jumplists`): the menu is written against this small model
//! (a section is a title and entries, an entry is a title, an optional icon and an ACTION the menu never looks into), and [`sections`]
//! and [`run`] are the only two functions it calls. The order is the Windows taskbar's, top to bottom: Pinned, the app's own
//! categories, Recent or Frequent (whichever the app asked Windows to show), Tasks. An entry's action carries its whole target as
//! text, so running it needs no second read of the list and cannot run another entry than the one that was shown.
//!
//! Both BLOCK (the disk, the shell, COM): the menu calls them from a worker thread, and never waits for [`sections`]: the menu is open
//! with its fixed part before the sections are asked for, and they appear when they arrive.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use gpui::App;
use rf_win::dock::{DockApp, IconSource, PinnedApp};
use rf_win::jumplists::{AppKey, JumpItem, JumpTarget, Which};

use crate::t;

/// Which app's jump list: everything a reader may need to find it. Plain data, so it can go to a worker thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JumpApp {
    /// The dock's identity of the app (lower case): its AppUserModelID, else its program.
    pub key: String,
    /// The name the dock shows.
    pub name: String,
    /// The app is on the dock's pin list: its name is the pin's and stays (see [`display_name`]).
    pub pinned: bool,
    /// The AppUserModelID, when the app has one that a jump-list file is named by.
    pub aumid: Option<String>,
    /// The program, when the app has one on disk.
    pub exe: Option<PathBuf>,
}

impl JumpApp {
    pub fn of(app: &DockApp) -> JumpApp {
        let (aumid, exe) = rf_win::dock::model::jump_identity(app);
        JumpApp { key: app.key.clone(), name: app.name.clone(), pinned: app.pinned, aumid, exe }
    }
}

/// The name for the menu's bold line when the shell knows a better one than the dock's, else `None` (keep the dock's). A running app
/// nobody pinned is named by its program's file name ("WindowsTerminal"); the Start panel shows "Terminal". The order is
/// `rf_win::dock::appmenu::menu_name`'s: a pin's own name, the "All apps" name of a packaged app, the program's file description, the
/// file name. Asks the shell thread: a worker thread only, and never waited for by the menu.
pub fn display_name(app: &JumpApp) -> Option<String> {
    if app.pinned {
        return None;
    }
    let known = rf_win::dock::launch::known_names(rf_win::dock::launch::packaged_id(app.aumid.as_deref()), app.exe.as_deref());
    better_name(app, &known)
}

/// [`display_name`] over already-asked names (pure).
fn better_name(app: &JumpApp, known: &rf_win::dock::launch::KnownNames) -> Option<String> {
    rf_win::dock::appmenu::better_name(app.pinned, &app.name, known.display.as_deref(), known.description.as_deref())
}

/// What an entry does when chosen. The menu keeps it and hands it back to [`run`]; it never looks inside.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Action(pub String);

/// One line of a section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub title: String,
    /// The line's own icon, when it has one (a task's, a recent document's). `None`: the entry names nothing the icon reader can draw
    /// (a packaged app's task whose link is an execution alias or a package resource), and the menu shows the app's own icon.
    pub icon: Option<IconSource>,
    pub action: Action,
}

/// One block of the menu: its title (Tasks, Recent ...; `None` for a block with no heading) and its lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub title: Option<String>,
    pub entries: Vec<Entry>,
}

/// The jump list of an app, in the order the menu shows it. Empty when the app has none (or nothing reads them yet). Blocks: a worker
/// thread only.
pub fn sections(app: &JumpApp) -> Vec<Section> {
    let key = app_key(app);
    if key.is_empty() {
        return Vec::new();
    }
    let key = with_learned(key, IDS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(read_ids));
    let list = rf_win::jumplists::read(&key, PER_PART);
    let mut out: Vec<Section> = Vec::new();
    let mut push = |title: String, items: &[JumpItem]| {
        // (a line between groups of tasks starts a new block without a heading)
        let mut title = Some(title);
        for group in items.split(|i| matches!(i.target, JumpTarget::Separator)) {
            let entries: Vec<Entry> = group.iter().filter_map(|i| Some(Entry { title: i.title.clone(), icon: i.icon.clone(), action: encode(&i.target)? })).collect();
            if !entries.is_empty() {
                out.push(Section { title: title.take(), entries });
            }
        }
    };
    push(t!("Sabitlenenler").to_string(), &list.pinned);
    for c in &list.custom {
        push(c.name.clone(), &c.items);
    }
    let automatic = if list.which == Which::Frequent { t!("Sık kullanılanlar") } else { t!("Son kullanılanlar") };
    push(automatic.to_string(), list.automatic());
    push(t!("Görevler").to_string(), &list.tasks);
    out
}

/// The most entries of one part of a jump list (Windows shows ten recent items by default).
const PER_PART: usize = 10;

/// Between the fields of an action's text: a character no path, argument string or AppUserModelID holds.
const SEP: char = '\u{1f}';

/// The file of the ids that pinned programs gave their windows (program, lower case, to AppUserModelID).
const IDS_FILE: &str = "dock-app-ids.json";

type Ids = BTreeMap<String, String>;

/// The ids read from [`IDS_FILE`]. Worker threads only: the first one to ask waits for the disk.
static IDS: Mutex<Option<Ids>> = Mutex::new(None);

/// Keeps the id a pinned program's windows have. WHY: some programs (Steam) name their jump list by an id of their own, which only
/// their window tells. A pin made from the window keeps it (`ownpins::app_id_of`); one taken over from the taskbar, or made from
/// Start, does not know it, and its menu had no list while the program was closed (issue 9399). The pin itself is left as it is: its
/// id also decides which windows are its.
pub fn learn_ids<'a>(pins: impl Iterator<Item = &'a PinnedApp> + Clone, apps: impl Iterator<Item = &'a DockApp>, cx: &App) {
    /// What this run has passed on already: a refresh of the dock with nothing new costs no more than this look.
    static TOLD: Mutex<Option<Ids>> = Mutex::new(None);
    let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
    let told = told.get_or_insert_default();
    let new: Ids = seen_ids(pins, apps).filter(|(exe, id)| told.get(exe) != Some(id)).collect();
    if new.is_empty() {
        return;
    }
    told.extend(new.clone());
    // (a test has the user's own folder)
    if cfg!(test) {
        return;
    }
    cx.background_executor().spawn(async move { keep_ids(new) }).detach();
}

/// The program and the id of each running app whose pin does not know the id.
fn seen_ids<'a>(pins: impl Iterator<Item = &'a PinnedApp> + Clone, apps: impl Iterator<Item = &'a DockApp>) -> impl Iterator<Item = (String, String)> {
    apps.filter(|a| a.pinned && a.running()).filter_map(move |a| {
        let pin = pins.clone().find(|p| a.launch.as_ref() == Some(&p.launch) && p.aumid.is_none())?;
        let exe = pin.exe.as_deref()?.to_lowercase();
        let id = rf_win::dock::ownpins::app_id_of(&a.key, &exe)?;
        Some((exe, id))
    })
}

fn ids_path() -> Option<PathBuf> {
    crate::settings::app_dir().map(|d| d.join(IDS_FILE))
}

fn read_ids() -> Ids {
    ids_path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn keep_ids(new: Ids) {
    let mut ids = IDS.lock().unwrap_or_else(|e| e.into_inner());
    let ids = ids.get_or_insert_with(read_ids);
    if new.iter().all(|(exe, id)| ids.get(exe) == Some(id)) {
        return;
    }
    ids.extend(new);
    let Some(path) = ids_path() else { return };
    let tmp = path.with_extension("json.tmp");
    let saved = serde_json::to_vec_pretty(ids).map_err(std::io::Error::other).and_then(|b| std::fs::write(&tmp, b)).and_then(|()| std::fs::rename(&tmp, &path));
    if let Err(e) = saved {
        log::warn!("dock: the ids of the pinned programs were not saved: {e}");
    }
}

/// `key` with the id its program's windows had, when it has none itself. The program stays: its own list is the second choice.
fn with_learned(mut key: AppKey, ids: &Ids) -> AppKey {
    if key.aumid.is_none()
        && let Some(exe) = &key.exe
    {
        key.aumid = ids.get(&exe.to_string_lossy().to_lowercase()).cloned();
    }
    key
}

/// The dock's identity of the app as the reader wants it: the key is an AppUserModelID unless it is a path (or `pid:..`, which names
/// nothing a jump list could be found by); the program keeps its own spelling, which the file's name is made of.
fn app_key(app: &JumpApp) -> AppKey {
    let key = app.key.trim();
    let is_path = key.contains('\\') || key.contains('/');
    let aumid = app.aumid.clone().or_else(|| (!key.is_empty() && !is_path && !key.starts_with("pid:")).then(|| key.to_string()));
    let exe = app.exe.clone().or_else(|| is_path.then(|| PathBuf::from(key)));
    AppKey { aumid, exe }
}

/// An entry's target as text (`None` for a separator, which is no entry).
fn encode(t: &JumpTarget) -> Option<Action> {
    let path = |p: &std::path::Path| p.to_string_lossy().into_owned();
    match t {
        JumpTarget::File(p) => Some(Action(format!("file{SEP}{}", path(p)))),
        JumpTarget::Link { program, arguments, working_dir, aumid } => Some(Action(
            ["link", &path(program), arguments, &working_dir.as_deref().map(path).unwrap_or_default(), aumid.as_deref().unwrap_or_default()].join(&SEP.to_string()),
        )),
        JumpTarget::Separator => None,
    }
}

/// The target an action's text names (`None` for text this file did not write).
fn decode(a: &Action) -> Option<JumpTarget> {
    let parts: Vec<&str> = a.0.split(SEP).collect();
    let some = |s: &str| (!s.is_empty()).then(|| s.to_string());
    match parts.as_slice() {
        ["file", p] if !p.is_empty() => Some(JumpTarget::File(PathBuf::from(p))),
        ["link", program, arguments, dir, aumid] if !program.is_empty() || !aumid.is_empty() => {
            Some(JumpTarget::Link { program: PathBuf::from(program), arguments: arguments.to_string(), working_dir: some(dir).map(PathBuf::from), aumid: some(aumid) })
        }
        _ => None,
    }
}

/// Runs an entry's action (starts the task, opens the document). Blocks: a worker thread only.
pub fn run(_app: &JumpApp, action: &Action) -> anyhow::Result<()> {
    let target = decode(action).ok_or_else(|| anyhow::anyhow!("not an entry of a jump list"))?;
    rf_win::jumplists::open(&JumpItem { title: String::new(), icon: None, target })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rf_win::dock::Launch;

    fn app(key: &str, launch: Option<Launch>, icon: IconSource) -> DockApp {
        DockApp { key: key.into(), name: "x".into(), pinned: true, launch, icon, windows: vec![], active: false }
    }

    #[test]
    fn a_packaged_app_is_found_by_its_package_id_and_a_classic_one_by_its_program() {
        let p = JumpApp::of(&app("microsoft.paint_8wekyb3d8bbwe!app", Some(Launch::Packaged("Microsoft.Paint_8wekyb3d8bbwe!App".into())), IconSource::Packaged("x".into())));
        assert_eq!(p.aumid.as_deref(), Some("Microsoft.Paint_8wekyb3d8bbwe!App"));
        assert_eq!(p.exe, None);
        let c = JumpApp::of(&app(r"c:\a\code.exe", Some(Launch::Exe { path: PathBuf::from(r"C:\a\Code.exe"), args: String::new() }), IconSource::File(PathBuf::from(r"C:\a\Code.exe"))));
        assert_eq!(c.aumid, None);
        assert_eq!(c.exe, Some(PathBuf::from(r"C:\a\Code.exe")));
    }

    #[test]
    fn a_pinned_shortcut_app_still_gives_its_program_when_the_icon_names_it() {
        let a = JumpApp::of(&app("k", Some(Launch::Link(PathBuf::from(r"C:\pins\X.lnk"))), IconSource::File(PathBuf::from(r"C:\a\x.exe"))));
        assert_eq!(a.exe, Some(PathBuf::from(r"C:\a\x.exe")));
        let none = JumpApp::of(&app("k", Some(Launch::Link(PathBuf::from(r"C:\pins\X.lnk"))), IconSource::Window(5)));
        assert_eq!(none.exe, None);
    }

    #[test]
    fn an_app_with_nothing_to_go_by_has_no_jump_list_and_a_strange_action_runs_nothing() {
        let a = JumpApp { key: "pid:42".into(), name: "x".into(), pinned: false, aumid: None, exe: None };
        assert!(app_key(&a).is_empty());
        assert!(sections(&a).is_empty());
        assert!(run(&a, &Action("anything".into())).is_err());
        assert!(run(&a, &Action(String::new())).is_err());
    }

    #[test]
    fn a_closed_program_keeps_the_id_its_window_had() {
        let exe = r"C:\Steam\steam.exe";
        let launch = Launch::Exe { path: PathBuf::from(exe), args: String::new() };
        let icon = IconSource::File(PathBuf::from(exe));
        let pin = PinnedApp { name: "Steam".into(), aumid: None, exe: Some(exe.to_lowercase()), launch: launch.clone(), icon: icon.clone() };
        let seen = |pin: &PinnedApp, key: &str, windows: Vec<isize>| {
            let app = DockApp { windows, ..app(key, Some(launch.clone()), icon.clone()) };
            seen_ids([pin].into_iter(), [&app].into_iter()).collect::<Ids>()
        };
        let ids = seen(&pin, "valve.steam.client", vec![7]);
        assert_eq!(ids.get(r"c:\steam\steam.exe").map(String::as_str), Some("valve.steam.client"));
        assert!(seen(&pin, "valve.steam.client", vec![]).is_empty(), "no window told it");
        assert!(seen(&pin, r"c:\steam\steam.exe", vec![7]).is_empty(), "a window without an id of its own");
        assert!(seen(&PinnedApp { aumid: Some("valve.steam.client".into()), ..pin.clone() }, "valve.steam.client", vec![7]).is_empty(), "the pin knows it");
        // closed: the key is the program, and the list is looked for under the id first
        let closed = JumpApp::of(&app(r"c:\steam\steam.exe", Some(launch.clone()), icon.clone()));
        let key = with_learned(app_key(&closed), &ids);
        assert_eq!((key.aumid.as_deref(), key.exe), (Some("valve.steam.client"), Some(PathBuf::from(exe))));
        assert_eq!(with_learned(app_key(&closed), &Ids::new()).aumid, None);
    }

    #[test]
    fn the_dock_s_key_becomes_the_reader_s_identity() {
        // an explicit AppUserModelID is the key itself
        let k = app_key(&JumpApp { key: "microsoft.visualstudiocode".into(), name: "x".into(), pinned: false, aumid: None, exe: Some(PathBuf::from(r"C:\a\Code.exe")) });
        assert_eq!((k.aumid.as_deref(), k.exe), (Some("microsoft.visualstudiocode"), Some(PathBuf::from(r"C:\a\Code.exe"))));
        // a path key is the program; the program's own spelling wins when it is known
        let k = app_key(&JumpApp { key: r"c:\a\code.exe".into(), name: "x".into(), pinned: false, aumid: None, exe: Some(PathBuf::from(r"C:\a\Code.exe")) });
        assert_eq!((k.aumid, k.exe), (None, Some(PathBuf::from(r"C:\a\Code.exe"))));
        let k = app_key(&JumpApp { key: r"c:\a\code.exe".into(), name: "x".into(), pinned: false, aumid: None, exe: None });
        assert_eq!(k.exe, Some(PathBuf::from(r"c:\a\code.exe")));
        // a packaged app's id as the launcher has it
        let k = app_key(&JumpApp { key: "microsoft.paint_8wekyb3d8bbwe!app".into(), name: "x".into(), pinned: false, aumid: Some("Microsoft.Paint_8wekyb3d8bbwe!App".into()), exe: None });
        assert_eq!(k.aumid.as_deref(), Some("Microsoft.Paint_8wekyb3d8bbwe!App"));
    }

    fn named(name: &str, pinned: bool) -> JumpApp {
        JumpApp { key: "k".into(), name: name.into(), pinned, aumid: None, exe: None }
    }

    #[test]
    fn a_running_app_nobody_pinned_gets_the_name_the_shell_shows_and_a_pinned_one_keeps_its_own() {
        use rf_win::dock::launch::KnownNames;
        let known = KnownNames { display: Some("Terminal".into()), description: Some("Windows Terminal".into()) };
        assert_eq!(better_name(&named("WindowsTerminal", false), &known).as_deref(), Some("Terminal"));
        assert_eq!(better_name(&named("WindowsTerminal", true), &known), None, "a pin's name stays");
        // nothing better known, or the same: the dock's name stays
        assert_eq!(better_name(&named("Code", false), &KnownNames::default()), None);
        assert_eq!(better_name(&named("Terminal", false), &known), None, "already the name: nothing to change");
        let described = KnownNames { display: None, description: Some("Visual Studio Code".into()) };
        assert_eq!(better_name(&named("Code", false), &described).as_deref(), Some("Visual Studio Code"));
    }

    #[test]
    fn a_pinned_app_is_not_even_asked() {
        // (no shell call: the answer is known from the pin alone)
        assert_eq!(display_name(&named("Chrome", true)), None);
    }

    #[test]
    fn the_app_of_a_dock_item_carries_whether_it_is_pinned() {
        let mut a = app("k", None, IconSource::Window(1));
        assert!(JumpApp::of(&a).pinned);
        a.pinned = false;
        assert!(!JumpApp::of(&a).pinned);
    }

    #[test]
    fn an_action_carries_its_whole_target_and_comes_back_the_same() {
        let targets = [
            JumpTarget::File(PathBuf::from(r"C:\Belgeler\rapor 2026.docx")),
            JumpTarget::Link { program: PathBuf::from(r"C:\a\app.exe"), arguments: "--new-window \"a b\"".into(), working_dir: Some(PathBuf::from(r"C:\a")), aumid: None },
            JumpTarget::Link { program: PathBuf::from(r"C:\a\app.exe"), arguments: String::new(), working_dir: None, aumid: None },
            JumpTarget::Link { program: PathBuf::new(), arguments: "x".into(), working_dir: None, aumid: Some("Pkg_1!App".into()) },
        ];
        for t in targets {
            let a = encode(&t).unwrap();
            assert_eq!(decode(&a), Some(t));
        }
        assert_eq!(encode(&JumpTarget::Separator), None);
        // text this file did not write names nothing: no program and no id, a missing field, another word
        let sep = SEP.to_string();
        assert_eq!(decode(&Action(["link", "", "args", "", ""].join(&sep))), None);
        assert_eq!(decode(&Action(["link", "a.exe"].join(&sep))), None);
        assert_eq!(decode(&Action(["file", ""].join(&sep))), None);
        assert_eq!(decode(&Action(["run", "a.exe"].join(&sep))), None);
    }
}
