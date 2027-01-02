use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::model::IconSource;

const REFRESH_AFTER: Duration = Duration::from_secs(20);
const SEARCH_DEPTH: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkIcon {
    pub file: PathBuf,
    pub index: i32,
}

/// One Start menu shortcut, as the icon index keeps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartMenuShortcut {
    /// The program the shortcut starts.
    pub target: PathBuf,
    /// The shortcut's file name without `.lnk`.
    pub name: String,
    /// The icon the shortcut was given, when it is one of its own (not the program's first icon).
    pub icon: Option<LinkIcon>,
    /// The shortcut starts the program to open something (a site, a document) instead of the program itself.
    pub has_arguments: bool,
}

/// Override for rustyfiles' own app icon from `Settings::app_icon`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum OwnAppIcon {
    /// No explicit override synced yet (fall through to the Start Menu shortcut index).
    #[default]
    Unset,
    /// `Settings::app_icon` was cleared back to Default: return `None` for `rustyfiles.exe`
    /// immediately rather than reading a stale `rustyfiles.lnk` while it is being rewritten.
    Default,
    /// `Settings::app_icon` names a custom icon file (`.ico` / `.exe` / `.dll`).
    Custom(LinkIcon),
}

#[derive(Default)]
struct Index {
    shortcuts: Vec<StartMenuShortcut>,
    /// The shortcuts whose AppUserModelID is a plain UUID (a site of a Firefox-based browser), each with that id in lower case and
    /// its own path.
    by_id: Vec<(String, PathBuf, StartMenuShortcut)>,
    /// The ids looked for and not found: each was worth one rebuild.
    missed: Vec<String>,
    built_at: Option<Instant>,
    building: bool,
    own_app_icon: OwnAppIcon,
}

fn index() -> &'static Mutex<Index> {
    static INDEX: OnceLock<Mutex<Index>> = OnceLock::new();
    INDEX.get_or_init(Mutex::default)
}

pub fn program_key(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

pub fn custom_icon_of(target: &Path, icon_file: &str, icon_index: i32, exists: impl Fn(&Path) -> bool) -> Option<LinkIcon> {
    let icon_file = icon_file.trim().trim_matches('"');
    if icon_file.is_empty() || target.as_os_str().is_empty() {
        return None;
    }
    let file = PathBuf::from(icon_file);
    if program_key(&file) == program_key(target) && icon_index == 0 {
        return None;
    }
    exists(&file).then_some(LinkIcon { file, index: icon_index })
}

pub fn icon_source(icon: &LinkIcon) -> IconSource {
    let is_ico = icon.file.extension().is_some_and(|e| e.eq_ignore_ascii_case("ico"));
    if is_ico { IconSource::File(icon.file.clone()) } else { IconSource::Resource { file: icon.file.clone(), index: icon.index } }
}

/// Whether `program` names rustyfiles' own executable.
pub fn is_own_program(program: &Path) -> bool {
    program.file_name().is_some_and(|n| n.eq_ignore_ascii_case("rustyfiles.exe"))
}

fn own_app_icon_of(wanted: Option<&str>, force_default: bool, exists: impl Fn(&Path) -> bool) -> OwnAppIcon {
    match wanted.map(str::trim).filter(|w| !w.is_empty()) {
        Some(w) => {
            let file = PathBuf::from(w);
            if exists(&file) {
                OwnAppIcon::Custom(LinkIcon { file, index: 0 })
            } else if force_default {
                OwnAppIcon::Default
            } else {
                OwnAppIcon::Unset
            }
        }
        None if force_default => OwnAppIcon::Default,
        None => OwnAppIcon::Unset,
    }
}

/// Syncs rustyfiles' own `Settings::app_icon` choice into the Dock/switcher icon resolver so icon changes take effect
/// immediately without waiting for `rustyfiles.lnk` to be rewritten or for the 20 s Start menu cache to expire (issue #4891).
/// Pass `force_default = false` on startup (leaving a manually edited shortcut intact when `wanted` is `None`) and
/// `force_default = true` when `Settings::app_icon` changes at runtime. Calls `Path::is_file()`, so call off the UI thread.
pub fn set_own_app_icon(wanted: Option<&str>, force_default: bool) {
    let next = own_app_icon_of(wanted, force_default, |p| !crate::folder_custom::icon_on_another_computer(p, None) && p.is_file());
    if let Ok(mut ix) = index().lock() {
        ix.own_app_icon = next;
    }
}

/// Current override for rustyfiles' own executable: `None` when unset (fall back to Start menu), `Some(None)` when
/// explicitly reset to default, or `Some(Some(src))` when a custom icon file is configured.
pub fn own_app_icon_override() -> Option<Option<IconSource>> {
    let ix = index().lock().ok()?;
    match &ix.own_app_icon {
        OwnAppIcon::Unset => None,
        OwnAppIcon::Default => Some(None),
        OwnAppIcon::Custom(icon) => Some(Some(icon_source(icon))),
    }
}

/// Rebuilds the Start menu shortcut icon index immediately on the caller's thread (call off the UI thread).
pub fn refresh_now() {
    rebuild();
}

pub fn start_menu_icon(program: &Path) -> Option<IconSource> {
    let key = program_key(program);
    if !key.ends_with(".exe") {
        return None;
    }
    let mut ix = index().lock().ok()?;
    if is_own_program(program) {
        match &ix.own_app_icon {
            OwnAppIcon::Custom(icon) => return Some(icon_source(icon)),
            OwnAppIcon::Default => return None,
            OwnAppIcon::Unset => {}
        }
    }
    let stale = ix.built_at.is_none_or(|t| t.elapsed() >= REFRESH_AFTER);
    if stale && !ix.building {
        ix.building = true;
        let spawned = std::thread::Builder::new().name("dock-link-icons".into()).spawn(rebuild);
        if spawned.is_err() {
            ix.building = false;
        }
    }
    own_icon(&ix.shortcuts, program).map(|icon| icon_source(&icon))
}

/// The Start menu shortcut that carries the AppUserModelID `id` (a plain UUID, lower case) and its path, out of the index: nothing
/// is read here. An id the index does not have is looked for once more, by a rebuild on its own thread (a site made a moment ago).
pub fn shortcut_by_id(id: &str) -> Option<(PathBuf, StartMenuShortcut)> {
    let mut ix = index().lock().ok()?;
    let ix = &mut *ix;
    let found = ix.by_id.iter().find(|(known, _, _)| known == id).map(|(_, link, shortcut)| (link.clone(), shortcut.clone()));
    if found.is_none() && looks_again(&mut ix.missed, ix.building, id) {
        ix.building = std::thread::Builder::new().name("dock-link-icons".into()).spawn(rebuild).is_ok();
    }
    found
}

/// Whether an id the index does not have is worth a rebuild now: not while one runs, and once for each id, since a window with such
/// an id and no shortcut stays open for hours. Pure.
fn looks_again(missed: &mut Vec<String>, building: bool, id: &str) -> bool {
    let first = !building && !missed.iter().any(|m| m == id);
    if first {
        if missed.len() >= 256 {
            missed.clear();
        }
        missed.push(id.to_string());
    }
    first
}

/// The program's file name without `.exe`, lower case: what its own shortcut is called.
fn program_stem(program: &Path) -> String {
    let key = program_key(program);
    let file = key.rsplit('\\').next().unwrap_or(&key);
    file.strip_suffix(".exe").unwrap_or(file).to_string()
}

/// The icon the shortcut that stands for `program` was given, out of `shortcuts`.
///
/// A shortcut's picture is the shortcut's, not every program's it starts: a site's shortcut opens the browser on a page, and the
/// browser keeps its own picture (issue 2184: a D2L web app's icon was drawn on Firefox). So only a shortcut that starts the
/// program itself (no arguments) can stand for it, and when several do, only the one named after the program (Firefox.lnk for
/// firefox.exe) decides. Pure.
pub fn own_icon(shortcuts: &[StartMenuShortcut], program: &Path) -> Option<LinkIcon> {
    let key = program_key(program);
    let mut own: Vec<&StartMenuShortcut> = shortcuts.iter().filter(|s| !s.has_arguments && program_key(&s.target) == key).collect();
    if own.len() > 1 {
        let stem = program_stem(program);
        own.retain(|s| s.name.to_lowercase() == stem);
    }
    match own.as_slice() {
        [one] => one.icon.clone(),
        _ => None,
    }
}

fn rebuild() {
    let (mut found, mut by_id) = (Vec::new(), Vec::new());
    for root in crate::apps_direct::start_menu_roots() {
        collect(&root, SEARCH_DEPTH, &mut found, &mut by_id);
    }
    if let Ok(mut ix) = index().lock() {
        ix.shortcuts = found;
        ix.by_id = by_id;
        ix.built_at = Some(Instant::now());
        ix.building = false;
    }
}

fn collect(dir: &Path, depth: usize, found: &mut Vec<StartMenuShortcut>, by_id: &mut Vec<(String, PathBuf, StartMenuShortcut)>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            if depth > 0 {
                collect(&path, depth - 1, found, by_id);
            }
            continue;
        }
        if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")) {
            continue;
        }
        let Some(facts) = super::pins::read_link(&path) else { continue };
        let shortcut = StartMenuShortcut {
            target: facts.target.clone(),
            name: path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            // (a shortcut's icon on another computer is not looked for: `folder_custom::icon_on_another_computer`)
            icon: custom_icon_of(&facts.target, &facts.icon_file, facts.icon_index, |p| !crate::folder_custom::icon_on_another_computer(p, None) && p.is_file()),
            has_arguments: !facts.args.trim().is_empty(),
        };
        if let Some(id) = facts.aumid.filter(|id| super::model::is_uuid(id)) {
            by_id.push((id.to_lowercase(), path, shortcut.clone()));
        }
        found.push(shortcut);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shortcut_with_its_own_picture_names_it() {
        let target = Path::new(r"C:\Apps\Player\player.exe");
        let got = custom_icon_of(target, r"C:\Users\u\AppData\Roaming\player\icons\official.ico", 0, |_| true);
        assert_eq!(got, Some(LinkIcon { file: PathBuf::from(r"C:\Users\u\AppData\Roaming\player\icons\official.ico"), index: 0 }));
        assert_eq!(icon_source(&got.unwrap()), IconSource::File(PathBuf::from(r"C:\Users\u\AppData\Roaming\player\icons\official.ico")));
    }

    #[test]
    fn the_programs_own_first_icon_is_not_a_custom_one() {
        let target = Path::new(r"C:\Apps\Player\player.exe");
        assert_eq!(custom_icon_of(target, r"c:/apps/player/PLAYER.EXE", 0, |_| true), None);
        assert_eq!(custom_icon_of(target, "", 0, |_| true), None);
        let other = custom_icon_of(target, r"C:\Apps\Player\player.exe", 3, |_| true).unwrap();
        assert_eq!(icon_source(&other), IconSource::Resource { file: PathBuf::from(r"C:\Apps\Player\player.exe"), index: 3 });
    }

    #[test]
    fn a_picture_that_is_gone_is_ignored() {
        let target = Path::new(r"C:\Apps\Player\player.exe");
        assert_eq!(custom_icon_of(target, r"C:\gone.ico", 0, |_| false), None);
    }

    #[test]
    fn only_programs_are_looked_up() {
        assert_eq!(start_menu_icon(Path::new(r"C:\Users\u\Pictures\cat.png")), None);
    }

    #[test]
    fn an_id_without_a_shortcut_is_looked_for_once() {
        let mut missed = Vec::new();
        assert!(!looks_again(&mut missed, true, "a"), "a rebuild is running: it may bring the shortcut");
        assert!(looks_again(&mut missed, false, "a"));
        assert!(!looks_again(&mut missed, false, "a"), "its window stays open: not at every listing");
        assert!(looks_again(&mut missed, false, "b"));
    }

    #[test]
    fn a_shortcut_that_opens_a_site_does_not_give_the_browser_its_icon() {
        // issue 2184: the dock drew the D2L web app's picture on Firefox, while the file list drew Firefox's own icon.
        let firefox = Path::new(r"C:\Program Files\Mozilla Firefox\firefox.exe");
        let d2l = LinkIcon { file: PathBuf::from(r"C:\Users\u\AppData\Local\Mozilla\firefox\icons\d2l.ico"), index: 0 };
        let shortcuts = [
            // Firefox's own shortcut: no picture of its own, so the shell draws the program's
            StartMenuShortcut { target: firefox.into(), name: "Firefox".into(), icon: None, has_arguments: false },
            // a web app: Firefox started on a site, with the site's picture
            StartMenuShortcut { target: firefox.into(), name: "D2L".into(), icon: Some(d2l.clone()), has_arguments: true },
        ];
        assert_eq!(own_icon(&shortcuts, firefox), None, "the dock draws firefox.exe's own icon, as the file list does");
    }

    #[test]
    fn the_programs_own_shortcut_still_gives_its_icon() {
        // issue 1434: ytm-rs chose its picture, and its Start menu shortcut is named after it
        let program = Path::new(r"C:\Apps\ytm-rs\ytm-rs.exe");
        let chosen = LinkIcon { file: PathBuf::from(r"C:\Users\u\AppData\Roaming\ytm-rs\data\icons\official.ico"), index: 0 };
        let shortcuts = [StartMenuShortcut { target: program.into(), name: "ytm-rs".into(), icon: Some(chosen.clone()), has_arguments: false }];
        assert_eq!(own_icon(&shortcuts, program), Some(chosen));
    }

    #[test]
    fn when_several_shortcuts_start_a_program_the_one_named_after_it_decides() {
        let program = Path::new(r"C:\Program Files\Mozilla Firefox\firefox.exe");
        let firefox = LinkIcon { file: PathBuf::from(r"C:\Program Files\Mozilla Firefox\firefox.exe"), index: 3 };
        let d2l = LinkIcon { file: PathBuf::from(r"C:\Users\u\AppData\Local\Mozilla\firefox\icons\d2l.ico"), index: 0 };
        let shortcuts = [
            StartMenuShortcut { target: program.into(), name: "Firefox".into(), icon: Some(firefox.clone()), has_arguments: false },
            StartMenuShortcut { target: program.into(), name: "D2L".into(), icon: Some(d2l), has_arguments: false },
        ];
        assert_eq!(own_icon(&shortcuts, program), Some(firefox), "Firefox.lnk stands for firefox.exe, D2L.lnk does not");
    }

    #[test]
    fn own_app_icon_override_tracks_custom_default_and_unset_states() {
        assert!(is_own_program(Path::new(r"C:\Users\u\AppData\Local\rustyfiles\current\rustyfiles.exe")));
        assert!(is_own_program(Path::new(r"C:\Apps\RUSTYFILES.EXE")));
        assert!(!is_own_program(Path::new(r"C:\Apps\notepad.exe")));

        assert_eq!(own_app_icon_of(None, false, |_| true), OwnAppIcon::Unset);
        assert_eq!(own_app_icon_of(None, true, |_| true), OwnAppIcon::Default);
        assert_eq!(own_app_icon_of(Some("   "), true, |_| true), OwnAppIcon::Default);
        assert_eq!(
            own_app_icon_of(Some(r" C:\icons\rf.ico "), true, |_| true),
            OwnAppIcon::Custom(LinkIcon { file: PathBuf::from(r"C:\icons\rf.ico"), index: 0 })
        );
        assert_eq!(own_app_icon_of(Some(r"C:\icons\missing.ico"), true, |_| false), OwnAppIcon::Default);
        assert_eq!(own_app_icon_of(Some(r"C:\icons\missing.ico"), false, |_| false), OwnAppIcon::Unset);
    }
}
