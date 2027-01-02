//! What the middle island shows and what a click on it does. Pure: the pinned apps, the running windows and the foreground window
//! are arguments, so the merge, its order and the click decisions are tested without a window.

use std::path::{Path, PathBuf};

use crate::tasklist::{Relaunch, Task};

/// How to start an app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Launch {
    /// Open this shortcut (`.lnk`) like Explorer does: its arguments, working directory and "run as" come along.
    Link(PathBuf),
    /// Start this program.
    Exe { path: PathBuf, args: String },
    /// A packaged (Store) app by its AppUserModelID.
    Packaged(String),
}

impl Launch {
    /// The file on disk this app is started from: the shortcut or the program. `None` for a packaged app, which has no file of its
    /// own to show, to give properties for or to start as administrator.
    pub fn file(&self) -> Option<&std::path::Path> {
        match self {
            Launch::Link(p) | Launch::Exe { path: p, .. } => Some(p),
            Launch::Packaged(_) => None,
        }
    }
}

/// Where an app's icon comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IconSource {
    /// A program, a document or a folder on disk: the shell's own icon for it.
    File(PathBuf),
    /// An icon stored in a file (a shortcut's own icon location).
    Resource { file: PathBuf, index: i32 },
    /// A packaged app by its AppUserModelID (`shell:AppsFolder`).
    Packaged(String),
    /// A shell place by its parsing name (`shell:RecycleBinFolder`).
    Shell(String),
    /// The icon a running window has set itself (a program with no file the shell can ask).
    Window(isize),
}

/// An app pinned to the Windows taskbar (read from the taskbar's own pin folder, never written).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedApp {
    /// The shortcut's name without `.lnk`, or the packaged app's display name.
    pub name: String,
    /// What a running window is matched against (see [`pin_matches`]): the AppUserModelID, lower case, when the pin has one.
    pub aumid: Option<String>,
    /// The program the pin starts, lower case, when it has one that exists.
    pub exe: Option<String>,
    pub launch: Launch,
    pub icon: IconSource,
}

/// A place the dock links to after the apps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    RecycleBin,
    Downloads,
    TaskManager,
}

/// The Recycle Bin's picture for a state the caller knows (issue 887): the icon Windows keeps for "full" or "empty" under the bin's
/// class (`DefaultIcon`, the user's own choice first), as a resource of its file. The shell's `shell:RecycleBinFolder` picture comes
/// from its icon cache, which can still hold the old state for a while after the bin changed (the dock asked a second after a file
/// was restored from the bin and got the full bin, and kept it). `None` when the registry names no picture: the shell's then.
pub fn recycle_bin_icon(full: bool) -> Option<IconSource> {
    use windows::Win32::System::Registry::{HKEY_CLASSES_ROOT, HKEY_CURRENT_USER};
    const CLSID: &str = "{645FF040-5081-101B-9F08-00AA002F954E}";
    let value = if full { "full" } else { "empty" };
    let user = format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\CLSID\{CLSID}\DefaultIcon");
    let machine = format!(r"CLSID\{CLSID}\DefaultIcon");
    let text = crate::bench::reg_string(HKEY_CURRENT_USER, &user, value).or_else(|| crate::bench::reg_string(HKEY_CLASSES_ROOT, &machine, value))?;
    // (`reg_string` can hand back what follows the value's end too: an expanded value is shorter than the size Windows reports)
    let text = text.split(char::from(0)).next().unwrap_or_default();
    let (file, index) = crate::tasklist::icon_resource(&crate::localized::expand_env(text))?;
    Some(IconSource::Resource { file, index })
}

impl Place {
    /// The shell parsing name the icon is asked with.
    pub fn icon_source(self) -> IconSource {
        match self {
            Place::RecycleBin => IconSource::Shell("shell:RecycleBinFolder".into()),
            Place::Downloads => match crate::known::KnownFolder::Downloads.path() {
                Some(p) => IconSource::File(p),
                None => IconSource::Shell("shell:Downloads".into()),
            },
            Place::TaskManager => IconSource::File(super::taskmgr::system_dir().join(super::taskmgr::PROGRAM)),
        }
    }

    /// The argument rustyfiles opens the place with (the same strings its command line takes): the Recycle Bin's shell name, the
    /// Downloads folder's path.
    pub fn open_argument(self) -> String {
        match self {
            Place::RecycleBin => "shell:RecycleBinFolder".into(),
            Place::Downloads => crate::known::KnownFolder::Downloads.path().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| "shell:Downloads".into()),
            Place::TaskManager => "taskmgr".into(),
        }
    }
}

/// One app in the dock, pinned or only running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DockApp {
    /// A stable identity (lower case): the AppUserModelID, else the program path, else the window's process.
    pub key: String,
    pub name: String,
    pub pinned: bool,
    /// How to start it; `None` for a running program that cannot be started again (no known program).
    pub launch: Option<Launch>,
    pub icon: IconSource,
    /// Its task windows, the one used last first (the order [`crate::tasklist::tasks`] gives).
    pub windows: Vec<isize>,
    /// The foreground window is one of them and is not minimized.
    pub active: bool,
}

impl DockApp {
    pub fn running(&self) -> bool {
        !self.windows.is_empty()
    }

    /// Everything its icon can come from, best first: the icon the app was given, then the icon one of its task windows has set itself
    /// (a few windows are tried: the first may be a splash screen with none), then, for a packaged app, the logo of its package. The
    /// dock asks for them in turn and draws a letter only when none gives a picture.
    pub fn icon_chain(&self) -> Vec<IconSource> {
        let mut chain = vec![self.icon.clone()];
        // the same package under another letter case (the key is lower case) is the same logo
        let same = |a: &IconSource, b: &IconSource| match (a, b) {
            (IconSource::Packaged(x), IconSource::Packaged(y)) => x.eq_ignore_ascii_case(y),
            _ => a == b,
        };
        let mut add = |s: IconSource| {
            if !chain.iter().any(|c| same(c, &s)) {
                chain.push(s);
            }
        };
        for &w in self.windows.iter().take(3) {
            add(IconSource::Window(w));
        }
        // (not when the app was given a picture of its own: the package logo is ranked first and would replace it, issue 785)
        let chosen_picture = matches!(&self.icon, IconSource::File(p) if super::iconload::is_picture_file(p));
        if looks_packaged(&self.key) && !chosen_picture {
            add(IconSource::Packaged(self.key.clone()));
        }
        chain
    }
}

/// An item of the middle island, left to right.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DockItem {
    App(DockApp),
    /// The thin line between the apps and the places.
    Separator,
    Place(Place),
}

/// What a click does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClickAction {
    /// Not running: start it.
    Start,
    /// Running but not in front: bring this window (its last used one) to the front, restoring it if minimised.
    Raise(isize),
    /// In front: minimise this window.
    Minimize(isize),
}

/// What a middle click on an app's icon does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconMiddleClick {
    /// Ask the window used last to close.
    CloseLast,
    /// Start another instance.
    NewInstance,
}

/// The decision for a click on an app whose task windows are `windows` (last used first) while `foreground` is in front.
/// `foreground_minimized` is whether that window is minimised: a minimised window can still be the foreground one, so being in front
/// alone does not make a click a minimise. (Measured on WPS Office: its document window stays the foreground window after another
/// process minimises it - its home window gives the foreground up. A second minimise was a no-op, so the app could not be restored
/// by clicking its icon again.) With `next_window` (Settings › Dock) an app in front with other windows shows the next of them instead:
/// the one used longest ago, so that clicking on goes through all of them and not back and forth between two.
pub fn click_action(windows: &[isize], foreground: isize, foreground_minimized: bool, next_window: bool) -> ClickAction {
    match windows.first() {
        None => ClickAction::Start,
        Some(&first) => {
            if windows.contains(&foreground) && !foreground_minimized {
                match windows.iter().rev().find(|&&w| w != foreground) {
                    Some(&next) if next_window => ClickAction::Raise(next),
                    _ => ClickAction::Minimize(foreground),
                }
            } else if windows.contains(&foreground) {
                // a minimised window that is still in front: the click restores it, as Windows' own taskbar does
                ClickAction::Raise(foreground)
            } else {
                ClickAction::Raise(first)
            }
        }
    }
}

/// A middle click: another instance, whether or not one is running.
pub fn middle_click_action() -> ClickAction {
    ClickAction::Start
}

/// The decision for a middle click on an app's icon: `close` is Settings › Dock's switch, `running` whether the app has a window
/// now. With nothing running there is nothing to close, so another instance starts as before.
pub fn icon_middle_click(running: bool, close: bool) -> IconMiddleClick {
    if running && close {
        IconMiddleClick::CloseLast
    } else {
        IconMiddleClick::NewInstance
    }
}

/// Whether a pinned app is the same app as a running group. `group` is [`Task::group`] (lower case AppUserModelID, else the
/// program path; the windows of a packaged app are given their process's package id first, see [`super::identity`]), `tasks` the
/// group's windows. They match when the identities agree, or - a pin with no AppUserModelID of its own, or
/// a window that sets another one than its shortcut carries (a program that names itself at run time) - when the program is the
/// same.
/// The publisher id of Microsoft's own Store packages (`Microsoft.WindowsNotepad_8wekyb3d8bbwe`).
const MICROSOFT_PUBLISHER: &str = "8wekyb3d8bbwe";

pub fn pin_matches(pin: &PinnedApp, group: &str, tasks: &[Task]) -> bool {
    pin_matches_with(pin, group, tasks, |hwnd| crate::look::target::class_of(windows::Win32::Foundation::HWND(hwnd as *mut _)).starts_with("Mozilla"))
}

/// [`pin_matches`] with the reading of a window's class given (whether it is a Firefox-based browser's), so the rule for such a
/// browser's sites is tested without a window.
fn pin_matches_with(pin: &PinnedApp, group: &str, tasks: &[Task], is_mozilla: impl Fn(isize) -> bool) -> bool {
    if let Some(id) = &pin.aumid
        && id == group
    {
        return true;
    }
    // Firefox gives its private windows an id of their own, so that Windows' taskbar keeps them beside the browser's. By the shared
    // program they went to the Firefox pin, and closing that pin's windows closed both kinds. Only the private id itself matches them.
    if is_private_browsing(group) || pin.aumid.as_deref().is_some_and(is_private_browsing) {
        return false;
    }
    // A browser's installed site (a Chrome, Edge or Brave web app) is an app of its own, run by the browser's program: its windows are
    // not the browser's, and the browser's windows are not its. Only its own id matches it (issue 150: a web app's window went to the
    // browser's pin, and a closed web app's pin took the browser's windows).
    // The same package under another app id is the same app still (issue 2524: ChatGPT's pinned shortcut and its running window name
    // two entries of one package, so by id alone the window stood beside the pin as a second icon, with no running mark on the pin).
    // A package renamed by its publisher keeps the publisher's 13 characters under the new name (`OpenAI.ChatGPT_...!ChatGPT` pinned,
    // `OpenAI.Codex_...!App` running): the same publisher on the same program is the same app. Another publisher on that program is not
    // (issue 2391: a Store app hosted by Edge took the Edge pin through the shared program, so the program alone never joins them).
    // A browser's installed site stays strict in the same way (issue 150): only its own id matches it.
    let pin_publisher = pin.aumid.as_deref().and_then(|id| id.split_once('!').and_then(|(family, _)| family.rsplit_once('_').map(|(_, pubid)| pubid)));
    let group_publisher = group.split_once('!').and_then(|(family, _)| family.rsplit_once('_').map(|(_, pubid)| pubid));
    // Not for Microsoft's own publisher id: its first-party apps are many apps under one publisher and some share a program (the
    // new Sticky Notes runs in OneNote's), so OneNote's window took a Sticky Notes pin and showed its picture (issue 2522).
    let same_publisher = pin_publisher.is_some() && pin_publisher == group_publisher
        && pin_publisher != Some(MICROSOFT_PUBLISHER)
        && pin.aumid.as_deref().is_some_and(looks_packaged)
        && looks_packaged(group);
    if same_publisher && pin.exe.is_some() && tasks.first().and_then(|t| t.exe.as_deref()).is_some_and(|p| pin.exe.as_deref().is_some_and(|exe| path_lower_eq(p, exe))) {
        return true;
    }
    // Firefox gives a taskbar tab window a plain UUID as its id (issue 2687: that window matched the Firefox pin by program alone and
    // the site picture stood on the Firefox pin). A UUID id on a Firefox window or a Firefox pin is a site of its own in the same way.
    // A browser built on Firefox (Waterfox, LibreWolf) does the same under another program name: by the name alone its site's pin
    // took the browser's window, and a click on it never started the site. Its windows have Firefox's window class, which is asked
    // for only when a UUID is there at all (it sends the window no message).
    let firefox = pin.exe.as_deref().is_some_and(|exe| exe.ends_with("\\firefox.exe") || exe.ends_with("/firefox.exe"))
        || tasks.iter().any(|t| t.exe.as_deref().and_then(|exe| exe.file_name()).is_some_and(|name| name.eq_ignore_ascii_case("firefox.exe")));
    let firefox_site = (is_uuid(group) || pin.aumid.as_deref().is_some_and(is_uuid)) && (firefox || tasks.iter().any(|t| is_mozilla(t.hwnd)));
    if firefox_site
        || is_web_app(group)
        || (looks_packaged(group) && !same_publisher)
        || pin.aumid.as_deref().is_some_and(|id| is_web_app(id) || (looks_packaged(id) && !same_publisher))
    {
        return false;
    }
    if let Some(exe) = &pin.exe {
        if exe == group {
            return true;
        }
        // (the program of the window, or the one the window names to be started again: Steam's window is its helper's, the pin is
        // steam.exe)
        let same = |p: &std::path::Path| path_lower_eq(p, exe);
        return tasks.iter().any(|t| t.exe.as_deref().is_some_and(same) || t.relaunch.as_ref().is_some_and(|r| same(&r.program)));
    }
    false
}

/// Whether an AppUserModelID (lower case) is a browser site window: a Chromium site id with `._crx_` in it or a packaged Firefox
/// taskbar tab id with `:taskbartab` in it.
pub fn is_web_app(aumid: &str) -> bool {
    aumid.contains("._crx_") || aumid.contains(":taskbartab")
}

/// Whether an AppUserModelID (either case) is that of a Firefox-based browser's private windows: the browser's own id with
/// `;PrivateBrowsingAUMID` after it.
fn is_private_browsing(aumid: &str) -> bool {
    const SUFFIX: &str = ";privatebrowsingaumid";
    aumid.len() >= SUFFIX.len() && aumid.get(aumid.len() - SUFFIX.len()..).is_some_and(|tail| tail.eq_ignore_ascii_case(SUFFIX))
}

/// Whether `path`, lower-cased, is `lower` (already lower case), without building the lower-cased string: this is
/// asked for every pin against every group on every dock refresh.
fn path_lower_eq(path: &Path, lower: &str) -> bool {
    let path = path.to_string_lossy();
    if path.is_ascii() && lower.is_ascii() {
        path.eq_ignore_ascii_case(lower)
    } else {
        path.to_lowercase() == lower
    }
}

/// Whether the text is a UUID in its plain hyphenated form.
pub(super) fn is_uuid(text: &str) -> bool {
    let mut parts = text.split('-');
    [8, 4, 4, 4, 12].into_iter().all(|len| parts.next().is_some_and(|part| part.len() == len && part.bytes().all(|byte| byte.is_ascii_hexdigit()))) && parts.next().is_none()
}

/// The AppUserModelID of a packaged app looks like `Package.Name_publisherid!AppId`.
pub fn looks_packaged(aumid: &str) -> bool {
    let Some((family, app)) = aumid.split_once('!') else { return false };
    !app.is_empty() && family.contains('_') && !aumid.contains(char::is_whitespace) && !aumid.contains(['\\', '/', ':'])
}

/// What an app's jump list (and its names) are looked up by: its AppUserModelID when it has one that a jump-list file is named by
/// (the launch is a packaged app, or the key looks like one), and its program when it has one on disk (the launch, else an icon that
/// is a `.exe`). The app menu and the probe that measures it both read this, so a count taken by the probe is the menu's.
pub fn jump_identity(app: &DockApp) -> (Option<String>, Option<PathBuf>) {
    let aumid = match &app.launch {
        Some(Launch::Packaged(id)) => Some(id.clone()),
        _ if looks_packaged(&app.key) => Some(app.key.clone()),
        _ => None,
    };
    let exe = match &app.launch {
        Some(Launch::Exe { path, .. }) => Some(path.clone()),
        _ => match &app.icon {
            IconSource::File(p) if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) => Some(p.clone()),
            _ => None,
        },
    };
    (aumid, exe)
}

/// A name for a running app that has no pin to take it from: the program's file name, else the first window's title.
pub fn fallback_name(tasks: &[Task]) -> String {
    let t = tasks.first();
    if let Some(name) = t.and_then(|t| t.relaunch.as_ref()).and_then(|r| r.name.clone()) {
        return name;
    }
    // (the program the window names to be started again before the window's own: "Steam", not "Steamwebhelper")
    let program = t.and_then(|t| t.relaunch.as_ref().map(|r| &r.program).or(t.exe.as_ref()));
    if let Some(stem) = program.and_then(|p| p.file_stem()).map(|s| s.to_string_lossy().into_owned()) {
        let mut c = stem.chars();
        return match c.next() {
            Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
            None => stem,
        };
    }
    if let Some(t) = t {
        if !t.title.is_empty() {
            return t.title.clone();
        }
        if let Some(id) = &t.app_id {
            return id.clone();
        }
    }
    String::new()
}

/// The AppUserModelID of the Control Panel's window (Explorer's process shows it).
const CONTROL_PANEL_ID: &str = "microsoft.windows.controlpanel";

/// Whether a running group is an app that Explorer's own process shows under an id of its own (the Control Panel), not a folder
/// window: its program is explorer.exe, so the program's icon and name would be File Explorer's.
fn shown_by_explorer(group: &str, first: &Task) -> bool {
    let explorer = first.exe.as_deref().and_then(|p| p.file_name()).is_some_and(|n| n.eq_ignore_ascii_case("explorer.exe"));
    explorer && first.app_id.is_some() && group != "microsoft.windows.explorer"
}

/// The icon of a running app whose window names a program to start again: that program, unless its file has no icon of its own -
/// the shell then draws its generic document picture, so the window's own program is used instead (issue 436).
fn relaunch_icon(r: &Relaunch, exe: Option<&PathBuf>, has_icon: impl FnOnce(&Path) -> bool) -> IconSource {
    // the icon the window asks for comes first: a browser's installed web app is the browser's program with its own icon (issue 689)
    if let Some((file, index)) = &r.icon {
        return IconSource::Resource { file: file.clone(), index: *index };
    }
    let path = if has_icon(&r.program) || exe.is_none() { &r.program } else { exe.unwrap() };
    IconSource::File(path.clone())
}

// LibreOffice reuses the Start Center HWND. Make the module's own resource
// the first icon source so the Dock cache notices even a title-only change.
fn office_module(tasks: &[Task], foreground: isize) -> Option<IconSource> {
    let task = tasks.iter().find(|t| t.hwnd == foreground).or_else(|| tasks.first())?;
    let exe = task.exe.as_ref()?;
    let name = exe.file_name()?;
    if !name.eq_ignore_ascii_case("soffice.bin") && !name.eq_ignore_ascii_case("soffice.exe") { return None; }
    let title = task.title.to_lowercase();
    let id = task.app_id.as_deref().unwrap_or_default().to_lowercase();
    for (module, launcher) in [("writer", "swriter.exe"), ("calc", "scalc.exe"), ("impress", "simpress.exe"),
        ("draw", "sdraw.exe"), ("base", "sbase.exe"), ("math", "smath.exe")] {
        if title.contains(&format!("libreoffice {module}")) || (!title.contains("libreoffice ") && id.ends_with(&format!(".{module}"))) {
            return Some(IconSource::Resource { file: exe.with_file_name(launcher), index: 0 });
        }
    }
    None
}

/// The app for a running group, with the reading of a program's resource directory given, so the icon choice is tested without the disk.
fn running_app_with(group: &str, tasks: &[Task], foreground: isize, has_icon: impl Fn(&Path) -> bool, knows_id: &dyn Fn(&str) -> bool) -> DockApp {
    let first = &tasks[0];
    // (a minimized window is not the active one: Show Desktop minimizes without giving another window the foreground, and the
    // foreground stayed on it, so the wide mark stayed under an app that was not on the screen)
    let active = foreground != 0 && tasks.iter().any(|t| t.hwnd == foreground && !t.minimized);
    let windows: Vec<isize> = tasks.iter().map(|t| t.hwnd).collect();
    if shown_by_explorer(group, first) {
        // (the Control Panel showed with File Explorer's icon and name; Windows' taskbar gives it its own)
        let control_panel = group == CONTROL_PANEL_ID;
        let icon = if control_panel { IconSource::Shell("shell:ControlPanelFolder".into()) } else { IconSource::Window(first.hwnd) };
        let launch = control_panel.then(|| Launch::Exe { path: first.exe.clone().unwrap_or_default(), args: "shell:ControlPanelFolder".into() });
        let name = if first.title.is_empty() { fallback_name(tasks) } else { first.title.clone() };
        return DockApp { key: group.to_string(), name, pinned: false, launch, icon, active, windows };
    }
    // what the window asks to be started again with comes before its own program (see `tasklist::Relaunch`)
    let again = first.relaunch.as_ref();
    // A browser's installed site whose window names nothing to start (a Chrome app window sets only its AppUserModelID) is known by
    // that id, as a packaged app is: the shell's apps folder has it from the app's Start menu shortcut, with its icon and its start.
    // By its program it was the browser, with the browser's icon, and a pin made from it started the browser.
    // Only when the shell does know the id (`knows_id`): with the site's shortcut removed the id names nothing, and a pin made from it
    // had no icon and started nothing; the browser's program is the better answer then.
    let by_id = first.app_id.as_deref().filter(|id| looks_packaged(id) || (again.is_none() && is_web_app(&id.to_lowercase()) && knows_id(id)));
    let launch = match (by_id, again, &first.exe) {
        (Some(id), _, _) => Some(Launch::Packaged(id.to_string())),
        (None, Some(r), _) => Some(Launch::Exe { path: r.program.clone(), args: r.args.clone() }),
        (None, None, Some(exe)) => Some(Launch::Exe { path: exe.clone(), args: String::new() }),
        (None, None, None) => None,
    };
    let icon = match (by_id, again, &first.exe) {
        (Some(id), _, _) => IconSource::Packaged(id.to_string()),
        (None, Some(r), _) => relaunch_icon(r, first.exe.as_ref(), has_icon),
        (None, None, Some(exe)) => IconSource::File(exe.clone()),
        (None, None, None) => IconSource::Window(first.hwnd),
    };
    let icon = office_module(tasks, foreground).unwrap_or(icon);
    DockApp { key: group.to_string(), name: fallback_name(tasks), pinned: false, launch, icon, active, windows }
}

/// The middle island's items: the pinned apps in their given order (each with its windows when it is running), then the running apps
/// that are not pinned in the order of `groups` (the order the windows first appeared in), then a separator, then the Recycle Bin
/// and the Downloads folder. A group is taken by the first pin that matches it and by no other.
pub fn merge(pins: &[PinnedApp], groups: Vec<(String, Vec<Task>)>, foreground: isize) -> Vec<DockItem> {
    let mut items = merge_with(pins, groups, foreground, super::iconload::has_own_icon_cached, &apps_folder_knows);
    use_site_shortcuts(&mut items, super::linkicon::shortcut_by_id);
    use_start_menu_icons(&mut items, super::linkicon::start_menu_icon);
    apply_own_app_icon(&mut items, super::linkicon::own_app_icon_override());
    items
}

/// Applies rustyfiles' own `Settings::app_icon` override to any Dock item representing `rustyfiles.exe` — including pins
/// whose saved `icon` in `dock-pins.json` pointed at a previously chosen `.ico` file (issue #4891).
fn apply_own_app_icon(items: &mut [DockItem], own: Option<Option<IconSource>>) {
    let Some(chosen) = own else { return };
    for item in items {
        let DockItem::App(app) = item else { continue };
        let own_exe = match &app.launch {
            Some(Launch::Exe { path, .. }) if super::linkicon::is_own_program(path) => Some(path.clone()),
            _ => match &app.icon {
                IconSource::File(p) if super::linkicon::is_own_program(p) => Some(p.clone()),
                _ => {
                    let key_path = Path::new(&app.key);
                    super::linkicon::is_own_program(key_path).then(|| key_path.to_path_buf())
                }
            },
        };
        let Some(exe) = own_exe else { continue };
        app.icon = match &chosen {
            Some(src) => src.clone(),
            None => IconSource::File(exe),
        };
    }
}

/// A running window whose id is a plain UUID is a site of Firefox or of a browser built on it: the window says neither a name nor
/// what starts it, so by its program it was the browser, and a pin made from it a second pin of the browser. Its Start menu
/// shortcut carries the same id and has both, and the site's picture: the app is that shortcut. (Not asked of the shell's apps
/// folder, as a Chromium site is: that does not know a site made a moment ago, and can neither name nor start it.) A pin keeps
/// what it was given.
fn use_site_shortcuts(items: &mut [DockItem], shortcut: impl Fn(&str) -> Option<(PathBuf, super::linkicon::StartMenuShortcut)>) {
    for item in items {
        let DockItem::App(app) = item else { continue };
        if !app.pinned && is_uuid(&app.key) && let Some((link, site)) = shortcut(&app.key) {
            app.name = site.name;
            app.launch = Some(Launch::Link(link));
            if let Some(icon) = &site.icon {
                app.icon = super::linkicon::icon_source(icon);
            }
        }
    }
}

fn use_start_menu_icons(items: &mut [DockItem], start_menu_icon: impl Fn(&Path) -> Option<IconSource>) {
    for item in items {
        let DockItem::App(app) = item else { continue };
        let IconSource::File(program) = &app.icon else { continue };
        if let Some(icon) = start_menu_icon(program) {
            app.icon = icon;
        }
    }
}

/// `merge` with the choice of which program files have an icon of their own injected (issue 436: a pin can name a launcher stub
/// whose shell picture is the generic document icon while its running window knows the real program).
/// Whether the shell's apps folder has an app with this AppUserModelID (an installed site's Start menu shortcut gives it one). The
/// island is built on the interface thread, so the shell is never waited for here: an id not asked about yet counts as known (the
/// usual case, the site's shortcut is there) while a thread of its own asks the shell, and the answer, kept for five minutes, is
/// used from the next listing on.
fn apps_folder_knows(id: &str) -> bool {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static SEEN: Mutex<Option<HashMap<String, (Option<bool>, Instant)>>> = Mutex::new(None);
    const KEEP: Duration = Duration::from_secs(300);
    let Ok(mut m) = SEEN.lock() else { return true };
    let m = m.get_or_insert_with(HashMap::new);
    if let Some((known, at)) = m.get(id) && at.elapsed() < KEEP {
        return known.unwrap_or(true);
    }
    let last = m.get(id).and_then(|(k, _)| *k).unwrap_or(true);
    m.insert(id.to_string(), (m.get(id).and_then(|(k, _)| *k), Instant::now()));
    let id = id.to_string();
    std::thread::spawn(move || {
        let known = super::pins::packaged_name(&id).is_some();
        if let Ok(mut m) = SEEN.lock() {
            m.get_or_insert_with(HashMap::new).insert(id, (Some(known), Instant::now()));
        }
    });
    last
}

fn merge_with(pins: &[PinnedApp], groups: Vec<(String, Vec<Task>)>, foreground: isize, has_icon: impl Fn(&Path) -> bool, knows_id: &dyn Fn(&str) -> bool) -> Vec<DockItem> {
    let mut groups: Vec<Option<(String, Vec<Task>)>> = groups.into_iter().filter(|(_, t)| !t.is_empty()).map(Some).collect();
    let mut items = Vec::new();
    // The group with a pin's own id is that pin's: another pin of the same program must not take it first (issue 7732).
    let own: Vec<Option<usize>> = pins.iter().map(|p| groups.iter().position(|g| g.as_ref().is_some_and(|(k, _)| p.aumid.as_ref() == Some(k)))).collect();
    for (n, pin) in pins.iter().enumerate() {
        let hit = own[n].filter(|&i| groups[i].is_some()).or_else(|| {
            let free = |i: usize| !own[n + 1..].contains(&Some(i));
            groups.iter().enumerate().position(|(i, g)| free(i) && g.as_ref().is_some_and(|(k, t)| pin_matches(pin, k, t)))
        });
        let (key, windows, active, running_icon) = match hit {
            Some(i) => {
                let (k, t) = groups[i].take().unwrap_or_default();
                if t.is_empty() {
                    (k, Vec::new(), false, None)
                } else {
                    let app = running_app_with(&k, &t, foreground, &has_icon, knows_id);
                    (k, app.windows, app.active, Some(app.icon))
                }
            }
            None => (pin.aumid.clone().or_else(|| pin.exe.clone()).unwrap_or_else(|| pin.name.to_lowercase()), Vec::new(), false, None),
        };
        // A pin's own icon still wins when it is a real icon (a shortcut's icon location, a program with resources). Only a file
        // without any icon of its own - the shell then hands out its generic document picture - yields to the running app's icon.
        let icon = match (&pin.icon, running_icon) {
            (IconSource::File(p) | IconSource::Resource { file: p, .. }, Some(module @ IconSource::Resource { .. }))
                if p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("soffice.exe") || n.eq_ignore_ascii_case("soffice.bin")) => module,
            (IconSource::File(p), Some(better)) if !has_icon(p) => better,
            _ => pin.icon.clone(),
        };
        items.push(DockItem::App(DockApp {
            key,
            name: pin.name.clone(),
            pinned: true,
            launch: Some(pin.launch.clone()),
            icon,
            active,
            windows,
        }));
    }
    for (k, t) in groups.into_iter().flatten() {
        items.push(DockItem::App(running_app_with(&k, &t, foreground, &has_icon, knows_id)));
    }
    items.push(DockItem::Separator);
    items.push(DockItem::Place(Place::RecycleBin));
    items.push(DockItem::Place(Place::Downloads));
    drop_lone_separator(&mut items);
    items
}

/// Which of the middle island's places are hidden (`Settings::dock_hide_recycle_bin`, `Settings::dock_hide_downloads`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HiddenPlaces {
    pub recycle_bin: bool,
    pub downloads: bool,
}

impl HiddenPlaces {
    pub const NONE: Self = Self { recycle_bin: false, downloads: false };
    pub const ALL: Self = Self { recycle_bin: true, downloads: true };

    pub fn hides(self, place: Place) -> bool {
        match place {
            Place::RecycleBin => self.recycle_bin,
            Place::Downloads => self.downloads,
            // (Task Manager is gated only by its own switch, see `shape`.)
            Place::TaskManager => false,
        }
    }
}

/// The middle island's items as the user wants them (a Discord request, 2026-11-28): the Recycle Bin and/or Downloads left out
/// (`hidden_places`), Task Manager added at the end (`show_task_manager`, gated only by its own switch, never by
/// `hidden_places`), the apps named in `ignored` left out ("chrome.exe, Spotify": a program's file name or the app's name, any case,
/// separated by commas or semicolons), and a line between the pinned apps and the running ones that are not pinned (`divider`). Pure.
pub fn shape(items: Vec<DockItem>, hidden_places: HiddenPlaces, ignored: &str, divider: bool, show_task_manager: bool) -> Vec<DockItem> {
    let ignored: Vec<String> = ignored.split([',', ';']).map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect();
    let ignored_suffixes: Vec<(String, String)> = ignored.iter().map(|i| (format!("\\{i}"), format!("\\{i}.exe"))).collect();
    let is_ignored = |a: &DockApp| {
        if ignored.is_empty() {
            return false;
        }
        let file = match &a.launch {
            Some(Launch::Exe { path, .. }) => path.file_name().map(|n| n.to_string_lossy().to_lowercase()),
            Some(Launch::Link(path)) => path.file_stem().map(|n| n.to_string_lossy().to_lowercase()),
            _ => None,
        };
        let name = a.name.to_lowercase();
        ignored.iter().zip(&ignored_suffixes).any(|(i, (suffix, suffix_exe))| {
            // (a Store app has no program file to match: "spotify.exe" is matched by its name too)
            *i == name
                || i.strip_suffix(".exe") == Some(name.as_str())
                || file.as_deref().is_some_and(|f| f == i || f.strip_suffix(".exe") == Some(i.as_str()))
                || a.key.ends_with(suffix.as_str())
                || a.key.ends_with(suffix_exe.as_str())
        })
    };
    let mut out: Vec<DockItem> = items
        .into_iter()
        .filter(|i| match i {
            DockItem::Place(p) => !hidden_places.hides(*p),
            DockItem::App(a) => !is_ignored(a),
            DockItem::Separator => true,
        })
        .collect();
    if !out.iter().any(|i| matches!(i, DockItem::Place(_))) {
        // (the line before the places separates nothing now)
        while matches!(out.last(), Some(DockItem::Separator)) {
            out.pop();
        }
    }
    if show_task_manager && !out.iter().any(|i| matches!(i, DockItem::Place(Place::TaskManager))) {
        if !out.is_empty() && !out.iter().any(|i| matches!(i, DockItem::Place(_))) && !matches!(out.last(), Some(DockItem::Separator)) {
            out.push(DockItem::Separator);
        }
        out.push(DockItem::Place(Place::TaskManager));
    }
    drop_lone_separator(&mut out);
    if divider {
        let last_pinned = out.iter().rposition(|i| matches!(i, DockItem::App(a) if a.pinned));
        let first_running = out.iter().position(|i| matches!(i, DockItem::App(a) if !a.pinned));
        if let (Some(lp), Some(fr)) = (last_pinned, first_running)
            && fr == lp + 1
        {
            out.insert(fr, DockItem::Separator);
        }
    }
    out
}

/// The separator stands between the apps and the places: with no app before it, it separates nothing and goes (issue 160).
pub fn drop_lone_separator(items: &mut Vec<DockItem>) {
    if !items.iter().any(|i| matches!(i, DockItem::App(_))) {
        items.retain(|i| !matches!(i, DockItem::Separator));
    }
}

/// Whether `found` is `program` or the program it hands over to, by their file names: Argus set to run as administrator starts as
/// `argus.exe` and shows its window from `argus-admin.exe`, so the island had two icons of it. Pure.
fn is_program_or_its_copy(found: &str, program: &str) -> bool {
    let stem = |n: &str| n.to_lowercase().trim_end_matches(".exe").to_string();
    let (found, program) = (stem(found), stem(program));
    !program.is_empty() && found.strip_prefix(program.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
}

/// The running Task Manager stands where its place stands (`Settings::dock_show_task_manager`): the place only starts it, so while its
/// window was open the island had two icons of it, the place and the running app. `program` is the file name of the program that place
/// starts. One the user pinned keeps its pin: both are there because the user asked for both. Pure.
pub fn task_manager_in_its_place(items: &mut Vec<DockItem>, program: &str) {
    if !items.iter().any(|i| matches!(i, DockItem::Place(Place::TaskManager))) {
        return;
    }
    let is_it = |a: &DockApp| matches!(&a.launch, Some(Launch::Exe { path, .. }) if path.file_name().is_some_and(|n| is_program_or_its_copy(&n.to_string_lossy(), program)));
    let mut open = None;
    // (not running, it is one of the apps used last, which the place already offers)
    items.retain(|i| match i {
        DockItem::App(a) if !a.pinned && is_it(a) => {
            if open.is_none() && a.running() {
                open = Some(i.clone());
            }
            false
        }
        _ => true,
    });
    // a line with nothing left before it, or beside another line, parts nothing
    items.dedup_by(|b, a| matches!(a, DockItem::Separator) && matches!(b, DockItem::Separator));
    if matches!(items.first(), Some(DockItem::Separator)) {
        items.remove(0);
    }
    if let (Some(app), Some(at)) = (open, items.iter().position(|i| matches!(i, DockItem::Place(Place::TaskManager)))) {
        items[at] = app;
    }
}

/// Puts the running groups in the order they were FIRST SEEN in, whatever order they come in now. The task list comes in Z order
/// (the active window first), so without this every click on a running app that is not pinned moved it to the front of the
/// running ones and its neighbours shifted. `seen` is the
/// island's memory: a group that is gone leaves it (and takes the end if it comes back, as on the taskbar), a new one joins at the
/// end, several new ones in the order given.
pub fn keep_order(seen: &mut Vec<String>, groups: Vec<(String, Vec<Task>)>) -> Vec<(String, Vec<Task>)> {
    seen.retain(|k| groups.iter().any(|(g, t)| g == k && !t.is_empty()));
    for (k, t) in &groups {
        if !t.is_empty() && !seen.contains(k) {
            seen.push(k.clone());
        }
    }
    let place = |k: &str| seen.iter().position(|s| s == k).unwrap_or(usize::MAX);
    let mut groups = groups;
    // (stable: groups with no window keep their place among themselves at the end; `merge` drops them)
    groups.sort_by_key(|(k, _)| place(k));
    groups
}

/// The `hover` slots of an item list: one per item, icons for apps and places, a separator for the line.
pub fn slots(items: &[DockItem]) -> Vec<super::hover::Slot> {
    items.iter().map(|i| if matches!(i, DockItem::Separator) { super::hover::Slot::Separator } else { super::hover::Slot::Icon }).collect()
}

#[cfg(test)]
mod shape_tests {
    use super::*;

    fn app(name: &str, exe: &str, pinned: bool) -> DockItem {
        DockItem::App(DockApp {
            key: format!("c:\\apps\\{exe}"),
            name: name.into(),
            pinned,
            launch: Some(Launch::Exe { path: PathBuf::from(format!("C:\\Apps\\{exe}")), args: String::new() }),
            icon: IconSource::Window(0),
            windows: Vec::new(),
            active: false,
        })
    }

    fn names(items: &[DockItem]) -> Vec<String> {
        items
            .iter()
            .map(|i| match i {
                DockItem::App(a) => a.name.clone(),
                DockItem::Separator => "|".into(),
                DockItem::Place(p) => format!("{p:?}"),
            })
            .collect()
    }

    #[test]
    fn an_open_task_manager_takes_the_place_that_starts_it() {
        let open = |exe: &str, pinned: bool| {
            let DockItem::App(mut a) = app("Task Manager", exe, pinned) else { unreachable!() };
            a.windows = vec![7];
            DockItem::App(a)
        };
        let placed = |apps: Vec<DockItem>, hidden: HiddenPlaces, divider: bool, on: bool, program: &str| {
            let mut items: Vec<DockItem> = apps.into_iter().chain([DockItem::Separator, DockItem::Place(Place::RecycleBin), DockItem::Place(Place::Downloads)]).collect();
            items = shape(items, hidden, "", divider, on);
            task_manager_in_its_place(&mut items, program);
            items
        };
        let code = || app("Code", "code.exe", true);
        let chrome = || app("Chrome", "chrome.exe", false);
        let items = placed(vec![code(), open("Taskmgr.exe", false), chrome()], HiddenPlaces::NONE, false, true, "taskmgr.exe");
        assert_eq!(names(&items), ["Code", "Chrome", "|", "RecycleBin", "Downloads", "Task Manager"], "one icon, where the place stood");
        assert!(matches!(items.last(), Some(DockItem::App(a)) if a.windows == [7]), "and it is the running app: a click brings its window");
        assert_eq!(names(&placed(vec![code(), open("taskmgr.exe", false)], HiddenPlaces::NONE, true, true, "taskmgr.exe")), ["Code", "|", "RecycleBin", "Downloads", "Task Manager"], "the line between pinned and running apps goes with it");
        assert_eq!(names(&placed(vec![open("taskmgr.exe", false)], HiddenPlaces::NONE, false, true, "taskmgr.exe")), ["RecycleBin", "Downloads", "Task Manager"], "no line with no app before it");
        assert_eq!(names(&placed(vec![open("taskmgr.exe", false)], HiddenPlaces::ALL, false, true, "taskmgr.exe")), ["Task Manager"]);
        assert_eq!(names(&placed(vec![code(), app("Task Manager", "taskmgr.exe", false)], HiddenPlaces::ALL, false, true, "taskmgr.exe")), ["Code", "|", "TaskManager"], "one used last and closed again is not offered twice");
        assert_eq!(names(&placed(vec![open("taskmgr.exe", true)], HiddenPlaces::ALL, false, true, "taskmgr.exe")), ["Task Manager", "|", "TaskManager"], "a pin stays where the user put it");
        assert_eq!(names(&placed(vec![open("argus-admin.exe", false)], HiddenPlaces::ALL, false, true, "argus.exe")), ["Task Manager"], "the copy it runs as administrator");
        assert_eq!(names(&placed(vec![open("argusview.exe", false)], HiddenPlaces::ALL, false, true, "argus.exe")), ["Task Manager", "|", "TaskManager"], "another program");
        assert_eq!(names(&placed(vec![open("taskmgr.exe", false)], HiddenPlaces::ALL, false, true, "hypertask.exe")), ["Task Manager", "|", "TaskManager"], "the place starts another program");
        assert_eq!(names(&placed(vec![code(), open("taskmgr.exe", false)], HiddenPlaces::ALL, false, false, "taskmgr.exe")), ["Code", "Task Manager"], "without the place it is an app like any other");
    }

    #[test]
    fn the_middle_island_follows_the_users_choices() {
        let items = || vec![app("Code", "code.exe", true), app("Chrome", "chrome.exe", false), app("Spotify", "spotify.exe", false), DockItem::Separator, DockItem::Place(Place::RecycleBin), DockItem::Place(Place::Downloads)];
        assert_eq!(names(&shape(items(), HiddenPlaces::NONE, "", false, false)), names(&items()), "nothing asked: as it was");
        assert_eq!(names(&shape(items(), HiddenPlaces::NONE, "", false, true)), ["Code", "Chrome", "Spotify", "|", "RecycleBin", "Downloads", "TaskManager"], "with Task Manager at the end");
        assert_eq!(names(&shape(items(), HiddenPlaces::ALL, "", false, true)), ["Code", "Chrome", "Spotify", "|", "TaskManager"], "Task Manager stays when both places are hidden, with its line");
        assert_eq!(names(&shape(items(), HiddenPlaces::ALL, "", false, false)), ["Code", "Chrome", "Spotify"], "no places, and no line before them");
        assert_eq!(names(&shape(items(), HiddenPlaces { recycle_bin: true, downloads: false }, "", false, false)), ["Code", "Chrome", "Spotify", "|", "Downloads"], "only the Recycle Bin hidden: Downloads and the line stay");
        assert_eq!(names(&shape(items(), HiddenPlaces { recycle_bin: false, downloads: true }, "", false, true)), ["Code", "Chrome", "Spotify", "|", "RecycleBin", "TaskManager"], "only Downloads hidden: Task Manager still follows the Recycle Bin");
        assert_eq!(names(&shape(items(), HiddenPlaces { recycle_bin: true, downloads: false }, "code; chrome; spotify", false, false)), ["Downloads"], "all apps ignored with one place left: no lone leading line");
        assert_eq!(names(&shape(items(), HiddenPlaces::ALL, "code; chrome; spotify", false, true)), ["TaskManager"], "all apps ignored and both places hidden: Task Manager alone, no lone leading line");
        assert_eq!(names(&shape(items(), HiddenPlaces::NONE, "chrome.exe; SPOTIFY", false, false)), ["Code", "|", "RecycleBin", "Downloads"], "by file name or by name");
        assert_eq!(names(&shape(items(), HiddenPlaces::ALL, "chrome", true, false)), ["Code", "|", "Spotify"], "a line between the pinned and the running");
        assert_eq!(names(&shape(items(), HiddenPlaces::ALL, "spotify, chrome", true, false)), ["Code"], "no running app left: no line");
        let store = || {
            vec![DockItem::App(DockApp {
                key: "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify".into(),
                name: "Spotify".into(),
                pinned: true,
                launch: Some(Launch::Packaged("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify".into())),
                icon: IconSource::Window(0),
                windows: Vec::new(),
                active: false,
            })]
        };
        assert!(shape(store(), HiddenPlaces::ALL, "Spotify.exe", false, false).is_empty(), "a Store app by the program name people know");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue 887: Windows keeps a picture for each state of the bin, and they are not the same one.
    #[test]
    fn the_recycle_bin_has_its_own_picture_for_full_and_for_empty() {
        let (full, empty) = (recycle_bin_icon(true), recycle_bin_icon(false));
        let (Some(IconSource::Resource { file: ff, index: fi }), Some(IconSource::Resource { file: ef, index: ei })) = (full, empty) else {
            panic!("no DefaultIcon for the bin's states");
        };
        assert!(ff.exists() && ef.exists(), "{ff:?} {ef:?}");
        assert!(!ff.to_string_lossy().contains('%'), "environment variables expanded");
        assert_ne!((&ff, fi), (&ef, ei));
        // and the picture itself comes from the file, not from the shell's icon cache
        let got = crate::dock::iconload::load_levels(&[IconSource::Resource { file: ff, index: fi }], &[64]).expect("the full bin's picture");
        assert_eq!(got.levels[0].width, 64);
    }

    fn task(hwnd: isize, exe: &str, id: Option<&str>) -> Task {
        Task { hwnd, title: format!("w{hwnd}"), pid: hwnd as u32, exe: Some(PathBuf::from(exe)), app_id: id.map(String::from), minimized: false, relaunch: None }
    }

    #[test]
    fn office_switching_modules_changes_the_source_on_the_same_window() {
        let mut t = task(7, r"C:\LibreOffice\program\soffice.bin", None);
        assert_eq!(office_module(std::slice::from_ref(&t), 7), None);
        for (name, file) in [("Writer", "swriter.exe"), ("Calc", "scalc.exe")] {
            t.title = format!("Untitled 1 - LibreOffice {name}");
            let expected = t.exe.as_ref().unwrap().with_file_name(file);
            assert_eq!(office_module(std::slice::from_ref(&t), 7), Some(IconSource::Resource { file: expected, index: 0 }));
        }
    }

    fn group(tasks: Vec<Task>) -> (String, Vec<Task>) {
        let k = tasks[0].group();
        (k, tasks)
    }

    fn pin(name: &str, exe: Option<&str>, id: Option<&str>) -> PinnedApp {
        PinnedApp {
            name: name.into(),
            aumid: id.map(|s| s.to_lowercase()),
            exe: exe.map(|s| s.to_lowercase()),
            launch: Launch::Link(PathBuf::from(format!(r"C:\pins\{name}.lnk"))),
            icon: IconSource::File(PathBuf::from(exe.unwrap_or("x.exe"))),
        }
    }

    #[test]
    fn a_running_program_takes_the_picture_its_start_menu_shortcut_was_given() {
        let mut items = merge_with(&[], vec![group(vec![task(1, r"C:\p\player.exe", None)]), group(vec![task(2, r"C:\o\other.exe", None)])], 0, |_| true, &|_| true);
        let chosen = IconSource::File(PathBuf::from(r"C:\Users\u\AppData\Roaming\player\icons\official.ico"));
        use_start_menu_icons(&mut items, |p| (p == Path::new(r"C:\p\player.exe")).then(|| chosen.clone()));
        let icons: Vec<IconSource> = items.iter().filter_map(|i| if let DockItem::App(a) = i { Some(a.icon.clone()) } else { None }).collect();
        assert_eq!(icons, vec![chosen, IconSource::File(PathBuf::from(r"C:\o\other.exe"))]);
    }

    #[test]
    fn own_app_icon_override_updates_rustyfiles_pin_even_with_stored_ico_and_restores_default() {
        let exe = PathBuf::from(r"C:\Users\u\AppData\Local\rustyfiles\current\rustyfiles.exe");
        let old_ico = PathBuf::from(r"C:\icons\old.ico");
        let new_ico = PathBuf::from(r"C:\icons\new.ico");
        let rf_pin = PinnedApp {
            name: "rustyfiles".into(),
            aumid: None,
            exe: Some(exe.to_string_lossy().to_lowercase()),
            launch: Launch::Exe { path: exe.clone(), args: String::new() },
            icon: IconSource::File(old_ico.clone()),
        };
        let other_pin = pin("Other", Some(r"C:\Apps\other.exe"), None);
        let mut items = merge_with(&[rf_pin, other_pin], Vec::new(), 0, |_| true, &|_| true);

        // Unset leaves stored icons alone
        apply_own_app_icon(&mut items, None);
        let first_icon = |items: &[DockItem]| items.iter().find_map(|i| if let DockItem::App(a) = i { Some(a.icon.clone()) } else { None }).unwrap();
        assert_eq!(first_icon(&items), IconSource::File(old_ico));

        // Choosing a new custom icon overrides rustyfiles' pin without touching other apps
        apply_own_app_icon(&mut items, Some(Some(IconSource::File(new_ico.clone()))));
        let icons: Vec<IconSource> = items.iter().filter_map(|i| if let DockItem::App(a) = i { Some(a.icon.clone()) } else { None }).collect();
        assert_eq!(icons, vec![IconSource::File(new_ico), IconSource::File(PathBuf::from(r"C:\Apps\other.exe"))]);

        // Clearing back to Default restores rustyfiles.exe's own icon
        apply_own_app_icon(&mut items, Some(None));
        assert_eq!(first_icon(&items), IconSource::File(exe));
    }

    #[test]
    fn running_apps_keep_the_order_they_were_first_seen_in_when_one_is_activated() {
        let keys = |g: &[(String, Vec<Task>)]| g.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>();
        let terminal = || group(vec![task(1, r"C:\t\terminal.exe", None)]);
        let discord = || group(vec![task(2, r"C:\d\discord.exe", None)]);
        let notepad = || group(vec![task(3, r"C:\n\notepad.exe", None)]);
        let mut seen = Vec::new();
        // first look: the Z order of that moment is the order
        let first = keep_order(&mut seen, vec![terminal(), discord()]);
        let order = keys(&first);
        // Discord is clicked: it is now first in Z order, and nothing moves
        assert_eq!(keys(&keep_order(&mut seen, vec![discord(), terminal()])), order);
        // a new app joins at the end, wherever it is in Z order
        let with_new = keep_order(&mut seen, vec![notepad(), discord(), terminal()]);
        assert_eq!(keys(&with_new)[..2], order[..]);
        assert_eq!(keys(&with_new).len(), 3);
        // the first app closes: the others close the gap in the same order; when it comes back it takes the end
        let without = keep_order(&mut seen, vec![notepad(), discord()]);
        assert_eq!(keys(&without), vec![order[1].clone(), keys(&with_new)[2].clone()]);
        let back = keep_order(&mut seen, vec![terminal(), notepad(), discord()]);
        assert_eq!(keys(&back)[2], order[0]);
        // the same list twice changes nothing; a group with no window is not remembered
        assert_eq!(keys(&keep_order(&mut seen, vec![discord(), terminal(), notepad()])), keys(&back));
        let mut empty_seen = Vec::new();
        keep_order(&mut empty_seen, vec![("x".to_string(), Vec::new())]);
        assert!(empty_seen.is_empty());
    }

    fn app_of(key: &str, launch: Option<Launch>, icon: IconSource) -> DockApp {
        DockApp { key: key.into(), name: "x".into(), pinned: false, launch, icon, windows: vec![1], active: false }
    }

    #[test]
    fn a_launcher_without_an_icon_does_not_hide_the_window_programs_icon() {
        let r = Relaunch { program: PathBuf::from(r"C:\apps\argus-launcher.exe"), args: String::new(), name: None, icon: None };
        let exe = PathBuf::from(r"C:\apps\argus-admin.exe");
        assert_eq!(relaunch_icon(&r, Some(&exe), |p| p == exe.as_path()), IconSource::File(exe.clone()), "a stub yields to the window's program");
        assert_eq!(relaunch_icon(&r, Some(&exe), |_| true), IconSource::File(r.program.clone()), "a launcher with its own icon still wins");
        assert_eq!(relaunch_icon(&r, None, |_| false), IconSource::File(r.program.clone()), "with no window program there is nothing better");
    }

    #[test]
    fn a_pin_to_an_iconless_launcher_uses_the_running_programs_icon() {
        let stub = r"C:\apps\argus-launcher.exe";
        let real = r"C:\apps\argus-admin.exe";
        let window = || {
            let mut t = task(7, real, Some("dev.argus.taskmanager"));
            t.relaunch = Some(Relaunch { program: PathBuf::from(stub), args: String::new(), name: None, icon: None });
            t
        };
        let pins = vec![pin("Argus", Some(stub), None)];
        let items = merge_with(&pins, vec![group(vec![window()])], 0, |p| !p.to_string_lossy().contains("launcher"), &|_| true);
        assert_eq!(apps(&items)[0].icon, IconSource::File(PathBuf::from(real)), "a pinned stub yields to the window's program");
        let items = merge_with(&pins, vec![group(vec![window()])], 0, |_| true, &|_| true);
        assert_eq!(apps(&items)[0].icon, IconSource::File(PathBuf::from(stub)), "a launcher with its own icon keeps the pin's");
    }

    #[test]
    fn a_jump_list_is_looked_up_by_the_packaged_id_and_the_program_whichever_the_app_has() {
        let exe = PathBuf::from(r"C:\a\Code.exe");
        // a classic program started from its file
        let (aumid, found) = jump_identity(&app_of(r"c:\a\code.exe", Some(Launch::Exe { path: exe.clone(), args: String::new() }), IconSource::Window(1)));
        assert_eq!((aumid, found), (None, Some(exe.clone())));
        // a packaged app: its id, and no program
        let (aumid, found) = jump_identity(&app_of("microsoft.paint_8wekyb3d8bbwe!app", Some(Launch::Packaged("Microsoft.Paint_8wekyb3d8bbwe!App".into())), IconSource::Window(1)));
        assert_eq!((aumid.as_deref(), found), (Some("Microsoft.Paint_8wekyb3d8bbwe!App"), None));
        // a running app whose launch is not known: the id from its key, the program from an icon that is an .exe (not from any other file)
        let (aumid, found) = jump_identity(&app_of("vendor.app_abc!main", None, IconSource::File(exe.clone())));
        assert_eq!((aumid.as_deref(), found), (Some("vendor.app_abc!main"), Some(exe)));
        let (aumid, found) = jump_identity(&app_of("pid:42", None, IconSource::File(PathBuf::from(r"C:\a\doc.txt"))));
        assert_eq!((aumid, found), (None, None));
    }

    fn apps(items: &[DockItem]) -> Vec<&DockApp> {
        items.iter().filter_map(|i| if let DockItem::App(a) = i { Some(a) } else { None }).collect()
    }

    #[test]
    fn only_a_non_minimized_foreground_window_gets_the_wide_mark() {
        let exe = r"C:\d\discord.exe";
        for pins in [vec![], vec![pin("Discord", Some(exe), None)]] {
            let mut first = task(10, exe, None);
            first.minimized = true;
            for (foreground, minimized, active) in [(0, false, false), (99, false, false), (11, false, true), (10, true, false), (10, false, false)] {
                let mut second = task(11, exe, None);
                second.minimized = minimized;
                let items = merge_with(&pins, vec![group(vec![first.clone(), second])], foreground, |_| true, &|_| false);
                let a = apps(&items);
                assert_eq!(a.len(), 1);
                assert_eq!(a[0].windows, vec![10, 11]);
                assert_eq!(a[0].active, active, "foreground {foreground}, second minimized {minimized}");
            }
        }
    }

    #[test]
    fn pinned_first_in_their_order_then_the_other_running_apps_then_the_places() {
        let pins = vec![pin("Chrome", Some(r"C:\a\chrome.exe"), None), pin("Code", Some(r"C:\b\code.exe"), Some("Microsoft.VisualStudioCode")), pin("Paint", Some(r"C:\c\mspaint.exe"), None)];
        let groups = vec![
            group(vec![task(10, r"C:\z\notepad.exe", None)]),
            group(vec![task(11, r"C:\b\code.exe", Some("Microsoft.VisualStudioCode")), task(12, r"C:\b\code.exe", Some("Microsoft.VisualStudioCode"))]),
            group(vec![task(13, r"C:\a\Chrome.exe", None)]),
            group(vec![task(14, r"C:\y\other.exe", None)]),
        ];
        let items = merge(&pins, groups, 12);
        let a = apps(&items);
        assert_eq!(a.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), vec!["Chrome", "Code", "Paint", "Notepad", "Other"]);
        assert_eq!(a.iter().map(|a| a.pinned).collect::<Vec<_>>(), vec![true, true, true, false, false]);
        assert_eq!(a[0].windows, vec![13]);
        assert_eq!(a[1].windows, vec![11, 12]);
        assert!(a[2].windows.is_empty(), "Paint is pinned and not running");
        assert!(a[1].active && !a[0].active && !a[3].active);
        assert_eq!(items[5], DockItem::Separator);
        assert_eq!(items[6], DockItem::Place(Place::RecycleBin));
        assert_eq!(items[7], DockItem::Place(Place::Downloads));
        assert_eq!(items.len(), 8);
    }

    #[test]
    fn the_control_panel_is_not_file_explorer() {
        let explorer = r"C:\Windows\explorer.exe";
        let items = merge(&[], vec![group(vec![task(1, explorer, Some("Microsoft.Windows.ControlPanel"))]), group(vec![task(2, explorer, None)])], 0);
        let apps: Vec<&DockApp> = items.iter().filter_map(|i| if let DockItem::App(a) = i { Some(a) } else { None }).collect();
        assert_eq!(apps[0].icon, IconSource::Shell("shell:ControlPanelFolder".into()));
        assert_eq!(apps[0].name, "w1", "the window's title, not \"Explorer\"");
        assert_eq!(apps[1].icon, IconSource::File(PathBuf::from(explorer)), "a folder window stays File Explorer");
    }

    #[test]
    fn a_running_group_is_taken_by_one_pin_only() {
        // two pins of the same program (two profiles): the first takes the windows, the second is just a launcher
        let pins = vec![pin("Chrome", Some(r"C:\a\chrome.exe"), None), pin("Chrome (work)", Some(r"C:\a\chrome.exe"), None)];
        let items = merge(&pins, vec![group(vec![task(1, r"C:\a\chrome.exe", None)])], 0);
        let a = apps(&items);
        assert_eq!(a.len(), 2);
        assert_eq!(a[0].windows, vec![1]);
        assert!(a[1].windows.is_empty());
    }

    #[test]
    fn a_window_goes_to_the_pin_with_its_id_before_another_pin_of_the_same_program() {
        const SUITE: &str = r"C:\a\suite.exe";
        let pins = vec![pin("Draw", Some(SUITE), None), pin("Steel", Some(SUITE), Some("Suite.Steel"))];
        let steel = || group(vec![task(1, SUITE, Some("Suite.Steel"))]);
        let windows = |groups| apps(&merge(&pins, groups, 0)).iter().map(|a| a.windows.clone()).collect::<Vec<_>>();
        assert_eq!(windows(vec![steel()]), vec![vec![], vec![1]]);
        assert_eq!(windows(vec![steel(), group(vec![task(2, SUITE, Some("Suite.Draw"))])]), vec![vec![2], vec![1]]);
    }

    #[test]
    fn a_pin_matches_by_app_id_then_by_program() {
        let t = |exe: &str, id: Option<&str>| vec![task(1, exe, id)];
        let p = pin("X", Some(r"C:\x\x.exe"), Some("Vendor.X"));
        assert!(pin_matches(&p, "vendor.x", &t(r"C:\other.exe", Some("Vendor.X"))), "same app id");
        assert!(pin_matches(&p, "something.else", &t(r"C:\X\x.exe", Some("Something.Else"))), "the window names itself differently: same program");
        assert!(!pin_matches(&p, "vendor.y", &t(r"C:\y\y.exe", Some("Vendor.Y"))));
        let no_exe = pin("Store app", None, Some("Pkg_abc!App"));
        assert!(pin_matches(&no_exe, "pkg_abc!app", &[]));
        assert!(!pin_matches(&no_exe, r"c:\x\x.exe", &t(r"C:\x\x.exe", None)));
        // a pin with a program path equal to the group key (a window without an app id)
        let q = pin("Q", Some(r"C:\q\q.exe"), None);
        assert!(pin_matches(&q, r"c:\q\q.exe", &t(r"C:\q\q.exe", None)));
    }

    #[test]
    fn a_window_that_names_what_starts_it_again_is_that_program() {
        use crate::tasklist::relaunch_of;
        // Steam: the window is the helper's, it names steam.exe
        let mut w = task(7, "C:/Steam/bin/cef/steamwebhelper.exe", Some("Valve.Steam.Client"));
        w.relaunch = relaunch_of(r#""C:/Steam/steam.exe" -foreground"#, Some("@C:/Steam/steam.exe,-1".into()));
        let items = merge(&[], vec![group(vec![w.clone()])], 0);
        let DockItem::App(a) = &items[0] else { panic!("an app") };
        assert_eq!(a.launch, Some(Launch::Exe { path: PathBuf::from("C:/Steam/steam.exe"), args: "-foreground".into() }));
        assert_eq!(a.name, "Steam", "named after what is started, not after the helper");
        let chosen = |has_icon: fn(&Path) -> bool| running_app_with("valve.steam.client", &[w.clone()], 0, has_icon, &|_| true).icon;
        assert_eq!(chosen(|_| true), IconSource::File(PathBuf::from("C:/Steam/steam.exe")), "a launcher with an icon still supplies it");
        assert_eq!(chosen(|_| false), IconSource::File(PathBuf::from("C:/Steam/bin/cef/steamwebhelper.exe")), "a stub without one does not");
        // a pin of steam.exe (Steam's own shortcut) takes that window: not a pin and a second, running Steam
        let steam = pin("Steam", Some("c:/steam/steam.exe"), None);
        assert!(pin_matches(&steam, "valve.steam.client", &[w.clone()]));
        let other = pin("Other", Some("c:/o/o.exe"), None);
        assert!(!pin_matches(&other, "valve.steam.client", &[w]));
    }

    #[test]
    fn packaged_apps_start_by_their_id_and_others_by_their_program() {
        let items = merge(
            &[],
            vec![
                group(vec![task(1, r"C:\Windows\System32\ApplicationFrameHost.exe", Some("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"))]),
                group(vec![task(2, r"C:\p\chrome.exe", Some("Chrome"))]),
            ],
            0,
        );
        let a = apps(&items);
        assert_eq!(a[0].launch, Some(Launch::Packaged("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into())));
        assert_eq!(a[0].icon, IconSource::Packaged("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into()));
        assert_eq!(a[1].launch, Some(Launch::Exe { path: PathBuf::from(r"C:\p\chrome.exe"), args: String::new() }));
        assert_eq!(a[1].icon, IconSource::File(PathBuf::from(r"C:\p\chrome.exe")));
        assert_eq!(a[1].name, "Chrome");
    }

    #[test]
    fn a_program_nobody_can_name_still_gets_a_button() {
        let t = Task { hwnd: 5, title: "Secret".into(), pid: 9, exe: None, app_id: None, minimized: false, relaunch: None };
        let items = merge(&[], vec![group(vec![t])], 0);
        let a = apps(&items);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].launch, None);
        assert_eq!(a[0].icon, IconSource::Window(5));
        assert_eq!(a[0].name, "Secret");
        assert_eq!(a[0].key, "pid:9");
    }

    #[test]
    fn a_web_app_and_its_browser_keep_their_own_windows() {
        const CHROME: &str = r"C:\Program Files\Google\Chrome\Application\chrome.exe";
        let browser = pin("Chrome", Some(CHROME), Some("Chrome"));
        let web = pin("NotebookLM", Some(r"C:\Program Files\Google\Chrome\Application\chrome_proxy.exe"), Some("Chrome._crx_abcdefghijklmnop"));
        let app_window = task(1, CHROME, Some("Chrome._crx_abcdefghijklmnop"));
        let tab = task(2, CHROME, Some("Chrome"));
        // the web app's window goes to its own pin, though the browser's pin comes first and runs the same program
        let items = merge(&[browser.clone(), web.clone()], vec![group(vec![tab.clone()]), group(vec![app_window])], 0);
        let windows = |i: usize| match &items[i] {
            DockItem::App(a) => a.windows.clone(),
            _ => panic!("not an app"),
        };
        assert_eq!(windows(0), vec![2], "the browser has its own window only");
        assert_eq!(windows(1), vec![1], "the web app has its window");
        // the web app closed: its pin does not take the browser's window
        let items = merge(&[web, browser], vec![group(vec![tab])], 0);
        assert!(matches!(&items[0], DockItem::App(a) if a.windows.is_empty()));
        assert!(matches!(&items[1], DockItem::App(a) if a.windows == vec![2]));
    }

    #[test]
    fn a_firefox_site_and_its_browser_keep_their_own_windows() {
        const FIREFOX: &str = r"C:\Program Files\Mozilla Firefox\firefox.exe";
        const SITE: &str = "123e4567-e89b-12d3-a456-426614174000";
        let browser = pin("Firefox", Some(FIREFOX), Some("308046B0AF4A39CB"));
        let site = pin("eBay", Some(FIREFOX), Some(SITE));
        let site_window = task(1, FIREFOX, Some(SITE));
        let tab = task(2, FIREFOX, Some("308046B0AF4A39CB"));
        // the packaged form of the site id is a site of its own too
        let packaged = "mozilla.firefox_n80bbvh6b1yt2!app:taskbartab-123e4567-e89b-12d3-a456-426614174000";
        assert!(!pin_matches(&browser, packaged, &[task(3, FIREFOX, Some(packaged))]));
        // the site window goes to its own pin though the browser pin comes first and runs the same program (issue 2687)
        let items = merge(&[browser.clone(), site.clone()], vec![group(vec![site_window]), group(vec![tab.clone()])], 0);
        let windows = |i: usize| match &items[i] {
            DockItem::App(a) => a.windows.clone(),
            _ => panic!("not an app"),
        };
        assert_eq!(windows(0), vec![2], "the browser has its own window only");
        assert_eq!(windows(1), vec![1], "the site has its window");
        // the site closed: its pin does not take the browser window
        let items = merge(&[site, browser], vec![group(vec![tab])], 0);
        assert!(matches!(&items[0], DockItem::App(a) if a.windows.is_empty()));
        assert!(matches!(&items[1], DockItem::App(a) if a.windows == vec![2]));
    }

    #[test]
    fn firefox_private_windows_stand_beside_the_browsers_pin() {
        const FIREFOX: &str = r"C:\Program Files\Mozilla Firefox\firefox.exe";
        const PRIVATE: &str = "308046B0AF4A39CB;PrivateBrowsingAUMID";
        let normal = task(1, FIREFOX, Some("308046B0AF4A39CB"));
        let private = task(2, FIREFOX, Some(PRIVATE));
        // a pin with the browser's id, and one that knows the program only
        for id in [Some("308046B0AF4A39CB"), None] {
            let browser = pin("Firefox", Some(FIREFOX), id);
            let items = merge(&[browser], vec![group(vec![normal.clone()]), group(vec![private.clone()])], 0);
            let apps: Vec<_> = items.iter().filter_map(|i| if let DockItem::App(a) = i { Some(a.windows.clone()) } else { None }).collect();
            assert_eq!(apps, vec![vec![1], vec![2]], "pin id {id:?}");
        }
        // a pin of the private window takes the private window, not the browser's
        let own = pin("Private Browsing", Some(FIREFOX), Some(PRIVATE));
        assert!(pin_matches(&own, &private.group(), &[private.clone()]));
        assert!(!pin_matches(&own, &normal.group(), &[normal]));
        // the Store edition: one publisher and one program for both
        let store = "Mozilla.Firefox_n80bbvh6b1yt2!App";
        let store_private = task(3, FIREFOX, Some("Mozilla.Firefox_n80bbvh6b1yt2!App;PrivateBrowsingAUMID"));
        assert!(!pin_matches(&pin("Firefox", Some(FIREFOX), Some(store)), &store_private.group(), &[store_private]));
    }

    const WATERFOX: &str = r"C:\Program Files\Waterfox\waterfox.exe";
    const WATERFOX_SITE: &str = "123e4567-e89b-12d3-a456-426614174000";

    #[test]
    fn a_site_of_a_browser_built_on_firefox_and_its_browser_keep_their_own_windows() {
        let browser = pin("Waterfox", Some(WATERFOX), Some("0123456789ABCDEF"));
        let site = pin("Example", Some(WATERFOX), Some(WATERFOX_SITE));
        let site_window = [task(1, WATERFOX, Some(WATERFOX_SITE))];
        let tab = [task(2, WATERFOX, Some("0123456789ABCDEF"))];
        let matches = |pin: &PinnedApp, window: &[Task], mozilla: bool| pin_matches_with(pin, &window[0].group(), window, |_| mozilla);
        // each pin has its own window only, so neither order of the pins and neither one being closed gives a window away
        assert!(matches(&site, &site_window, true) && matches(&browser, &tab, true));
        assert!(!matches(&site, &tab, true), "the site closed: its pin does not take the browser window");
        assert!(!matches(&browser, &site_window, true), "the browser closed: its pin does not take the site window");
        // a browser pin without an id (a portable copy) keeps the browser's windows and leaves the site's alone
        let plain = pin("Waterfox", Some(WATERFOX), None);
        assert!(matches(&plain, &tab, true) && !matches(&plain, &site_window, true));
        // not a Firefox window: a program that names itself with a UUID stays with the pin of its program
        assert!(matches(&plain, &site_window, false) && matches(&site, &tab, false));
    }

    #[test]
    fn a_running_site_of_a_browser_built_on_firefox_is_its_start_menu_shortcut() {
        use crate::dock::linkicon::{LinkIcon, StartMenuShortcut};
        const SAME_NAME: &str = "223e4567-e89b-12d3-a456-426614174000";
        const OLD: &str = "323e4567-e89b-12d3-a456-426614174000";
        const BARE: &str = "423e4567-e89b-12d3-a456-426614174000";
        // the Start menu: the site, and the same site made in another browser (the same name in another folder, its own id)
        let shortcut = |id: &str| {
            let folder = match id {
                WATERFOX_SITE => "Waterfox Web Apps",
                SAME_NAME => "Firefox Web Apps",
                _ => return None,
            };
            let icon = Some(LinkIcon { file: PathBuf::from(format!(r"C:\icons\{id}.ico")), index: 0 });
            Some((PathBuf::from(format!(r"C:\Start\{folder}\Example.lnk")), StartMenuShortcut { target: WATERFOX.into(), name: "Example".into(), icon, has_arguments: true }))
        };
        let browser = pin("Waterfox", Some(WATERFOX), Some("0123456789ABCDEF"));
        // a pin of a site saved as "start by id" (made by an earlier version, or by hand)
        let old = PinnedApp { name: "Old".into(), aumid: Some(OLD.into()), exe: None, launch: Launch::Packaged(OLD.into()), icon: IconSource::Packaged(OLD.into()) };
        let window = |hwnd, id| group(vec![task(hwnd, WATERFOX, Some(id))]);
        let groups = vec![window(1, "0123456789ABCDEF"), window(2, OLD), window(3, WATERFOX_SITE), window(4, SAME_NAME), window(5, BARE)];
        let mut items = merge_with(&[browser, old.clone()], groups, 0, |_| true, &|_| true);
        use_site_shortcuts(&mut items, shortcut);
        let a = apps(&items);
        assert_eq!((a[0].name.as_str(), &a[0].windows), ("Waterfox", &vec![1]), "the browser's pin is untouched");
        assert_eq!((a[1].name.as_str(), a[1].launch.as_ref(), &a[1].icon, &a[1].windows), ("Old", Some(&old.launch), &old.icon, &vec![2]), "a pin keeps what it was given, and its window");
        // the window says neither a name nor what starts it: its shortcut has both, and the site's picture
        let link = |folder: &str| Some(Launch::Link(PathBuf::from(format!(r"C:\Start\{folder}\Example.lnk"))));
        assert_eq!((a[2].name.as_str(), &a[2].launch, &a[2].icon), ("Example", &link("Waterfox Web Apps"), &IconSource::File(format!(r"C:\icons\{WATERFOX_SITE}.ico").into())));
        assert_eq!((a[3].name.as_str(), &a[3].launch), ("Example", &link("Firefox Web Apps")), "the same name, its own shortcut");
        assert_eq!(a[4].launch, Some(Launch::Exe { path: WATERFOX.into(), args: String::new() }), "no shortcut with its id: the browser's window, as before");
        // pinned from the dock, each is its own pin by its id, beside the pin saved the old way
        let pins: Vec<PinnedApp> = [a[2], a[3]].iter().map(|app| crate::dock::ownpins::pin_from_app(app).unwrap().to_pinned()).chain([old]).collect();
        assert_eq!(pins.iter().map(|p| (p.aumid.as_deref(), p.exe.as_deref())).collect::<Vec<_>>(), [(Some(WATERFOX_SITE), None), (Some(SAME_NAME), None), (Some(OLD), None)]);
        let idle = merge_with(&pins, vec![window(1, "0123456789ABCDEF"), window(3, WATERFOX_SITE)], 0, |_| true, &|_| true);
        assert_eq!(apps(&idle).iter().map(|a| a.windows.clone()).collect::<Vec<_>>(), [vec![3], vec![], vec![], vec![1]], "only its own window, never the browser's");
    }

    #[test]
    fn a_store_app_hosted_by_edge_keeps_its_own_place() {
        const EDGE: &str = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe";
        const PRIME: &str = "AmazonVideo.PrimeVideo_pwbj9vvecjh7j!App";
        let edge = pin("Microsoft Edge", Some(EDGE), Some("msedge"));
        let prime = pin("Prime Video", Some(EDGE), Some(PRIME));
        let prime_window = task(1, EDGE, Some(PRIME));
        let edge_window = task(2, EDGE, Some("msedge"));
        let items = merge(&[edge.clone(), prime.clone()], vec![group(vec![prime_window.clone()]), group(vec![edge_window.clone()])], 0);
        let a = apps(&items);
        assert_eq!(a.len(), 2);
        assert_eq!(a[0].windows, vec![2], "Edge keeps its own window");
        assert_eq!(a[1].windows, vec![1], "the Store app has its window");
        let items = merge(&[edge], vec![group(vec![prime_window])], 0);
        let a = apps(&items);
        assert_eq!(a.len(), 2, "the Store app stands on its own when only Edge is pinned");
        assert!(a[0].windows.is_empty(), "the Edge pin stays empty");
        assert_eq!(a[1].windows, vec![1]);
        let items = merge(&[prime], vec![group(vec![edge_window])], 0);
        let a = apps(&items);
        assert_eq!(a.len(), 2, "Edge stands on its own when only the Store app is pinned");
        assert!(a[0].windows.is_empty(), "the Store app pin stays empty");
        assert_eq!(a[1].windows, vec![2]);
    }

    #[test]
    fn a_pinned_store_app_takes_its_window_under_another_id_of_the_same_package() {
        // Issue 2524: ChatGPT pinned shows no running mark and a second ChatGPT icon stands apart. Its pinned shortcut and its
        // running window name two entries of one package (the package renamed when the app was unified under OpenAI.Codex), so the
        // ids differ and, since #2400, the shared program could not join them either: the same package is the same app.
        const CHATGPT_EXE: &str = r"C:\Program Files\WindowsApps\OpenAI.Codex_26.1201.5006.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe";
        const PINNED: &str = "OpenAI.ChatGPT_2p2nqsd0c76g0!ChatGPT";
        const RUNNING: &str = "OpenAI.Codex_2p2nqsd0c76g0!App";
        let chatgpt = pin("ChatGPT", Some(CHATGPT_EXE), Some(PINNED));
        let window = task(1, CHATGPT_EXE, Some(RUNNING));
        assert!(pin_matches(&chatgpt, &window.group(), std::slice::from_ref(&window)), "another entry of the same package is this app");
        let items = merge(&[chatgpt.clone()], vec![group(vec![window])], 0);
        let a = apps(&items);
        assert_eq!(a.len(), 1, "one ChatGPT, not a pin and a second icon");
        assert_eq!(a[0].windows, vec![1], "the pin carries the running mark");
        assert!(a[0].pinned && a[0].running());
        // another package on the same program is still another app (issue 2391's rule is untouched)
        let other_window = task(2, CHATGPT_EXE, Some("AmazonVideo.PrimeVideo_pwbj9vvecjh7j!App"));
        assert!(!pin_matches(&chatgpt, &other_window.group(), std::slice::from_ref(&other_window)), "a different package never joins by program");
        // and a window naming no package id at all still does not join a packaged pin by program
        let plain_window = task(3, CHATGPT_EXE, None);
        assert!(!pin_matches(&chatgpt, &plain_window.group(), std::slice::from_ref(&plain_window)), "no package on the window: the host program alone is not this app");
    }

    #[test]
    fn two_of_microsofts_own_apps_on_one_program_stay_apart() {
        // Issue 2522: OneNote showed Sticky Notes' picture in the Dock. Both are Microsoft's packages (one publisher id) and the new
        // Sticky Notes runs in OneNote's program, so the same-publisher rule of issue 2524 joined OneNote's window to the Sticky Notes pin.
        const ONENOTE: &str = r"C:\Program Files\WindowsApps\Microsoft.Office.OneNote_16001.18000.0_x64__8wekyb3d8bbwe\onenote.exe";
        let sticky = pin("Sticky Notes", Some(ONENOTE), Some("Microsoft.MicrosoftStickyNotes_8wekyb3d8bbwe!App"));
        let window = task(1, ONENOTE, Some("Microsoft.Office.OneNote_8wekyb3d8bbwe!microsoft.onenoteim"));
        assert!(!pin_matches(&sticky, &window.group(), std::slice::from_ref(&window)), "OneNote is not Sticky Notes");
        let items = merge(&[sticky], vec![group(vec![window])], 0);
        assert_eq!(apps(&items).len(), 2, "the pin and OneNote's own icon");
    }

    #[test]
    fn an_installed_site_whose_window_names_no_command_is_known_by_its_id() {
        // Measured: Chrome's "Orbit" app window sets its AppUserModelID only (no relaunch command, name or icon). By its program it
        // was "Chrome" with Chrome's icon; the shell's apps folder knows the id from the app's Start menu shortcut.
        const CHROME: &str = r"C:\Program Files\Google\Chrome\Application\chrome.exe";
        const ID: &str = "Chrome._crx_nmdapfmgcgajkdlodpddjgclnn";
        let window = task(7, CHROME, Some(ID));
        let items = merge_with(&[], vec![group(vec![window.clone()])], 0, |_| true, &|_| true);
        let a = apps(&items)[0].clone();
        assert_eq!(a.icon, IconSource::Packaged(ID.into()));
        assert_eq!(a.launch, Some(Launch::Packaged(ID.into())));
        // pinned from the dock, it is that app, not the browser
        let pinned = crate::dock::ownpins::pin_from_app(&a).unwrap().to_pinned();
        assert!(pin_matches(&pinned, &window.group(), std::slice::from_ref(&window)));
        let tab = task(8, CHROME, Some("Chrome"));
        // the site's shortcut removed: the shell knows no such id, and the window is the browser's as before
        let gone = merge_with(&[], vec![group(vec![window.clone()])], 0, |_| true, &|_| false);
        assert_eq!(apps(&gone)[0].icon, IconSource::File(CHROME.into()));
        assert!(!pin_matches(&pinned, &tab.group(), std::slice::from_ref(&tab)));
    }

    #[test]
    fn no_pins_no_windows_leaves_the_places_alone() {
        // (no app: nothing for the separator to separate, issue 160)
        let items = merge(&[], vec![], 0);
        assert_eq!(items, vec![DockItem::Place(Place::RecycleBin), DockItem::Place(Place::Downloads)]);
    }

    #[test]
    fn click_decision() {
        assert_eq!(click_action(&[], 7, false, false), ClickAction::Start, "not running: start it");
        assert_eq!(click_action(&[3, 4], 9, false, false), ClickAction::Raise(3), "running, not in front: its last used window");
        assert_eq!(click_action(&[3, 4], 4, false, false), ClickAction::Minimize(4), "in front: minimise the one in front");
        assert_eq!(click_action(&[3, 4], 3, false, false), ClickAction::Minimize(3));
        assert_eq!(click_action(&[3], 0, false, false), ClickAction::Raise(3), "nothing in front at all");
        assert_eq!(middle_click_action(), ClickAction::Start, "middle click: another instance");
    }

    #[test]
    fn clicks_go_through_all_windows_of_the_app_in_front() {
        let mut windows = vec![3, 4, 5];
        let mut shown = Vec::new();
        for _ in 0..4 {
            let ClickAction::Raise(w) = click_action(&windows, windows[0], false, true) else { panic!("a window is raised") };
            // (what `mru::used` does when the window comes to the front)
            windows.retain(|&o| o != w);
            windows.insert(0, w);
            shown.push(w);
        }
        assert_eq!(shown, [5, 4, 3, 5]);
        assert_eq!(click_action(&[3, 4], 9, false, true), ClickAction::Raise(3), "not in front: its last used window");
        assert_eq!(click_action(&[3, 4], 3, true, true), ClickAction::Raise(3), "the minimised window that is still in front");
        assert_eq!(click_action(&[3], 3, false, true), ClickAction::Minimize(3), "no other window");
        assert_eq!(click_action(&[], 7, false, true), ClickAction::Start);
    }

    #[test]
    fn middle_click_decision() {
        use IconMiddleClick::*;
        assert_eq!(icon_middle_click(true, true), CloseLast);
        assert_eq!(icon_middle_click(true, false), NewInstance, "the switch off: another instance, as before");
        assert_eq!(icon_middle_click(false, true), NewInstance, "nothing runs: nothing to close");
    }

    /// WPS Office's document window stays the foreground window while minimised; a click must restore it, not minimise it again.
    #[test]
    fn a_minimised_window_that_is_still_in_front_is_restored_by_the_click() {
        assert_eq!(click_action(&[3, 4], 3, true, false), ClickAction::Raise(3), "the window in front is the minimised one");
        assert_eq!(click_action(&[3, 4], 4, true, false), ClickAction::Raise(4), "whichever of its windows it is");
        assert_eq!(click_action(&[3], 0, true, false), ClickAction::Raise(3), "another window in front: its last used one, as before");
    }

    // The shapes below are what this machine has: the taskbar pins Telegram and Spotify by package id; their windows set no id of their
    // own, their processes' packages carry it (`identity::process_aumid`); WhatsApp is running and not pinned.
    const TELEGRAM: &str = "TelegramMessengerLLP.TelegramDesktop_t4vj0pshhgkwm!Telegram.TelegramDesktop.Store";
    const SPOTIFY: &str = "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify";
    const WHATSAPP: &str = "5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App";

    fn packaged_pin(name: &str, id: &str) -> PinnedApp {
        PinnedApp { name: name.into(), aumid: Some(id.to_lowercase()), exe: None, launch: Launch::Packaged(id.into()), icon: IconSource::Packaged(id.into()) }
    }

    #[test]
    fn a_packaged_app_is_one_item_whether_pinned_or_not() {
        let pins = vec![packaged_pin("Telegram Desktop", TELEGRAM), packaged_pin("Spotify", SPOTIFY)];
        let tasks = vec![
            task(10, r"C:\Program Files\WindowsApps\telegrammessengerllp.telegramdesktop_7.3.3.0_x64__t4vj0pshhgkwm\telegram.exe", None),
            task(11, r"C:\Program Files\WindowsApps\spotifyab.spotifymusic_1.308.620.0_x64__zpdnekdrzrea0\spotify.exe", None),
            task(12, r"C:\Program Files\WindowsApps\5319275a.whatsappdesktop_2.2642.101.0_x64__cv1g1gvanyjgm\whatsapp.root.exe", None),
        ];
        let ids = |pid: u32| match pid {
            10 => Some(TELEGRAM.to_string()),
            11 => Some(SPOTIFY.to_string()),
            12 => Some(WHATSAPP.to_string()),
            _ => None,
        };
        let items = merge(&pins, crate::tasklist::grouped(super::super::identity::with_process_ids(tasks, ids)), 0);
        let a = apps(&items);
        assert_eq!(a.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), vec!["Telegram Desktop", "Spotify", "Whatsapp.root"], "no second Telegram or Spotify");
        assert_eq!(a[0].windows, vec![10]);
        assert_eq!(a[1].windows, vec![11]);
        assert!(a[0].pinned && a[1].pinned && !a[2].pinned);
        // WhatsApp's icon is its package's logo, not the picture of an exe the shell cannot open
        assert_eq!(a[2].icon, IconSource::Packaged(WHATSAPP.into()));
        assert_eq!(a[2].launch, Some(Launch::Packaged(WHATSAPP.into())));
        // the same windows WITHOUT the process ids are the bug that was seen: two items for each app
        let tasks = vec![task(10, r"C:\Program Files\WindowsApps\telegrammessengerllp.telegramdesktop_7.3.3.0_x64__t4vj0pshhgkwm\telegram.exe", None)];
        let items = merge(&pins[..1], crate::tasklist::grouped(tasks), 0);
        assert_eq!(apps(&items).len(), 2, "the id is what lets the pin and the window meet");
    }

    #[test]
    fn a_pin_and_a_window_that_name_the_same_id_in_other_case_still_meet() {
        let p = packaged_pin("Spotify", SPOTIFY);
        assert!(pin_matches(&p, &SPOTIFY.to_lowercase(), &[]));
        assert!(!pin_matches(&p, &TELEGRAM.to_lowercase(), &[]), "another package");
        assert!(!pin_matches(&p, "spotifyab.spotifymusic_zpdnekdrzrea0!other", &[]), "another app of the same package is another app");
    }

    #[test]
    fn the_icon_chain_tries_the_app_then_its_windows_then_its_package() {
        let t = |h: isize| task(h, r"C:\x\a.exe", None);
        let app = |a: Vec<DockItem>| match a.into_iter().next() {
            Some(DockItem::App(a)) => a,
            _ => panic!("an app"),
        };
        // a plain program: its icon, then up to three of its windows
        let plain = app(merge(&[], vec![group(vec![t(1), t(2), t(3), t(4)])], 0));
        assert_eq!(plain.icon_chain(), vec![IconSource::File(PathBuf::from(r"C:\x\a.exe")), IconSource::Window(1), IconSource::Window(2), IconSource::Window(3)]);
        // a packaged app: its logo is the app's own icon, so it is not asked for twice
        let pk = app(merge(&[], vec![group(vec![task(9, r"C:\p\telegram.exe", Some(TELEGRAM))])], 0));
        assert_eq!(pk.icon_chain(), vec![IconSource::Packaged(TELEGRAM.into()), IconSource::Window(9)]);
        // a pinned program that is not running: only its own icon
        let idle = app(merge(&[pin("Idle", Some(r"C:\i\i.exe"), None)], vec![], 0));
        assert_eq!(idle.icon_chain().len(), 1);
        // a pin with a program path whose windows can supply what the shell cannot: its package logo comes last
        let mut packaged_pin_running = app(merge(&[pin("P", Some(r"C:\i\i.exe"), Some("Pkg.Name_abcdefghijklm!App"))], vec![group(vec![t(5)])], 0));
        packaged_pin_running.windows = vec![5];
        assert_eq!(packaged_pin_running.icon_chain().last(), Some(&IconSource::Packaged("pkg.name_abcdefghijklm!app".into())));
        // ... but a picture the user gave the pin is never replaced by the package logo (issue 785)
        packaged_pin_running.icon = IconSource::File(PathBuf::from(r"C:\icons\mine.ico"));
        assert!(!packaged_pin_running.icon_chain().iter().any(|s| matches!(s, IconSource::Packaged(_))));
    }

    #[test]
    fn a_pin_with_a_picture_of_its_own_keeps_it_while_the_app_runs() {
        // issue 785: the .ico has no icon resources; the merge must not take it for a file without an icon
        let mut p = pin("Firefox", Some(r"C:\f\firefox.exe"), None);
        p.icon = IconSource::File(PathBuf::from(r"C:\icons\fox.ico"));
        let picture_is_an_icon = |f: &Path| super::super::iconload::is_picture_file(f);
        let items = merge_with(&[p], vec![group(vec![task(7, r"C:\f\firefox.exe", None)])], 0, picture_is_an_icon, &|_| true);
        match items.into_iter().next() {
            Some(DockItem::App(a)) => assert_eq!(a.icon, IconSource::File(PathBuf::from(r"C:\icons\fox.ico"))),
            _ => panic!("an app"),
        }
        assert!(super::super::iconload::is_picture_file(Path::new(r"C:\a\B.ICO")));
        assert!(!super::super::iconload::is_picture_file(Path::new(r"C:\a\b.exe")));
    }

    #[test]
    fn packaged_ids_are_recognised() {
        assert!(looks_packaged("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"));
        assert!(looks_packaged("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"));
        assert!(!looks_packaged("Chrome"));
        assert!(!looks_packaged("Microsoft.Windows.Explorer"));
        assert!(!looks_packaged(r"C:\Program Files\x_y!z.exe"));
        assert!(!looks_packaged("Pkg_abc!"));
    }

    #[test]
    fn slots_follow_the_items() {
        let items = merge(&[pin("A", Some("a.exe"), None)], vec![], 0);
        use super::super::hover::Slot::*;
        assert_eq!(slots(&items), vec![Icon, Separator, Icon, Icon]);
    }

    #[test]
    fn places_know_their_icon_and_open_argument() {
        assert_eq!(Place::RecycleBin.open_argument(), "shell:RecycleBinFolder");
        assert!(!Place::Downloads.open_argument().is_empty());
        assert_eq!(Place::TaskManager.open_argument(), "taskmgr");
        assert!(matches!(Place::RecycleBin.icon_source(), IconSource::Shell(_)));
        assert!(matches!(Place::TaskManager.icon_source(), IconSource::File(_)));
    }
}
