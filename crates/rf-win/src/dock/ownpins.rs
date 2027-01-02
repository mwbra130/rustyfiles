//! The dock's OWN pin list (shell plan increment B8, row B2): a small JSON file in the config folder (`dock-pins.json`).
//!
//! Until the user pins or unpins something from the dock itself, the middle island follows the apps pinned to the Windows taskbar (read
//! only, as it always has). The first pin or unpin from the dock's own menu SEEDS this file once from what the taskbar has pinned at that
//! moment, applies the change and from then on the file is the list: Windows' pins are not read for the island any more, and Windows'
//! own stores (the taskbar's pin folder, `Taskband`) are never written. Not seeded = nothing changed for a user who never uses the
//! menu.
//!
//! An entry holds what the island needs to show and start the app without asking Windows again: the name, the identities a running
//! window is matched by, how to start it, and where its icon comes from. A file that exists and cannot be read is moved aside, never
//! written over (it may be the user's own list); a seeding whose taskbar read did not come back writes nothing.
//!
//! Pure apart from [`load_checked`], [`save`], [`set_aside`] and [`change`], which only take a path.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use super::model::{DockApp, IconSource, Launch, PinnedApp, is_uuid, is_web_app, looks_packaged};

/// The file's name in the config folder.
pub const FILE: &str = "dock-pins.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum LaunchRec {
    Link { path: PathBuf },
    Exe { path: PathBuf, #[serde(default)] args: String },
    Packaged { id: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum IconRec {
    File { path: PathBuf },
    Resource { file: PathBuf, index: i32 },
    Packaged { id: String },
    Shell { name: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnPin {
    pub name: String,
    /// The AppUserModelID a running window is matched by, lower case.
    #[serde(default)]
    pub aumid: Option<String>,
    /// The program, lower case.
    #[serde(default)]
    pub exe: Option<String>,
    pub launch: LaunchRec,
    pub icon: IconRec,
    /// The one monitor whose dock holds this pin: its device path (`desktop::monitors::MonitorInfo::device_key`, which stays the same
    /// when the monitors are plugged in again; `\\.\DISPLAY2` does not). `None`: every dock holds it. Left out of the file while there
    /// is none, so a list with no such pin is written as it always was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen: Option<String>,
}

impl OwnPin {
    pub fn from_pinned(p: &PinnedApp) -> OwnPin {
        OwnPin {
            name: p.name.clone(),
            aumid: p.aumid.clone(),
            exe: p.exe.clone(),
            launch: match &p.launch {
                Launch::Link(path) => LaunchRec::Link { path: path.clone() },
                Launch::Exe { path, args } => LaunchRec::Exe { path: path.clone(), args: args.clone() },
                Launch::Packaged(id) => LaunchRec::Packaged { id: id.clone() },
            },
            icon: match &p.icon {
                IconSource::File(path) => IconRec::File { path: path.clone() },
                IconSource::Resource { file, index } => IconRec::Resource { file: file.clone(), index: *index },
                IconSource::Packaged(id) => IconRec::Packaged { id: id.clone() },
                IconSource::Shell(name) => IconRec::Shell { name: name.clone() },
                // (a pin made from a running window never gets a window's own icon: it is gone with the window; see `pin_from_app`)
                IconSource::Window(_) => IconRec::Shell { name: String::new() },
            },
            screen: None,
        }
    }

    pub fn to_pinned(&self) -> PinnedApp {
        PinnedApp {
            name: self.name.clone(),
            aumid: self.aumid.clone(),
            exe: self.exe.clone(),
            launch: match &self.launch {
                LaunchRec::Link { path } => Launch::Link(path.clone()),
                LaunchRec::Exe { path, args } => Launch::Exe { path: path.clone(), args: args.clone() },
                LaunchRec::Packaged { id } => Launch::Packaged(id.clone()),
            },
            icon: match &self.icon {
                IconRec::File { path } => IconSource::File(path.clone()),
                IconRec::Resource { file, index } => IconSource::Resource { file: file.clone(), index: *index },
                IconRec::Packaged { id } => IconSource::Packaged(id.clone()),
                IconRec::Shell { name } => IconSource::Shell(name.clone()),
            },
        }
    }

    /// The program this pin starts, lower case, when it names one.
    fn program(&self) -> Option<String> {
        self.exe.clone().or_else(|| match &self.launch {
            LaunchRec::Exe { path, .. } | LaunchRec::Link { path } => Some(path.to_string_lossy().to_lowercase()),
            LaunchRec::Packaged { .. } => None,
        })
    }
}

/// The AppUserModelID in a dock app's key, for a pin that starts the program `exe` (lower case); `None` when the key is a path or a
/// process. WHY a classic app's id is kept too: its jump list is named by it, and with the app closed there is no window left to ask
/// (Visual Studio, pinned from its window, lost Pinned and Recent from its menu each time it was closed). A browser's site is left
/// out: the pin starts the browser, and with the site's id it would no longer take the browser's windows (issues 150 and 2687).
pub fn app_id_of(key: &str, exe: &str) -> Option<String> {
    let key = key.to_lowercase();
    let program = key == exe || key.contains(['\\', '/']) || key.starts_with("pid:");
    (!key.is_empty() && !program && !is_web_app(&key) && !is_uuid(&key)).then_some(key)
}

/// The pin for a dock app that is not pinned yet. `None` when the app cannot be started again (no known way to start it): a pin that
/// does nothing is no pin.
pub fn pin_from_app(app: &DockApp) -> Option<OwnPin> {
    let launch = app.launch.as_ref()?;
    let (launch_rec, exe, aumid) = match launch {
        // (a browser's site that is known by its Start menu shortcut keeps its id: its window is found by nothing else)
        Launch::Link(path) => (LaunchRec::Link { path: path.clone() }, None, Some(app.key.to_lowercase()).filter(|key| is_uuid(key))),
        Launch::Exe { path, args } => {
            let exe = path.to_string_lossy().to_lowercase();
            let id = app_id_of(&app.key, &exe);
            (LaunchRec::Exe { path: path.clone(), args: args.clone() }, Some(exe), id)
        }
        Launch::Packaged(id) => (LaunchRec::Packaged { id: id.clone() }, None, Some(id.to_lowercase())),
    };
    // the icon: the app's own; a running window's own icon cannot be kept, so the program's (or the package's) is used
    let icon = match &app.icon {
        IconSource::File(path) => IconRec::File { path: path.clone() },
        IconSource::Resource { file, index } => IconRec::Resource { file: file.clone(), index: *index },
        IconSource::Packaged(id) => IconRec::Packaged { id: id.clone() },
        IconSource::Shell(name) => IconRec::Shell { name: name.clone() },
        IconSource::Window(_) => match launch {
            Launch::Exe { path, .. } | Launch::Link(path) => IconRec::File { path: path.clone() },
            Launch::Packaged(id) => IconRec::Packaged { id: id.clone() },
        },
    };
    Some(OwnPin { name: app.name.clone(), aumid, exe, launch: launch_rec, icon, screen: None })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinFile {
    pub version: u32,
    /// The taskbar's pins have been copied in (once): from here on the file is the list, an empty list is the user's choice.
    pub seeded: bool,
    pub pins: Vec<OwnPin>,
    /// The left island's own launchers (an app dropped on that island): they stand there whether they run or not and are not among
    /// the middle island's apps. An app is on one of the two lists, never on both. Left out of the file while there are none, so a
    /// file nobody dropped anything on the left island for stays as it was.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left: Vec<OwnPin>,
}

impl Default for PinFile {
    fn default() -> Self {
        PinFile { version: 1, seeded: false, pins: Vec::new(), left: Vec::new() }
    }
}

/// Whether two pins are the same launcher: they start the same thing, or are the same app by AppUserModelID or by program. Not by
/// program alone when their arguments differ (issue 4373: three shortcuts that start Explorer with a script each are three pins).
fn same_pin(p: &OwnPin, pin: &OwnPin) -> bool {
    let same_thing = match (&p.launch, &pin.launch) {
        (LaunchRec::Link { path: a }, LaunchRec::Link { path: b }) => same_path(a, b),
        (LaunchRec::Exe { path: pa, args: aa }, LaunchRec::Exe { path: pb, args: ab }) => same_path(pa, pb) && aa == ab,
        (LaunchRec::Packaged { id: a }, LaunchRec::Packaged { id: b }) => a.eq_ignore_ascii_case(b),
        _ => false,
    };
    same_thing || (pin.aumid.is_some() && p.aumid == pin.aumid) || (pin.exe.is_some() && p.exe == pin.exe && !other_arguments(p, &pin.to_pinned().launch))
}

fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
}

/// Whether a pin and a way to start an app surely give their program different arguments (issue 4373). The shortcut's own file is
/// not evidence: the taskbar's Chrome and the Start menu's are two files and one app. A shortcut that cannot be read says nothing.
/// Reads the shortcuts, so it is asked only once the program is known to be the same.
pub(super) fn other_arguments(p: &OwnPin, launch: &Launch) -> bool {
    let theirs = match launch {
        Launch::Link(path) => LaunchRec::Link { path: path.clone() },
        Launch::Exe { path, args } => LaunchRec::Exe { path: path.clone(), args: args.clone() },
        Launch::Packaged(_) => return false,
    };
    if let (LaunchRec::Link { path: a }, LaunchRec::Link { path: b }) = (&p.launch, &theirs)
        && same_path(a, b)
    {
        return false;
    }
    matches!((arguments(&p.launch), arguments(&theirs)), (Some(a), Some(b)) if a != b)
}

fn arguments(launch: &LaunchRec) -> Option<String> {
    let args = match launch {
        LaunchRec::Link { path } => super::pins::read_link(path)?.args,
        LaunchRec::Exe { args, .. } => args.clone(),
        LaunchRec::Packaged { .. } => return None,
    };
    let args = args.trim();
    // (Chrome's and Edge's taskbar pins name the first profile, their Start menu shortcuts do not: one app)
    let first_profile = args.replace('"', "").eq_ignore_ascii_case("--profile-directory=Default");
    Some(if first_profile { String::new() } else { args.to_string() })
}

/// The index in `list` of the pin that stands for this dock app (see [`PinFile::find`] for the order of the evidence).
fn find_in(list: &[OwnPin], app: &DockApp) -> Option<usize> {
    let key = app.key.to_lowercase();
    let same = |f: &dyn Fn(&OwnPin) -> bool| list.iter().position(f);
    let other = |p: &OwnPin| app.launch.as_ref().is_some_and(|l| other_arguments(p, l));
    // (the very thing the app starts is the surest evidence: pins that start the same program another way stand beside it, issue 4373)
    starts_in(list, app)
        .or_else(|| same(&|p| p.aumid.as_deref() == Some(key.as_str())))
        .or_else(|| same(&|p| p.exe.as_deref() == Some(key.as_str()) && !other(p)))
        .or_else(|| {
            let theirs = match &app.launch {
                Some(Launch::Exe { path, .. }) | Some(Launch::Link(path)) => Some(path.to_string_lossy().to_lowercase()),
                _ => None,
            }?;
            same(&|p| p.program().as_deref() == Some(theirs.as_str()) && !other(p))
        })
        .or_else(|| {
            // The name is the weakest evidence: a different program with the same name (a second build of the same app, a copy)
            // must not count as pinned. It is used only for an app the dock itself already shows as pinned (the dock matched it
            // to a pin by rules this file cannot see, such as "any of its windows' programs"), to find which pin that was.
            let name = app.name.trim().to_lowercase();
            (app.pinned && !name.is_empty()).then(|| same(&|p| p.name.trim().to_lowercase() == name)).flatten()
        })
}

/// The pin of `list` that starts exactly what the app starts: a pin's own app in the island carries the pin's way to start it.
fn starts_in(list: &[OwnPin], app: &DockApp) -> Option<usize> {
    // (not a browser's site window that is no pin's own: one that names nothing better starts as its browser does, and is not the
    // browser's pin for that)
    let key = app.key.to_lowercase();
    if !app.pinned && (is_web_app(&key) || is_uuid(&key)) {
        return None;
    }
    list.iter().position(|p| Some(&p.to_pinned().launch) == app.launch.as_ref())
}

/// The pin of `list` that surely is this app's, for what must not land on a neighbour (a pin's screen, issue 3636).
/// [`find_in`] goes by the program and takes the first pin with it: the second of three shortcuts to one program is the first to
/// it, and a browser's site window is the browser. So, in this order: the pin that starts exactly what the app starts; the pin
/// whose AppUserModelID is the app's key; what `find_in` says, but only when no other pin of the list starts that program and the
/// key is no site of a browser.
fn sure_in(list: &[OwnPin], app: &DockApp) -> Option<usize> {
    let key = app.key.to_lowercase();
    starts_in(list, app).or_else(|| list.iter().position(|p| p.aumid.as_deref() == Some(key.as_str()))).or_else(|| {
        let i = find_in(list, app).filter(|_| !is_web_app(&key) && !is_uuid(&key))?;
        let program = list[i].program()?;
        (list.iter().filter(|p| p.program().as_ref() == Some(&program)).count() == 1).then_some(i)
    })
}

/// The indices of the pins of `list` whose program or shortcut still exists.
fn alive_in(list: &[OwnPin], exists: impl Fn(&Path) -> bool) -> Vec<usize> {
    list.iter()
        .enumerate()
        .filter(|(_, p)| match &p.launch {
            LaunchRec::Link { path } | LaunchRec::Exe { path, .. } => exists(path),
            LaunchRec::Packaged { .. } => true,
        })
        .map(|(i, _)| i)
        .collect()
}

impl PinFile {
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    /// `None` for text that is not a pin file. An entry this version cannot read costs only itself.
    pub fn parse(text: &str) -> Option<PinFile> {
        let v: serde_json::Value = serde_json::from_str(text).ok()?;
        let obj = v.as_object()?;
        let pins = obj
            .get("pins")
            .and_then(|p| p.as_array())
            .map(|a| a.iter().filter_map(|e| serde_json::from_value::<OwnPin>(e.clone()).ok()).filter(|p| !p.name.trim().is_empty()).collect())
            .unwrap_or_default();
        let left = obj
            .get("left")
            .and_then(|p| p.as_array())
            .map(|a| a.iter().filter_map(|e| serde_json::from_value::<OwnPin>(e.clone()).ok()).filter(|p| !p.name.trim().is_empty()).collect())
            .unwrap_or_default();
        Some(PinFile {
            version: obj.get("version").and_then(|x| x.as_u64()).unwrap_or(1) as u32,
            seeded: obj.get("seeded").and_then(|x| x.as_bool()).unwrap_or(false),
            pins,
            left,
        })
    }

    /// Copies the taskbar's pins in and marks the file seeded. Done once; an already seeded file is left alone. Every pin the read
    /// returned is kept. A cap here would make the first change from the dock menu drop pins the mirror was showing (#4012).
    pub fn seed(&mut self, taskbar: &[PinnedApp]) {
        if self.seeded {
            return;
        }
        if self.pins.is_empty() {
            self.pins = taskbar.iter().map(OwnPin::from_pinned).collect();
        }
        self.seeded = true;
    }

    /// The index of the pin that stands for this dock app, if any. A running pinned app's key is its window's identity, which may differ
    /// from the pin's, so the match goes from the surest to the weakest: the pin's AppUserModelID is the app's key; the pin's program is
    /// the key; the pin starts the very program the app does; the same name (only for an app the dock shows as pinned).
    pub fn find(&self, app: &DockApp) -> Option<usize> {
        find_in(&self.pins, app)
    }

    /// The index of the left island's launcher that stands for this dock app, if any (the same evidence as [`find`](Self::find)).
    pub fn find_left(&self, app: &DockApp) -> Option<usize> {
        find_in(&self.left, app)
    }

    /// Whether the app is on the dock: among the middle island's pins or the left island's launchers.
    pub fn is_pinned(&self, app: &DockApp) -> bool {
        self.find(app).is_some() || self.find_left(app).is_some()
    }

    /// Pins an app at the end of the list. False when it already is, or cannot be.
    pub fn pin(&mut self, app: &DockApp) -> bool {
        self.pin_with(app, |_| true)
    }

    /// [`pin`](Self::pin), where a pin whose shortcut or program is gone (`exists` false: the dock no longer shows it, see
    /// [`alive_indices`](Self::alive_indices)) is replaced by the new one instead of counting as pinned. WHY: a user deleted the
    /// copied Firefox shortcuts in the config folder; the Firefox pin vanished from the Dock, and "Pin to the dock" did nothing
    /// because the hidden pin still matched (Discord, 2026-12-14).
    pub fn pin_with(&mut self, app: &DockApp, exists: impl Fn(&Path) -> bool) -> bool {
        // (a launcher of the left island is on the dock already: it is not pinned a second time in the middle)
        if self.find_left(app).is_some() {
            return false;
        }
        if let Some(i) = self.find(app) {
            let alive = match &self.pins[i].launch {
                LaunchRec::Link { path } | LaunchRec::Exe { path, .. } => exists(path),
                LaunchRec::Packaged { .. } => true,
            };
            if alive {
                return false;
            }
            return match pin_from_app(app) {
                Some(p) => {
                    self.pins[i] = p;
                    true
                }
                None => false,
            };
        }
        match pin_from_app(app) {
            Some(p) => {
                self.pins.push(p);
                true
            }
            None => false,
        }
    }

    /// Whether the app's pin, or its launcher on the left island, is one screen's: on another screen's dock the app is a running
    /// app like any other, and a drop of it there must not pin it a second time.
    pub(super) fn has_screen(&self, app: &DockApp) -> bool {
        let pin = sure_in(&self.pins, app).map(|i| &self.pins[i]).or_else(|| sure_in(&self.left, app).map(|i| &self.left[i]));
        pin.is_some_and(|p| p.screen.is_some())
    }

    /// Gives the app's pin to the dock of one monitor (`screen`: its device path) or back to every dock (`None`); an app that is not
    /// pinned is pinned first ([`pin_with`](Self::pin_with)). A launcher of the left island is given its screen where it is: it
    /// stays a launcher. False when nothing changes, when the app cannot be pinned, or when its pin cannot be told from another one
    /// (`sure_in`).
    pub fn pin_on(&mut self, app: &DockApp, screen: Option<String>, exists: impl Fn(&Path) -> bool) -> bool {
        let pinned = starts_in(&self.pins, app).is_some();
        if !pinned && let Some(i) = sure_in(&self.left, app) {
            return std::mem::replace(&mut self.left[i].screen, screen.clone()) != screen;
        }
        // (the app of a pin's own menu is pinned: `pin_with` is not asked, it goes by the program and could put this app in the
        // place of another pin of that program whose shortcut is gone)
        let added = !pinned && self.pin_with(app, exists);
        let Some(i) = sure_in(&self.pins, app) else { return added };
        if self.pins[i].screen == screen {
            return added;
        }
        self.pins[i].screen = screen;
        true
    }

    /// The pins (of both lists) that start the shortcut `link` take `icon`: its icon was changed in its Properties, and the list keeps
    /// the icon a pin was made with (issue 8301). Returns whether something changed.
    pub fn set_link_icon(&mut self, link: &Path, icon: &IconSource) -> bool {
        let mut changed = false;
        for pin in self.pins.iter_mut().chain(self.left.iter_mut()) {
            let LaunchRec::Link { path } = &pin.launch else { continue };
            if !same_path(path, link) {
                continue;
            }
            let rec = OwnPin::from_pinned(&PinnedApp { icon: icon.clone(), ..pin.to_pinned() }).icon;
            if pin.icon != rec {
                pin.icon = rec;
                changed = true;
            }
        }
        changed
    }

    /// Pins a custom launcher entry (such as This PC, a folder, or a desktop shortcut) at the end of the list.
    /// Returns `false` if an equivalent pin is already present.
    pub fn pin_custom(&mut self, pin: OwnPin) -> bool {
        let same = self.pins.iter().chain(&self.left).any(|p| same_pin(p, &pin));
        if same {
            return false;
        }
        self.pins.push(pin);
        true
    }

    /// Takes an app off the list. False when it was not on it.
    pub fn unpin(&mut self, app: &DockApp) -> bool {
        match self.find(app) {
            Some(i) => {
                self.pins.remove(i);
                true
            }
            // (a launcher of the left island leaves the dock the same way: "Unpin" in its menu)
            None => match self.find_left(app) {
                Some(i) => {
                    self.left.remove(i);
                    true
                }
                None => false,
            },
        }
    }

    /// Moves a launcher of the left island's list to the place of another one there. False when either is not on it, or nothing moves.
    pub fn move_left(&mut self, app: &DockApp, target: &DockApp) -> bool {
        let (Some(from), Some(to)) = (self.find_left(app), self.find_left(target)) else { return false };
        if from == to {
            return false;
        }
        let pin = self.left.remove(from);
        self.left.insert(to, pin);
        true
    }

    /// Puts a launcher at the end of the left island's list. A pin of the middle island that is the same launcher MOVES there (an
    /// app is on one list only). False when the left island has it already.
    pub fn pin_left(&mut self, pin: OwnPin) -> bool {
        if self.left.iter().any(|p| same_pin(p, &pin)) {
            return false;
        }
        match self.pins.iter().position(|p| same_pin(p, &pin)) {
            // (the middle island's own record of it is kept: it holds the shortcut's copy and the icon the dock already shows)
            Some(i) => {
                let own = self.pins.remove(i);
                self.left.push(own);
            }
            None => self.left.push(pin),
        }
        true
    }

    /// An app of the middle island (pinned or only running) dropped on the left island: its pin moves there, or one is made for it.
    /// False when it is there already, or cannot be started again (a launcher that starts nothing is none).
    pub fn pin_left_app(&mut self, app: &DockApp) -> bool {
        if self.find_left(app).is_some() {
            return false;
        }
        match self.find(app) {
            // (a site window not yet known by its shortcut starts as its browser does: the pin found by that program is the
            // browser's, and it is not the one to move)
            Some(i) if !app.pinned && is_uuid(&app.key) && self.pins[i].aumid.as_deref() != Some(app.key.as_str()) => false,
            Some(i) => {
                let own = self.pins.remove(i);
                self.left.push(own);
                true
            }
            None => match pin_from_app(app) {
                Some(pin) => {
                    self.left.push(pin);
                    true
                }
                None => false,
            },
        }
    }

    /// A launcher of the left island dragged back onto the middle island: it becomes a pin there again, at the end of the list.
    /// False when the left island does not hold it.
    pub fn pin_middle_app(&mut self, app: &DockApp) -> bool {
        match self.find_left(app) {
            Some(i) => {
                let own = self.left.remove(i);
                self.pins.push(own);
                true
            }
            None => false,
        }
    }

    /// The left island's launchers as it shows them: those whose program or shortcut still exists, in the file's order.
    pub fn left_alive(&self, exists: impl Fn(&Path) -> bool) -> Vec<PinnedApp> {
        alive_in(&self.left, exists).into_iter().map(|i| self.left[i].to_pinned()).collect()
    }

    /// The pins as the island shows them: those whose program or shortcut still exists (`exists`), in the file's order. A pin whose
    /// program is gone stays in the file (it may come back) and out of the island.
    pub fn alive(&self, exists: impl Fn(&Path) -> bool) -> Vec<PinnedApp> {
        self.alive_indices(exists).into_iter().map(|i| self.pins[i].to_pinned()).collect()
    }

    /// The pins of [`alive`](Self::alive) and the launchers of [`left_alive`](Self::left_alive) that one monitor's dock holds, each
    /// with that monitor's device path.
    pub fn alive_screens(&self, exists: impl Fn(&Path) -> bool) -> Vec<(PinnedApp, String)> {
        // (the disk is asked only about the pins that have a screen: with none, which is nearly always, about nothing)
        let given = self.pins.iter().chain(&self.left).filter_map(|p| p.screen.clone().map(|s| (p, s)));
        given.filter(|(p, _)| !alive_in(std::slice::from_ref(*p), &exists).is_empty()).map(|(p, s)| (p.to_pinned(), s)).collect()
    }

    /// The file's indices of the pins `alive` returns, in the same order: the island's n-th pinned app is the pin at the n-th index.
    pub fn alive_indices(&self, exists: impl Fn(&Path) -> bool) -> Vec<usize> {
        alive_in(&self.pins, exists)
    }
}

/// Makes seeded pins independent of Windows' pin folder (done by [`change`] only once the change is known to be written). A taskbar pin is a shortcut (`.lnk`) in a folder Windows owns, and the shortcut
/// holds what the pin needs (the program, its arguments, the AppUserModelID); if the dock's own pin pointed at that file, unpinning in
/// Windows would silently take the dock's pin away too. So at the seeding each shortcut is COPIED (`copy` is given the file and returns
/// the copy's path, or `None` when it cannot copy) and the pin starts the copy. A pin whose copy failed keeps pointing at the original (it
/// still works, it just stays tied to Windows' folder). Other kinds of pin are returned as they are.
pub fn localize_links(pins: Vec<PinnedApp>, mut copy: impl FnMut(&Path) -> Option<PathBuf>) -> Vec<PinnedApp> {
    pins.into_iter()
        .map(|mut p| {
            if let Launch::Link(original) = &p.launch
                && let Some(own) = copy(original)
            {
                p.launch = Launch::Link(own);
            }
            p
        })
        .collect()
}

/// What the pin file turned out to be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Loaded {
    /// There is none: the island follows the taskbar.
    Absent,
    /// There is one and it could not be read (locked for a moment, half written, damaged): it may hold the user's own list, so it is never
    /// written over without being set aside first, and the island follows the taskbar meanwhile.
    Unreadable,
    Found(PinFile),
}

/// Reads the file. A read that fails for another reason than "there is none" (another program holding the file for a moment: a virus
/// scanner, a backup) is tried again a few times before the file is called unreadable: an unreadable file makes the island show the
/// taskbar's pins, and a pin or unpin made then sets the user's own list aside.
pub fn load_checked(path: &Path) -> Loaded {
    let mut last = Loaded::Unreadable;
    for attempt in 0..4 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
        last = match std::fs::read_to_string(path) {
            Ok(text) => PinFile::parse(&text).map_or(Loaded::Unreadable, Loaded::Found),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Loaded::Absent,
            Err(_) => Loaded::Unreadable,
        };
        if last != Loaded::Unreadable {
            return last;
        }
    }
    last
}

/// Which list the island shows.
#[derive(Debug, PartialEq, Eq)]
pub enum Effective {
    /// The user's own list (a seeded file), as the island shows it.
    Own(Vec<PinnedApp>),
    /// There is no list of the dock's own: the taskbar's pins.
    Taskbar,
    /// The file is there and could not be read: whatever the island showed before stays (it must not turn into the taskbar's pins:
    /// the user would take their own pins for gone and pin them again, which sets their list aside).
    Unreadable,
}

/// The user's own list, if there is one that is in force (see [`Effective`]).
pub fn effective(path: &Path, exists: impl Fn(&Path) -> bool) -> Effective {
    match load_checked(path) {
        Loaded::Found(f) if f.seeded => Effective::Own(f.alive(exists)),
        Loaded::Unreadable => Effective::Unreadable,
        _ => Effective::Taskbar,
    }
}

/// Moves an unreadable pin file out of the way (`dock-pins.json.broken`, then `.broken2` ... never over an earlier one).
pub fn set_aside(path: &Path) -> std::io::Result<PathBuf> {
    for n in 1..100 {
        let name = if n == 1 { "broken".to_string() } else { format!("broken{n}") };
        let to = path.with_extension(format!("json.{name}"));
        if !to.exists() {
            std::fs::rename(path, &to)?;
            return Ok(to);
        }
    }
    Err(std::io::Error::other("too many set-aside dock pin files"))
}

/// Writes the file whole to a temporary file next to it and renames it over the old one, so a crash in the middle leaves the old list.
pub fn save(path: &Path, file: &PinFile) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(file.to_json().as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Where a program that is gone from `path` lives now, when it was in a folder named for its version and a newer folder beside it
/// has the same program: `...\Discord\app-1.0.9120\Discord.exe` after an update is `...\Discord\app-1.0.9130\Discord.exe`. The newest
/// such folder wins (its numbers compared as numbers). `None`: not a versioned folder, or no other version has the program.
///
/// WHY (reported on Reddit after 0.8.7: "Twice now, apps I pinned to the Dock have disappeared, and I had to re-add them"): a pin made
/// from a running app keeps the program's path, and apps that update themselves (Discord, Slack, Teams and the like) move to a new
/// version folder; the island leaves out a pin whose program is gone (`alive`), so the pin vanished at the app's next update.
pub fn relocated(path: &Path, list_dirs: impl Fn(&Path) -> Vec<PathBuf>, exists: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let file = path.file_name()?;
    let folder = path.parent()?;
    let base = folder.parent()?;
    let name = folder.file_name()?.to_string_lossy().to_string();
    let stem = version_stem(&name)?;
    list_dirs(base)
        .into_iter()
        .filter(|d| d.as_path() != folder)
        .filter(|d| d.file_name().is_some_and(|n| version_stem(&n.to_string_lossy()).as_deref() == Some(stem.as_str())))
        .map(|d| d.join(file))
        .filter(|f| exists(f))
        .max_by(|a, b| version_key(a).cmp(&version_key(b)))
}

/// The program of the version in use, when `path` is an add-on's program in the folder of another version
/// (`addons\inalterm\0.1.9\inalterm.exe` while `addons\inalterm\installed.json` names 0.2.0).
///
/// WHY not [`relocated`] alone: an update cannot remove the older version while it runs, so its program stays on the disk, and the pin
/// went on starting it; the new version stood beside the pin as an app of its own.
fn addon_in_use(path: &Path) -> Option<PathBuf> {
    let addon = path.parent()?.parent()?;
    if !addon.parent()?.file_name()?.eq_ignore_ascii_case("addons") {
        return None;
    }
    let installed: serde_json::Value = serde_json::from_slice(&std::fs::read(addon.join("installed.json")).ok()?).ok()?;
    let program = addon.join(installed["version"].as_str()?).join(path.file_name()?);
    (program != path && program.exists()).then_some(program)
}

/// The part of a folder name before its version ("app-" of "app-1.0.9120", "" of "1.2.3"), when the name has a version in it.
fn version_stem(name: &str) -> Option<String> {
    let at = name.find(|c: char| c.is_ascii_digit())?;
    let rest = &name[at..];
    rest.contains('.').then(|| name[..at].to_lowercase())
}

/// The numbers of the version folder a program is in, for comparing ("app-1.0.10" is newer than "app-1.0.9").
fn version_key(program: &Path) -> Vec<u64> {
    let name = program.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    name.split(|c: char| !c.is_ascii_digit()).filter(|s| !s.is_empty()).filter_map(|s| s.parse().ok()).collect()
}

/// A Firefox pin saved before issue 2003 was fixed can keep a site picture from the taskbartabs icons folder.
/// That picture belongs to a web app shortcut and not to Firefox itself. Point such a pin back at the program. Pure.
fn repair_taskbar_tab_icon(pin: &mut OwnPin) -> bool {
    // A site pinned from its Start menu shortcut carries the site's own id (a plain UUID, or the packaged `:taskbartab` id): the
    // picture in the taskbartabs folder is the site's icon and stays, not Firefox's (issue 2678).
    if pin.aumid.as_deref().is_some_and(|id| is_uuid(id) || is_web_app(&id.to_lowercase())) {
        return false;
    }
    let program = match &pin.launch {
        LaunchRec::Exe { path, .. } => Some(path.clone()),
        _ => pin.exe.as_ref().map(PathBuf::from),
    };
    let Some(program) = program.filter(|p| {
        let text = p.to_string_lossy().replace('/', "\\");
        text.rsplit('\\').next().is_some_and(|n| n.eq_ignore_ascii_case("firefox.exe"))
    }) else {
        return false;
    };
    let wrong = match &pin.icon {
        IconRec::File { path } | IconRec::Resource { file: path, .. } => {
            let p = path.to_string_lossy().replace('/', "\\").to_lowercase();
            p.contains("\\taskbartabs\\icons\\") && p.ends_with(".ico")
        }
        _ => false,
    };
    if !wrong {
        return false;
    }
    pin.icon = IconRec::File { path: program };
    true
}

/// A pin saved from a desktop shortcut before issue 3843 was fixed holds no program and no app id. Its running window had
/// nothing to match and stood beside the pin as a second icon. The shortcut it starts is read again and what it says is
/// kept. An icon the user chose himself is left alone. Pure with the reading given.
fn repair_link_pins(pins: &mut [OwnPin], resolve: impl Fn(&Path, &str) -> Option<PinnedApp>) -> usize {
    let mut count = 0;
    for pin in pins {
        if pin.exe.is_some() || pin.aumid.is_some() {
            continue;
        }
        let LaunchRec::Link { path } = &pin.launch else { continue };
        let path = path.clone();
        let Some(read) = resolve(&path, &pin.name) else { continue };
        if read.exe.is_none() && read.aumid.is_none() {
            continue;
        }
        pin.exe = read.exe.clone();
        pin.aumid = read.aumid.clone();
        if matches!(&pin.icon, IconRec::File { path: icon } if *icon == path) {
            pin.icon = OwnPin::from_pinned(&read).icon;
        }
        count += 1;
    }
    count
}

/// Points the pins whose program moved to a newer version folder ([`relocated`]) at it: the program it starts and the program a
/// running window is matched by and the icon file when it was the program. It also repairs a Firefox pin saved with a taskbartabs
/// site picture and a desktop shortcut pin saved with no program to match its window by (issue 3843). Writes the file when
/// something changed. Blocks on disk so it belongs on a worker thread.
/// Returns how many pins changed.
pub fn heal(path: &Path) -> usize {
    let _guard = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let Loaded::Found(mut file) = load_checked(path) else { return 0 };
    let list_dirs = |d: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(d).map(|r| r.flatten().filter(|e| e.path().is_dir()).map(|e| e.path()).collect()).unwrap_or_default()
    };
    let mut changed = repair_store_pins_with(&mut file.pins, &file.left, super::identity::repair_store_id);
    changed += repair_store_pins_with(&mut file.left, &file.pins, super::identity::repair_store_id);
    changed += repair_link_pins(&mut file.pins, super::pins::pinned_from_shortcut);
    changed += repair_link_pins(&mut file.left, super::pins::pinned_from_shortcut);
    let started: Vec<PathBuf> = file.pins.iter().chain(&file.left).filter_map(|p| match &p.launch {
        LaunchRec::Exe { path, .. } => Some(path.clone()),
        _ => None,
    }).collect();
    for pin in file.pins.iter_mut().chain(file.left.iter_mut()) {
        if repair_taskbar_tab_icon(pin) {
            log::info!("dock: the pin of {} got its own icon back", pin.name);
            changed += 1;
        }
        let LaunchRec::Exe { path: old, .. } = &pin.launch else { continue };
        // (not when the user pinned the new version beside the old one: that would be the same pin twice)
        let in_use = addon_in_use(old).filter(|new| !started.contains(new));
        if in_use.is_none() && old.exists() {
            // the program is still there but the installer folder its icon was taken from is gone (an MSI update removes the
            // folder named after the old product code, issue 5128): the program's own icon stands in for it. Only that folder:
            // a picture the user chose himself may be on a drive that is away for now and must not be replaced
            let icon_gone = match &pin.icon {
                IconRec::File { path } | IconRec::Resource { file: path, .. } => {
                    path != old && !path.exists() && path.to_string_lossy().replace('/', "\\").to_lowercase().contains("\\microsoft\\installer\\")
                }
                _ => false,
            };
            if icon_gone {
                pin.icon = IconRec::File { path: old.clone() };
                log::info!("dock: the pin of {} lost its icon file, the program's own icon stands in", pin.name);
                changed += 1;
            }
            continue;
        }
        let Some(new) = in_use.or_else(|| relocated(old, list_dirs, |f| f.exists())) else { continue };
        let old = old.clone();
        if let LaunchRec::Exe { path, .. } = &mut pin.launch {
            *path = new.clone();
        }
        let old_lower = old.to_string_lossy().to_lowercase();
        if pin.exe.as_deref() == Some(old_lower.as_str()) {
            pin.exe = Some(new.to_string_lossy().to_lowercase());
        }
        match &mut pin.icon {
            IconRec::File { path } if *path == old => *path = new.clone(),
            IconRec::Resource { file, .. } if *file == old => *file = new.clone(),
            _ => {}
        }
        log::info!("dock: the pin of {} moved to {} (the app updated itself)", pin.name, new.display());
        changed += 1;
    }
    if changed > 0
        && let Err(e) = save(path, &file)
    {
        log::warn!("dock: the healed pins could not be written: {e}");
    }
    changed
}

/// Older pins made from a running Store window kept its versioned executable and lost the window icon on close (#3961).
/// Only repair plain executable pins. If Start already supplied the same pin, keep its position and picture.
/// An id the window set at run time is no package's, so it does not make the pin another app's.
#[cfg(test)]
fn repair_store_pins(pins: &mut Vec<OwnPin>, resolve: impl Fn(&Path) -> Option<String>) -> usize {
    repair_store_pins_with(pins, &[], resolve)
}

fn repair_store_pins_with(pins: &mut Vec<OwnPin>, other: &[OwnPin], resolve: impl Fn(&Path) -> Option<String>) -> usize {
    let mut known: Vec<String> = pins.iter().chain(other).filter_map(|p| match &p.launch {
        LaunchRec::Packaged { id } => Some(id.to_lowercase()),
        _ => None,
    }).collect();
    let mut count = 0;
    pins.retain_mut(|pin| {
        let LaunchRec::Exe { path, args } = &pin.launch else { return true };
        if !args.is_empty() || pin.aumid.as_deref().is_some_and(|id| looks_packaged(id) || is_web_app(id) || is_uuid(id)) || !matches!(&pin.icon, IconRec::File { path: icon } if icon == path) {
            return true;
        }
        let Some(id) = resolve(path) else { return true };
        count += 1;
        let key = id.to_lowercase();
        if known.contains(&key) { return false; }
        known.push(key.clone());
        pin.aumid = Some(key);
        pin.exe = None;
        pin.launch = LaunchRec::Packaged { id: id.clone() };
        pin.icon = IconRec::Packaged { id };
        true
    });
    count
}

/// Why a change was not made.
#[derive(Debug, PartialEq, Eq)]
pub enum ChangeError {
    /// The list is not seeded yet and the taskbar's pins could not be read in time: nothing is written, the user can try again.
    TaskbarUnavailable,
    /// The file could not be set aside or written.
    Disk(String),
}

/// What a change did.
#[derive(Debug, PartialEq, Eq)]
pub enum Changed {
    /// The list changed and was written.
    Written,
    /// There was nothing to change (already pinned, or not on the list).
    Same,
}

/// Changes are made one at a time: each reads the file again under this lock, so two quick clicks cannot write over each other.
static LOCK: Mutex<()> = Mutex::new(());

/// Whether an EMPTY answer of the taskbar read can be believed as "the user has no pins". `folder_listed`: the pin folder could be listed
/// (or does not exist); `unreadable_links`: shortcuts in it that could not be read at all (the shell did not answer, a lock). An empty
/// answer that comes with a folder that could not be listed, or with shortcuts that could not be read, is a failed read passed off as
/// "no pins": seeding the dock's list from it would make an empty list the user's list for good.
pub fn empty_read_is_believable(folder_listed: bool, unreadable_links: usize) -> bool {
    folder_listed && unreadable_links == 0
}

/// Whether the shortcuts that could not be read (`first`, their file names) are broken rather than held for a moment: the same ones
/// could not be read again (`again`) a little later. A broken shortcut is left out of the seeding, as it is when other pins are read
/// beside it. Without this a single broken shortcut in the pin folder, with no other pin, made every "Pin to the dock" fail for good
/// (Discord, 1.3.4-beta.3: "TaskbarUnavailable" on every try, for days).
pub fn unreadable_lasts(first: &[String], again: &[String]) -> bool {
    !first.is_empty() && first == again
}

/// Applies `edit` to the list (seeding it first from `taskbar`, which is asked for only when the list is not seeded yet) and writes the
/// result. When the list was seeded by this very change, the shortcuts of the seeded pins are COPIED by `copy_links` (see
/// [`localize_links`]) after `edit` has said it changed something: a change that changes nothing copies and writes nothing. Blocks (disk,
/// and whatever `taskbar` and `copy_links` do): a worker thread.
pub fn change(
    path: &Path,
    taskbar: impl FnOnce() -> Option<Vec<PinnedApp>>,
    copy_links: impl FnOnce(Vec<PinnedApp>) -> Vec<PinnedApp>,
    edit: impl FnOnce(&mut PinFile) -> bool,
) -> Result<Changed, ChangeError> {
    let _guard = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let loaded = load_checked(path);
    // the pins this change takes from the taskbar (empty when the list was seeded before)
    let mut seeded_now: Vec<OwnPin> = Vec::new();
    let mut file = match &loaded {
        Loaded::Found(f) if f.seeded => f.clone(),
        other => {
            // not seeded: the taskbar's pins first (if they cannot be read, nothing is touched at all)
            let taskbar = taskbar().ok_or(ChangeError::TaskbarUnavailable)?;
            let mut f = match other {
                Loaded::Found(f) => f.clone(),
                _ => PinFile::default(),
            };
            let was_empty = f.pins.is_empty();
            f.seed(&taskbar);
            if was_empty {
                seeded_now = f.pins.clone();
            }
            f
        }
    };
    if !edit(&mut file) {
        // nothing to change: nothing is written, not even the seeding, and no shortcut is copied
        return Ok(Changed::Same);
    }
    // the seeded shortcuts become the dock's own copies (a pin the edit removed is not copied; one it added is left as it is)
    let at: Vec<usize> = file.pins.iter().enumerate().filter(|(_, p)| seeded_now.contains(p)).map(|(i, _)| i).collect();
    if !at.is_empty() {
        let local = copy_links(at.iter().map(|&i| file.pins[i].to_pinned()).collect());
        for (&i, l) in at.iter().zip(local) {
            file.pins[i] = OwnPin::from_pinned(&l);
        }
    }
    if loaded == Loaded::Unreadable {
        set_aside(path).map_err(|e| ChangeError::Disk(e.to_string()))?;
    }
    save(path, &file).map_err(|e| ChangeError::Disk(e.to_string()))?;
    Ok(Changed::Written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shortcuts_new_icon_goes_to_the_pins_that_start_it_and_to_no_other() {
        let mut f = PinFile { seeded: true, ..PinFile::default() };
        f.pins = vec![OwnPin::from_pinned(&pinned("A", None, Some(r"C:\a.exe"))), OwnPin::from_pinned(&pinned("B", None, Some(r"C:\b.exe")))];
        f.left = vec![OwnPin::from_pinned(&pinned("C", None, Some(r"C:\c.exe")))];
        let before = f.clone();
        let new = IconSource::Resource { file: PathBuf::from(r"C:\icons\new.ico"), index: 0 };
        assert!(f.set_link_icon(Path::new(r"c:\PINS\a.lnk"), &new));
        assert_eq!(f.pins[0].to_pinned().icon, new);
        assert_eq!((&f.pins[1], &f.left), (&before.pins[1], &before.left));
        assert!(!f.set_link_icon(Path::new(r"C:\pins\A.lnk"), &new), "the same icon again changes nothing");
        assert!(f.set_link_icon(Path::new(r"C:\pins\C.lnk"), &new) && f.left[0].to_pinned().icon == new);
        assert!(!f.set_link_icon(Path::new(r"C:\pins\other.lnk"), &new));
    }

    fn own(e: Effective) -> Vec<PinnedApp> {
        match e {
            Effective::Own(v) => v,
            other => panic!("not the dock's own list: {other:?}"),
        }
    }

    fn pinned(name: &str, aumid: Option<&str>, exe: Option<&str>) -> PinnedApp {
        PinnedApp {
            name: name.into(),
            aumid: aumid.map(str::to_lowercase),
            exe: exe.map(str::to_lowercase),
            launch: Launch::Link(PathBuf::from(format!(r"C:\pins\{name}.lnk"))),
            icon: IconSource::File(PathBuf::from(exe.unwrap_or("x.exe"))),
        }
    }

    fn dock_app(name: &str, key: &str, launch: Option<Launch>, pinned: bool) -> DockApp {
        DockApp { key: key.into(), name: name.into(), pinned, launch, icon: IconSource::Window(7), windows: vec![7], active: false }
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rf-dockpins-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn only_a_plain_store_exe_pin_is_repaired_and_the_original_start_pin_wins() {
        let id = "Demo_publisher!App";
        let path = PathBuf::from(r"C:\Apps\sample.exe");
        let plain = OwnPin { name: "Sample".into(), aumid: None, exe: Some(path.to_string_lossy().to_lowercase()),
            launch: LaunchRec::Exe { path: path.clone(), args: String::new() }, icon: IconRec::File { path: path.clone() }, screen: None };
        let mut pins = vec![plain.clone()];
        assert_eq!(repair_store_pins(&mut pins, |_| Some(id.into())), 1);
        assert_eq!(pins[0].icon, IconRec::Packaged { id: id.into() });
        assert_eq!(pins[0].launch, LaunchRec::Packaged { id: id.into() });
        let mut start = pins[0].clone();
        start.name = "From Start".into();
        let custom = OwnPin { icon: IconRec::File { path: "chosen.ico".into() }, ..plain.clone() };
        let args = OwnPin { launch: LaunchRec::Exe { path, args: "--profile work".into() }, ..plain.clone() };
        let mut pins = vec![plain, custom.clone(), start.clone(), args.clone()];
        assert_eq!(repair_store_pins(&mut pins, |_| Some(id.into())), 1);
        assert_eq!(pins, [custom, start, args]);
        assert_eq!(repair_store_pins(&mut pins, |_| panic!("nothing to repair")), 0);
        // the id a Store app's window set at run time does not stand in the way, a package's own id does
        let named = |id: &str| OwnPin { aumid: Some(id.into()), exe: Some(r"c:\apps\sample.exe".into()), launch: LaunchRec::Exe { path: r"C:\Apps\sample.exe".into(), args: String::new() },
            icon: IconRec::File { path: r"C:\Apps\sample.exe".into() }, name: "Sample".into(), screen: None };
        let mut pins = vec![named("desktop.runtime"), named("other_family!app")];
        assert_eq!(repair_store_pins(&mut pins, |_| Some(id.into())), 1);
        assert_eq!(pins[0].launch, LaunchRec::Packaged { id: id.into() });
        assert_eq!(pins[1], named("other_family!app"));
        // a stale Store pin on the left island is repaired too, and dropped if the middle island already holds that package
        let left_path = Path::new(r"C:\Apps\sample.exe");
        let mut left = vec![plain_pin_for_left(left_path)];
        assert_eq!(repair_store_pins_with(&mut left, &[], |_| Some(id.into())), 1);
        assert_eq!(left[0].launch, LaunchRec::Packaged { id: id.into() });
        let mut dup_left = vec![plain_pin_for_left(left_path)];
        assert_eq!(repair_store_pins_with(&mut dup_left, &left, |_| Some(id.into())), 1);
        assert!(dup_left.is_empty());
    }

    fn plain_pin_for_left(path: &Path) -> OwnPin {
        OwnPin { name: "Left Sample".into(), aumid: None, exe: Some(path.to_string_lossy().to_lowercase()),
            launch: LaunchRec::Exe { path: path.to_path_buf(), args: String::new() }, icon: IconRec::File { path: path.to_path_buf() }, screen: None }
    }

    #[test]
    fn a_desktop_shortcut_pin_saved_without_its_program_learns_it_from_the_shortcut() {
        // issue 3843: the pin of a desktop shortcut with its own icon was saved with no program and no app id. The app
        // running stood beside it as a second icon. The shortcut says both and its icon location too.
        let link = PathBuf::from(r"C:\pins\YapFast.lnk");
        let saved = OwnPin { name: "YapFast".into(), aumid: None, exe: None,
            launch: LaunchRec::Link { path: link.clone() }, icon: IconRec::File { path: link.clone() }, screen: None };
        let known = OwnPin { exe: Some(r"c:\apps\other.exe".into()), ..saved.clone() };
        let unreadable = OwnPin { name: "Gone".into(), launch: LaunchRec::Link { path: PathBuf::from(r"C:\pins\Gone.lnk") }, ..saved.clone() };
        let mut pins = vec![saved, known.clone(), unreadable.clone()];
        let read = |path: &Path, name: &str| {
            (path == link).then(|| PinnedApp {
                name: name.into(),
                aumid: None,
                exe: Some(r"c:\apps\yapfast.exe".into()),
                launch: Launch::Link(path.to_path_buf()),
                icon: IconSource::Resource { file: PathBuf::from(r"C:\icons\mine.ico"), index: 0 },
            })
        };
        assert_eq!(repair_link_pins(&mut pins, read), 1);
        assert_eq!(pins[0].exe.as_deref(), Some(r"c:\apps\yapfast.exe"));
        assert_eq!(pins[0].icon, IconRec::Resource { file: PathBuf::from(r"C:\icons\mine.ico"), index: 0 }, "the chosen icon stays");
        assert_eq!(pins[1], known, "a pin that knows its program is left alone");
        assert_eq!(pins[2], unreadable, "a shortcut that cannot be read changes nothing");
        assert_eq!(repair_link_pins(&mut pins, read), 0, "nothing more to repair");
    }

    #[test]
    fn an_app_dropped_on_the_left_island_stands_there_and_nowhere_else() {
        let (a, b) = (pinned("A", None, Some(r"c:\a.exe")), pinned("B", None, Some(r"c:\b.exe")));
        let mut f = PinFile::default();
        f.seed(&[a.clone(), b.clone()]);
        assert!(!f.to_json().contains("\"left\""), "a file with no left launchers is written as it always was");
        // a pin of the middle island dropped on the left island moves there, with the record the dock already had
        let running_a = DockApp { windows: vec![7], ..dock_app("A", r"c:\a.exe", Some(a.launch.clone()), true) };
        assert!(f.pin_left_app(&running_a));
        assert_eq!(f.alive(|_| true), [b.clone()]);
        assert_eq!(f.left_alive(|_| true), [a.clone()]);
        assert!(!f.pin_left_app(&running_a), "it is there already");
        assert!(f.is_pinned(&running_a), "its menu says it is on the dock");
        assert!(!f.pin(&running_a), "and it is not pinned a second time in the middle");
        // a running app with no pin gets one there; one that cannot be started again does not
        let c = dock_app("C", r"c:\c.exe", Some(Launch::Exe { path: PathBuf::from(r"c:\c.exe"), args: String::new() }), false);
        assert!(f.pin_left_app(&c));
        assert!(!f.pin_left_app(&dock_app("Ghost", "ghost", None, false)));
        assert_eq!(f.left.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["A", "C"]);
        // a file dropped there: the same launcher is not added twice, and one the middle island holds moves over
        assert!(!f.pin_left(OwnPin::from_pinned(&a)));
        assert!(f.pin_left(OwnPin::from_pinned(&b)));
        assert!(f.pins.is_empty() && f.left.len() == 3);
        // dragged to another place among the launchers (A, C, B): it takes the place of the one it is let go on, both ways
        let names = |f: &PinFile| f.left.iter().map(|p| p.name.clone()).collect::<Vec<_>>();
        let mut m = f.clone();
        let app_b = dock_app("B", r"c:\b.exe", Some(b.launch.clone()), true);
        assert!(m.move_left(&running_a, &app_b));
        assert_eq!(names(&m), ["C", "B", "A"]);
        assert!(m.move_left(&running_a, &c));
        assert_eq!(names(&m), ["A", "C", "B"]);
        assert!(!m.move_left(&running_a, &running_a));
        // the list survives the file, a launcher whose program is gone stays in it and out of the island
        let back = PinFile::parse(&f.to_json()).unwrap();
        assert_eq!(back, f);
        assert_eq!(back.left_alive(|p| !p.to_string_lossy().contains("C.lnk") && !p.to_string_lossy().ends_with("c.exe")).len(), 2);
        // dragged back onto the middle island it is a pin there again, last, and no longer on the left
        let mut h = back.clone();
        assert!(h.pin_middle_app(&running_a));
        assert_eq!(h.pins.last().map(|p| p.name.as_str()), Some("A"));
        assert!(h.find_left(&running_a).is_none() && !h.pin_middle_app(&running_a));
        // "Unpin" in a launcher's menu takes it off the dock
        let mut g = back.clone();
        assert!(g.unpin(&running_a));
        assert!(g.find_left(&running_a).is_none() && !g.is_pinned(&running_a));
        // an older file has no such list
        assert!(PinFile::parse(r#"{"version":1,"seeded":true,"pins":[]}"#).unwrap().left.is_empty());
    }

    #[test]
    fn a_pin_given_to_one_screen_is_that_screens_until_it_is_given_back() {
        let mut f = PinFile::default();
        f.seed(&[pinned("A", None, Some(r"c:\a.exe")), pinned("B", None, Some(r"c:\b.exe"))]);
        assert!(!f.to_json().contains("\"screen\""), "a list with no such pin is written as it always was");
        let a = dock_app("A", r"c:\a.exe", None, true);
        let left = r"\\?\DISPLAY#ABC1234#1".to_string();
        assert!(f.pin_on(&a, Some(left.clone()), |_| true));
        assert!(!f.pin_on(&a, Some(left.clone()), |_| true), "it is that screen's already");
        assert_eq!(f.pins.len(), 2, "the pin it had, not a second one");
        // the screen survives the file, and the island is told which pins have one
        let back = PinFile::parse(&f.to_json()).unwrap();
        assert_eq!(back, f);
        assert_eq!(back.alive_screens(|_| true), [(pinned("A", None, Some(r"c:\a.exe")), left.clone())]);
        // an app that is not pinned is pinned there, at the end; one that cannot be started is not
        let c = dock_app("C", r"c:\c.exe", Some(Launch::Exe { path: PathBuf::from(r"c:\c.exe"), args: String::new() }), false);
        assert!(f.pin_on(&c, Some(left.clone()), |_| true));
        assert_eq!(f.pins.last().and_then(|p| p.screen.clone()), Some(left.clone()));
        assert!(!f.pin_on(&dock_app("Ghost", "ghost", None, false), Some(left.clone()), |_| true));
        // a launcher of the left island is given to a screen and back in the same way, and stays a launcher
        let mut g = f.clone();
        assert!(g.pin_left_app(&a));
        assert!(g.pin_on(&a, None, |_| true) && !g.pin_on(&a, None, |_| true));
        assert!(g.alive_screens(|_| true).iter().all(|(p, _)| p.name != "A"));
        assert!(g.pin_on(&a, Some(left.clone()), |_| true));
        assert_eq!((g.pins.len(), g.left[0].screen.clone()), (2, Some(left.clone())));
        assert!(g.alive_screens(|_| true).iter().any(|(p, s)| p.name == "A" && *s == left), "the island is told of it with the pins");
        // given back, it is every dock's again; a second time changes nothing
        assert!(f.pin_on(&a, None, |_| true));
        assert!(!f.pin_on(&a, None, |_| true));
        assert_eq!(f.pins[0].screen, None);
        // a pin whose program is gone is on no dock, whatever its screen
        assert!(f.alive_screens(|p| !p.to_string_lossy().ends_with("c.exe")).is_empty());
        // a field this version does not know costs nothing, as `screen` costs an older version nothing
        let newer = PinFile::parse(r#"{"version":1,"seeded":true,"pins":[{"name":"Ok","launch":{"kind":"link","path":"a.lnk"},"icon":{"kind":"file","path":"a.exe"},"screen":"s","later":1}]}"#).unwrap();
        assert_eq!(newer.pins[0].screen.as_deref(), Some("s"));
    }

    #[test]
    fn a_screen_is_given_to_the_pin_whose_menu_it_is_and_to_no_neighbour() {
        let left = r"\\?\DISPLAY#ABC1234#1".to_string();
        let screens = |f: &PinFile| f.pins.iter().map(|p| p.screen.clone()).collect::<Vec<_>>();
        // three shortcuts to one program (put into the list directly: `pin` refuses the second, issue 4373)
        let exe = r"c:\tools\tool.exe";
        let mut f = PinFile { seeded: true, pins: ["One", "Two", "Three"].iter().map(|n| OwnPin::from_pinned(&pinned(n, None, Some(exe)))).collect(), ..PinFile::default() };
        // the island's app for the second pin: the pin's name and what it starts, the program as its key
        let two = dock_app("Two", exe, Some(pinned("Two", None, Some(exe)).launch), true);
        assert_eq!(f.find(&two), Some(1), "what it starts tells it from the two beside it");
        assert!(f.pin_on(&two, Some(left.clone()), |_| true));
        assert_eq!(screens(&f), [None, Some(left.clone()), None]);
        assert!(f.pin_on(&two, None, |_| true));
        assert_eq!(screens(&f), [None, None, None]);
        // a window of that program that no pin started: it could be any of the three, so none is touched
        let bare = dock_app("Tool", exe, Some(Launch::Exe { path: PathBuf::from(exe), args: String::new() }), false);
        assert!(!f.pin_on(&bare, Some(left.clone()), |_| true));
        assert_eq!(screens(&f), [None, None, None]);

        // a browser's pin and a window of one of its sites, which names the browser's program to be started again: to `find` the
        // site is the browser, which is pinned, so nothing is pinned, and the browser's pin is left alone
        let browser = r"c:\apps\chrome.exe";
        let mut f = PinFile::default();
        f.seed(&[pinned("Chrome", None, Some(browser))]);
        let site = dock_app("Mail", "chrome._crx_abc", Some(Launch::Exe { path: PathBuf::from(browser), args: "--app-id=abc".into() }), false);
        assert_eq!(f.find(&site), Some(0));
        assert!(!f.pin_on(&site, Some(left.clone()), |_| true));
        assert_eq!(screens(&f), [None]);
        // a site the shell knows by its id gets a pin of its own, and that one is this screen's
        let known = dock_app("Mail", "chrome._crx_abc", Some(Launch::Packaged("Chrome._crx_abc".into())), false);
        assert!(f.pin_on(&known, Some(left.clone()), |_| true));
        assert_eq!(screens(&f), [None, Some(left)]);
    }

    #[test]
    fn a_site_window_that_starts_as_its_browser_does_is_not_the_browsers_launcher() {
        // The browser is a launcher of the left island, and a window of one of its sites names nothing of its own, so its app has
        // the browser's name and starts the browser. By name and start it is the launcher; it is not.
        let start = Launch::Exe { path: PathBuf::from(r"c:\apps\browser.exe"), args: String::new() };
        let mut f = PinFile { seeded: true, ..PinFile::default() };
        assert!(f.pin_left_app(&dock_app("Browser", "0123456789abcdef", Some(start.clone()), false)));
        let site = dock_app("Browser", "11111111-2222-3333-4444-555555555555", Some(start), false);
        // "this screen only" for the site's window leaves the browser's launcher alone (and pins nothing: to `find` the site is
        // the browser, which is on the dock, as for "pin to the dock")
        assert!(!f.pin_on(&site, Some("left".into()), |_| true));
        assert_eq!((f.pins.len(), f.left[0].screen.clone()), (0, None));
        // the launcher's own app is the launcher, whatever window the island gave it
        let own = DockApp { pinned: true, ..site.clone() };
        assert!(f.pin_on(&own, Some("left".into()), |_| true));
        assert_eq!(f.left[0].screen.as_deref(), Some("left"));
        assert!(f.has_screen(&own) && !f.has_screen(&site), "and a drop of the site's window is not refused for the launcher's screen");
    }

    #[test]
    fn a_pin_keeps_its_screen_between_the_left_island_and_the_middle() {
        let mut f = PinFile::default();
        f.seed(&[pinned("A", None, Some(r"c:\a.exe")), pinned("B", None, Some(r"c:\b.exe"))]);
        let (a, b) = (dock_app("A", r"c:\a.exe", None, true), dock_app("B", r"c:\b.exe", None, true));
        assert!(f.pin_on(&a, Some("left".into()), |_| true));
        // (moving a pin changes no screen: it is on its screen's left island, and back in the middle on its screen's dock; a pin
        // of every dock stays one)
        assert!(f.pin_left_app(&a) && f.pin_left_app(&b));
        assert_eq!(f.left.iter().map(|p| (p.name.as_str(), p.screen.as_deref())).collect::<Vec<_>>(), [("A", Some("left")), ("B", None)]);
        assert!(f.has_screen(&a) && !f.has_screen(&b));
        assert!(f.pin_middle_app(&a) && f.pin_middle_app(&b));
        assert_eq!(f.pins.iter().map(|p| (p.name.as_str(), p.screen.as_deref())).collect::<Vec<_>>(), [("A", Some("left")), ("B", None)]);
    }

    #[test]
    fn pins_that_start_the_same_program_another_way_are_not_one_pin() {
        // issue 4373: shortcuts that start the same program with different arguments are three pins. The program alone
        // merged them, so removing one took another off and a removed one could not be pinned again.
        let exe = r"c:\windows\explorer.exe";
        let dir = std::env::temp_dir().join(format!("rf-pins-args-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let shortcut = |name: &str, args: &str| {
            let path = dir.join(format!("{name}.lnk"));
            write_shortcut(&path, exe, args);
            PinnedApp { launch: Launch::Link(path), ..pinned(name, None, Some(exe)) }
        };
        let hi = shortcut("Pwr Hi Perf", r#""C:\Pwr\Hi Perf.cmd""#);
        let lo = shortcut("Pwr Low", r#""C:\Pwr\Low.cmd""#);
        let mut f = PinFile::default();
        f.seed(&[hi.clone()]);
        assert!(f.pin_custom(OwnPin::from_pinned(&lo)), "the second shortcut is a pin of its own");
        assert!(!f.pin_custom(OwnPin::from_pinned(&lo)), "the same shortcut twice is still one pin");
        assert_eq!(f.pins.len(), 2);
        // unpinning the second takes the second off, not the first with the same program
        let lo_app = dock_app("Pwr Low", exe, Some(lo.launch.clone()), true);
        assert_eq!(f.find(&lo_app), Some(1));
        assert!(f.unpin(&lo_app));
        assert_eq!(f.pins.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Pwr Hi Perf"]);
        assert!(f.pin_custom(OwnPin::from_pinned(&lo)), "and it can be pinned again");
        // the same program with other arguments is another launcher too
        let cmd = PathBuf::from(r"C:\Windows\System32\cmd.exe");
        let one = OwnPin { name: "One".into(), aumid: None, exe: Some(cmd.to_string_lossy().to_lowercase()),
            launch: LaunchRec::Exe { path: cmd.clone(), args: "/c one.cmd".into() }, icon: IconRec::File { path: cmd.clone() }, screen: None };
        let two = OwnPin { name: "Two".into(), launch: LaunchRec::Exe { path: cmd.clone(), args: "/c two.cmd".into() }, ..one.clone() };
        let mut g = PinFile::default();
        assert!(g.pin_custom(one) && g.pin_custom(two));
        assert_eq!(g.pins.len(), 2);
        // two shortcut files that start the program the same way are one app (the taskbar's Chrome and the Start menu's)
        let mut h = PinFile::default();
        assert!(h.pin_custom(OwnPin::from_pinned(&shortcut("Chrome", "--profile-directory=\"Default\""))));
        assert!(!h.pin_custom(OwnPin::from_pinned(&shortcut("Google Chrome", ""))));
        assert!(h.pin_custom(OwnPin::from_pinned(&shortcut("Chrome, work", "--profile-directory=\"Profile 1\""))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn write_shortcut(path: &Path, target: &str, args: &str) {
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile};
        use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
        use windows::core::{Interface, PCWSTR};
        crate::shell::ensure_com();
        let w = |s: &str| crate::wide::wide(s);
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
            link.SetPath(PCWSTR(w(target).as_ptr())).unwrap();
            link.SetArguments(PCWSTR(w(args).as_ptr())).unwrap();
            let file: IPersistFile = link.cast().unwrap();
            file.Save(PCWSTR(crate::wide::wide(path).as_ptr()), true).unwrap();
        }
    }

    #[test]
    fn a_pin_survives_the_round_trip_through_json() {
        let p = pinned("Paint", Some("Microsoft.Paint_8wekyb3d8bbwe!App"), None);
        let mut p2 = pinned("Chrome", None, Some(r"C:\a\chrome.exe"));
        p2.launch = Launch::Exe { path: PathBuf::from(r"C:\a\chrome.exe"), args: "--x".into() };
        p2.icon = IconSource::Resource { file: PathBuf::from(r"C:\a\chrome.exe"), index: 3 };
        let mut f = PinFile::default();
        f.seed(&[p.clone(), p2.clone()]);
        let back = PinFile::parse(&f.to_json()).unwrap();
        assert_eq!(back, f);
        assert_eq!(back.pins[0].to_pinned(), p);
        assert_eq!(back.pins[1].to_pinned(), p2);
    }

    #[test]
    fn seeded_shortcuts_are_copies_so_that_unpinning_in_windows_does_not_take_the_docks_pin_away() {
        let mut exe_pin = pinned("Moved", None, Some("m.exe"));
        exe_pin.launch = Launch::Exe { path: PathBuf::from("m.exe"), args: "--a".into() };
        let mut pkg = pinned("Store", Some("a_b!c"), None);
        pkg.launch = Launch::Packaged("a_b!c".into());
        let taskbar = vec![pinned("A", None, Some("a.exe")), exe_pin.clone(), pkg.clone(), pinned("NoCopy", None, Some("n.exe"))];
        let mut asked: Vec<PathBuf> = Vec::new();
        let local = localize_links(taskbar, |f| {
            asked.push(f.to_path_buf());
            (!f.to_string_lossy().contains("NoCopy")).then(|| PathBuf::from(r"D:\cfg\dock-pins").join(f.file_name().unwrap()))
        });
        assert_eq!(asked.len(), 2, "only shortcuts are copied");
        assert_eq!(local[0].launch, Launch::Link(PathBuf::from(r"D:\cfg\dock-pins\A.lnk")));
        assert_eq!(local[1], exe_pin, "a program pin is left alone");
        assert_eq!(local[2], pkg, "a package pin is left alone");
        assert_eq!(local[3].launch, Launch::Link(PathBuf::from(r"C:\pins\NoCopy.lnk")), "a failed copy keeps the original");
        // and the copies are what the island checks for existence
        let mut f = PinFile::default();
        f.seed(&local);
        let shown = f.alive(|p| p.starts_with(r"D:\cfg\dock-pins"));
        assert_eq!(shown.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), vec!["A", "Store"], "the copy exists; the original and the program pin do not; a package pin always does");
    }

    #[test]
    fn a_packaged_pin_and_a_shell_place_icon_keep_their_kind() {
        let mut p = pinned("Paint", Some("a_b!c"), None);
        p.launch = Launch::Packaged("A_b!c".into());
        p.icon = IconSource::Packaged("A_b!c".into());
        assert_eq!(OwnPin::from_pinned(&p).to_pinned(), p);
        p.icon = IconSource::Shell("shell:RecycleBinFolder".into());
        assert_eq!(OwnPin::from_pinned(&p).to_pinned(), p);
    }

    #[test]
    fn an_entry_that_cannot_be_read_costs_only_itself_and_a_wrong_file_is_no_file() {
        let text = r#"{"version":1,"seeded":true,"pins":[{"name":"Ok","launch":{"kind":"link","path":"a.lnk"},"icon":{"kind":"file","path":"a.exe"}},{"name":"Bad","launch":{"kind":"nonsense"},"icon":{"kind":"file","path":"x"}},{"name":"  ","launch":{"kind":"link","path":"b.lnk"},"icon":{"kind":"file","path":"b"}}]}"#;
        let f = PinFile::parse(text).unwrap();
        assert!(f.seeded);
        assert_eq!(f.pins.len(), 1);
        assert_eq!(f.pins[0].name, "Ok");
        assert!(PinFile::parse("{ not json").is_none());
        assert!(PinFile::parse("[1, 2]").is_none());
    }

    #[test]
    fn seeding_happens_once_and_an_empty_list_after_it_is_the_users_choice() {
        let mut f = PinFile::default();
        f.seed(&[pinned("A", None, Some("a.exe")), pinned("B", None, Some("b.exe"))]);
        assert!(f.seeded);
        assert_eq!(f.pins.len(), 2);
        f.pins.clear();
        f.seed(&[pinned("C", None, Some("c.exe"))]);
        assert!(f.pins.is_empty(), "the user took them all off; the taskbar does not refill the list");
    }

    #[test]
    fn the_seed_keeps_every_pin_the_taskbar_returned() {
        let many: Vec<PinnedApp> = (0..42).map(|i| pinned(&format!("A{i}"), None, Some(&format!("a{i}.exe")))).collect();
        let mut f = PinFile::default();
        f.seed(&many);
        assert_eq!(f.pins.len(), many.len());
        assert_eq!(f.pins[41].name, "A41");
    }

    #[test]
    fn a_running_app_is_found_by_the_surest_identity_first() {
        let mut f = PinFile::default();
        f.seed(&[
            pinned("Chrome", None, Some(r"C:\a\chrome.exe")),
            pinned("Code", Some("Microsoft.VisualStudioCode"), Some(r"C:\b\code.exe")),
            pinned("Notepad", None, Some(r"C:\n\notepad.exe")),
        ]);
        // by AppUserModelID (the group key of a running window)
        assert_eq!(f.find(&dock_app("x", "microsoft.visualstudiocode", None, true)), Some(1));
        // by program (the group key is the program path)
        assert_eq!(f.find(&dock_app("x", r"c:\a\chrome.exe", None, true)), Some(0));
        // by the program the app starts (a window that names itself at run time)
        let a = dock_app("x", "some.other.id", Some(Launch::Exe { path: PathBuf::from(r"C:\N\Notepad.exe"), args: String::new() }), true);
        assert_eq!(f.find(&a), Some(2));
        // by name, last, and only for an app the dock shows as pinned
        assert_eq!(f.find(&dock_app("chrome", "unknown", None, true)), Some(0));
        assert_eq!(f.find(&dock_app("chrome", "unknown", None, false)), None, "another program with the same name is not the pinned one");
        assert_eq!(f.find(&dock_app("Unknown", "unknown", None, false)), None);
        assert_eq!(f.find(&dock_app("", "", None, false)), None, "an empty name matches nothing");
    }

    #[test]
    fn a_pin_whose_shortcut_is_gone_is_replaced_when_the_app_is_pinned_again() {
        let mut f = PinFile { seeded: true, ..PinFile::default() };
        let old_link = PathBuf::from(r"C:\cfg\pins\Firefox (3).lnk");
        f.pins.push(OwnPin {
            name: "Firefox".into(),
            aumid: None,
            exe: Some(r"c:\program files\mozilla firefox\firefox.exe".into()),
            launch: LaunchRec::Link { path: old_link.clone() },
            icon: IconRec::File { path: old_link.clone() },
            screen: None,
        });
        let firefox = PathBuf::from(r"C:\Program Files\Mozilla Firefox\firefox.exe");
        let app = dock_app("Firefox", r"c:\program files\mozilla firefox\firefox.exe", Some(Launch::Exe { path: firefox.clone(), args: String::new() }), false);
        let gone = |p: &Path| p != old_link.as_path();
        assert!(f.alive_indices(gone).is_empty(), "the dock no longer shows it");
        assert!(f.pin_with(&app, gone), "pinned again: the dead pin is replaced");
        assert_eq!(f.pins.len(), 1, "replaced, not added beside it");
        assert_eq!(f.alive_indices(gone), vec![0]);
        assert!(!f.pin_with(&app, gone), "now alive: a second pin does nothing");
    }

    #[test]
    fn pinning_a_running_app_makes_a_pin_that_starts_it_and_a_second_pin_does_nothing() {
        let mut f = PinFile { seeded: true, ..PinFile::default() };
        let app = dock_app("Notepad", r"c:\n\notepad.exe", Some(Launch::Exe { path: PathBuf::from(r"C:\N\notepad.exe"), args: String::new() }), false);
        assert!(f.pin(&app));
        assert!(!f.pin(&app), "already on the list");
        let p = f.pins[0].to_pinned();
        assert_eq!(p.name, "Notepad");
        assert_eq!(p.exe.as_deref(), Some(r"c:\n\notepad.exe"));
        assert_eq!(p.launch, Launch::Exe { path: PathBuf::from(r"C:\N\notepad.exe"), args: String::new() });
        // a window's own icon is not kept: the program's is
        assert_eq!(p.icon, IconSource::File(PathBuf::from(r"C:\N\notepad.exe")));
        // and it is found again as a running app with the same key
        assert!(f.is_pinned(&app));
    }

    #[test]
    fn a_classic_app_pinned_from_its_window_keeps_its_id_when_it_is_closed() {
        // Visual Studio's jump list is named by the id its windows carry. The pin kept only the program, so with the app closed the
        // menu looked for a list named by the program's path, which does not exist, and showed no Pinned and no Recent.
        const DEVENV: &str = r"C:\Program Files\Microsoft Visual Studio\18\Community\Common7\IDE\devenv.exe";
        let mut f = PinFile { seeded: true, ..PinFile::default() };
        let running = dock_app("Devenv", "VisualStudio.e4cb6bf8", Some(Launch::Exe { path: PathBuf::from(DEVENV), args: String::new() }), false);
        assert!(f.pin(&running));
        assert_eq!(f.pins[0].aumid.as_deref(), Some("visualstudio.e4cb6bf8"));
        assert_eq!(f.pins[0].exe, Some(DEVENV.to_lowercase()), "a window that names itself otherwise is still matched by its program");
        assert!(f.is_pinned(&running));
        let items = super::super::model::merge(&[f.pins[0].to_pinned()], vec![], 0);
        let super::super::model::DockItem::App(closed) = &items[0] else { panic!("the pin is not shown") };
        assert!(!closed.running());
        assert_eq!(crate::jumplists::AppKey::from_dock_app(closed).aumid.as_deref(), Some("visualstudio.e4cb6bf8"));
    }

    #[test]
    fn a_pin_that_starts_the_program_takes_no_id_from_a_path_a_process_or_a_site() {
        let exe = r"C:\B\browser.exe";
        for key in [r"c:\b\browser.exe", r"c:\b\helper.exe", "pid:5", "", "chrome._crx_abc", "firefox:taskbartab", "0b0e4c1a-1111-2222-3333-444455556666"] {
            let app = dock_app("Browser", key, Some(Launch::Exe { path: PathBuf::from(exe), args: String::new() }), false);
            assert_eq!(pin_from_app(&app).unwrap().aumid, None, "{key}");
        }
        // (a program with no folder in its name is its own key too)
        let bare = dock_app("Notepad", "n.exe", Some(Launch::Exe { path: PathBuf::from("n.exe"), args: String::new() }), false);
        assert_eq!(pin_from_app(&bare).unwrap().aumid, None);
    }

    #[test]
    fn a_running_site_is_pinned_beside_its_browser_and_never_in_its_place() {
        const SITE: &str = "0b0e4c1a-1111-2222-3333-444455556666";
        let exe = r"C:\B\browser.exe";
        let browser = OwnPin::from_pinned(&PinnedApp {
            name: "Browser".into(),
            aumid: Some("0123456789abcdef".into()),
            exe: Some(exe.to_lowercase()),
            launch: Launch::Exe { path: exe.into(), args: String::new() },
            icon: IconSource::File(exe.into()),
        });
        let with_browser = || PinFile { seeded: true, pins: vec![browser.clone()], ..PinFile::default() };
        // the site's running window, known by its Start menu shortcut (`model::use_site_shortcuts`)
        let (link, picture) = (Launch::Link(PathBuf::from(r"C:\Start\Web Apps\Example.lnk")), IconSource::File(PathBuf::from(r"C:\icons\example.ico")));
        let site = DockApp { icon: picture.clone(), ..dock_app("Example", SITE, Some(link.clone()), false) };
        let mut f = with_browser();
        assert!(!f.is_pinned(&site) && !f.unpin(&site), "the browser's pin is not the site's");
        // moved to the left island: a launcher of its own, with its id, and the browser's pin stays where it is
        assert!(f.pin_left_app(&site));
        assert_eq!((f.pins.as_slice(), f.left[0].aumid.as_deref()), (std::slice::from_ref(&browser), Some(SITE)));
        // while its shortcut is not known yet it starts as the browser does: a drag to the left island moves nothing and adds nothing
        let mut f = with_browser();
        assert!(!f.pin_left_app(&dock_app("Browser", SITE, Some(Launch::Exe { path: exe.into(), args: String::new() }), false)));
        assert_eq!((f.pins.as_slice(), f.left.len()), (std::slice::from_ref(&browser), 0));
        // "Pin to the dock" and "Pin to this screen only" pin the site, with its id
        assert!(f.pin(&site) && !f.pin(&site) && f.pin_on(&site, Some("side".into()), |_| true));
        assert_eq!(f.pins.iter().map(|p| (p.name.as_str(), p.aumid.as_deref(), p.screen.as_deref())).collect::<Vec<_>>(), [("Browser", Some("0123456789abcdef"), None), ("Example", Some(SITE), Some("side"))]);
        // its window closed and the file read again: the pin is there, with the site's name and picture, and starts the site
        let read = PinFile::parse(&f.to_json()).unwrap();
        let items = super::super::model::merge(&read.alive(|_| true), vec![], 0);
        let super::super::model::DockItem::App(idle) = &items[1] else { panic!("the pin is not shown") };
        assert_eq!((idle.name.as_str(), idle.pinned, idle.running(), &idle.launch, &idle.icon), ("Example", true, false, &Some(link), &picture));
        // "Remove" takes that pin and no other
        assert!(f.unpin(&site));
        assert_eq!(f.pins, [browser]);
    }

    #[test]
    fn a_packaged_app_is_pinned_by_its_package_id() {
        let mut f = PinFile { seeded: true, ..PinFile::default() };
        let id = "Microsoft.Paint_8wekyb3d8bbwe!App";
        let mut app = dock_app("Paint", &id.to_lowercase(), Some(Launch::Packaged(id.into())), false);
        app.icon = IconSource::Packaged(id.into());
        assert!(f.pin(&app));
        let p = &f.pins[0];
        assert_eq!(p.aumid.as_deref(), Some("microsoft.paint_8wekyb3d8bbwe!app"));
        assert_eq!(p.launch, LaunchRec::Packaged { id: id.into() });
        assert!(f.unpin(&app));
        assert!(f.pins.is_empty());
    }

    #[test]
    fn an_app_that_cannot_be_started_is_not_pinned() {
        let mut f = PinFile { seeded: true, ..PinFile::default() };
        assert!(!f.pin(&dock_app("Mystery", "pid:5", None, false)));
        assert!(f.pins.is_empty());
        assert!(pin_from_app(&dock_app("Mystery", "pid:5", None, false)).is_none());
    }

    #[test]
    fn unpinning_takes_the_one_pin_and_says_when_there_was_none() {
        let mut f = PinFile::default();
        f.seed(&[pinned("A", None, Some("a.exe")), pinned("B", None, Some("b.exe"))]);
        assert!(f.unpin(&dock_app("B", "b.exe", None, true)));
        assert_eq!(f.pins.len(), 1);
        assert!(!f.unpin(&dock_app("B", "b.exe", None, true)));
    }

    #[test]
    fn pins_whose_program_is_gone_stay_in_the_file_and_out_of_the_island() {
        let mut f = PinFile::default();
        f.seed(&[pinned("Here", None, Some("here.exe")), pinned("Gone", None, Some("gone.exe"))]);
        f.pins.push(OwnPin { name: "Store".into(), aumid: Some("a_b!c".into()), exe: None, launch: LaunchRec::Packaged { id: "a_b!c".into() }, icon: IconRec::Packaged { id: "a_b!c".into() }, screen: None });
        let shown = f.alive(|p| p.to_string_lossy().contains("Here"));
        assert_eq!(shown.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), vec!["Here", "Store"]);
        assert_eq!(f.pins.len(), 3);
    }

    #[test]
    fn the_island_follows_the_taskbar_until_the_file_is_seeded() {
        let dir = tmp("effective");
        let path = dir.join(FILE);
        assert_eq!(effective(&path, |_| true), Effective::Taskbar, "no file");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "{ broken").unwrap();
        assert_eq!(effective(&path, |_| true), Effective::Unreadable, "an unreadable file is not the list, nor the taskbar's");
        let mut f = PinFile::default();
        f.pins.push(OwnPin::from_pinned(&pinned("A", None, Some("a.exe"))));
        save(&path, &f).unwrap();
        assert_eq!(effective(&path, |_| true), Effective::Taskbar, "a file that was never seeded is not in force");
        f.seeded = true;
        save(&path, &f).unwrap();
        assert_eq!(own(effective(&path, |_| true)).len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_first_change_seeds_from_the_taskbar_and_applies_the_edit() {
        let dir = tmp("first");
        let path = dir.join(FILE);
        let taskbar = vec![pinned("A", None, Some("a.exe")), pinned("B", None, Some("b.exe"))];
        let app = dock_app("Notepad", "n.exe", Some(Launch::Exe { path: PathBuf::from("n.exe"), args: String::new() }), false);
        let out = change(&path, || Some(taskbar.clone()), |p| p, |f| f.pin(&app));
        assert_eq!(out, Ok(Changed::Written));
        let f = match load_checked(&path) {
            Loaded::Found(f) => f,
            other => panic!("{other:?}"),
        };
        assert!(f.seeded);
        assert_eq!(f.pins.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), vec!["A", "B", "Notepad"]);
        // the second change does not ask the taskbar again
        let out = change(&path, || panic!("seeded already"), |p| p, |f| f.unpin(&dock_app("A", "a.exe", None, true)));
        assert_eq!(out, Ok(Changed::Written));
        assert_eq!(own(effective(&path, |_| true)).len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_change_whose_taskbar_read_failed_writes_nothing() {
        let dir = tmp("failed");
        let path = dir.join(FILE);
        let out = change(&path, || None, |p| p, |f| f.pin(&dock_app("X", "x.exe", Some(Launch::Exe { path: PathBuf::from("x.exe"), args: String::new() }), false)));
        assert_eq!(out, Err(ChangeError::TaskbarUnavailable));
        assert!(!path.exists() && !dir.exists(), "not even the folder");
    }

    #[test]
    fn an_unreadable_file_is_set_aside_not_written_over() {
        let dir = tmp("broken");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE);
        std::fs::write(&path, "{ the user's own words, damaged").unwrap();
        let out = change(&path, || Some(vec![pinned("A", None, Some("a.exe"))]), |p| p, |f| f.unpin(&dock_app("A", "a.exe", None, true)));
        assert_eq!(out, Ok(Changed::Written));
        let kept = std::fs::read_to_string(dir.join(format!("{FILE}.broken"))).unwrap();
        assert!(kept.contains("damaged"), "the old file is still there, under another name");
        assert!(own(effective(&path, |_| true)).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unpinning_what_is_not_pinned_changes_nothing_on_disk() {
        let dir = tmp("same");
        let path = dir.join(FILE);
        change(&path, || Some(vec![pinned("A", None, Some("a.exe"))]), |p| p, |_| true).unwrap();
        let before = std::fs::read_to_string(&path).unwrap();
        let out = change(&path, || None, |p| p, |f| f.unpin(&dock_app("Nope", "nope.exe", None, false)));
        assert_eq!(out, Ok(Changed::Same));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_change_that_changes_nothing_copies_no_shortcut() {
        // the first change seeds from the taskbar; its edit finds nothing to do (an unpin of an app that is on no pin): the seeding is
        // not written and the shortcuts are not copied (a copy would be left in the config folder for nothing)
        let dir = tmp("nocopy");
        let path = dir.join(FILE);
        let copies = std::cell::Cell::new(0usize);
        let out = change(
            &path,
            || Some(vec![pinned("A", None, Some("a.exe")), pinned("B", None, Some("b.exe"))]),
            |p| {
                copies.set(copies.get() + p.len());
                p
            },
            |f| f.unpin(&dock_app("Nope", "nope.exe", None, false)),
        );
        assert_eq!(out, Ok(Changed::Same));
        assert_eq!(copies.get(), 0, "no shortcut was copied");
        assert!(!path.exists() && !dir.exists());
    }

    #[test]
    fn the_seeded_shortcuts_are_copied_once_the_change_is_made_and_a_removed_pin_is_not() {
        let dir = tmp("copyafter");
        let path = dir.join(FILE);
        let asked: std::cell::RefCell<Vec<String>> = Default::default();
        let out = change(
            &path,
            || Some(vec![pinned("A", None, Some("a.exe")), pinned("B", None, Some("b.exe"))]),
            |p| {
                asked.borrow_mut().extend(p.iter().map(|x| x.name.clone()));
                localize_links(p, |f| Some(PathBuf::from(r"D:\cfg\dock-pins").join(f.file_name().unwrap())))
            },
            |f| f.unpin(&dock_app("A", "a.exe", None, true)),
        );
        assert_eq!(out, Ok(Changed::Written));
        assert_eq!(*asked.borrow(), vec!["B".to_string()], "only the pin that stays is copied");
        let shown = own(effective(&path, |_| true));
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].launch, Launch::Link(PathBuf::from(r"D:\cfg\dock-pins\B.lnk")));
        // a later change does not copy again
        let again = change(&path, || panic!("seeded already"), |_| panic!("not seeded by this change"), |f| f.pin(&dock_app("C", "c.exe", Some(Launch::Exe { path: PathBuf::from("c.exe"), args: String::new() }), false)));
        assert_eq!(again, Ok(Changed::Written));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_empty_taskbar_read_is_believed_only_when_the_folder_was_listed_and_no_shortcut_was_unreadable() {
        assert!(empty_read_is_believable(true, 0), "a folder with no pins in it, or none at all");
        assert!(!empty_read_is_believable(false, 0), "the folder could not be listed: not 'no pins'");
        assert!(!empty_read_is_believable(true, 2), "shortcuts were there and could not be read");
    }

    #[test]
    fn a_shortcut_that_cannot_be_read_twice_in_a_row_is_taken_for_broken() {
        let a = vec!["Broken.lnk".to_string()];
        assert!(unreadable_lasts(&a, &a.clone()), "the same shortcut failed again: broken, left out");
        assert!(!unreadable_lasts(&a, &[]), "it could be read the second time: it was held for a moment");
        assert!(!unreadable_lasts(&a, &["Other.lnk".to_string()]), "another one failed: still a passing failure");
        assert!(!unreadable_lasts(&[], &[]), "nothing was unreadable: nothing to decide here");
    }

    #[test]
    fn writes_leave_no_temporary_file_behind() {
        let dir = tmp("tmp");
        let path = dir.join(FILE);
        save(&path, &PinFile::default()).unwrap();
        let names: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names, vec![FILE.to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod relocate_tests {
    use super::relocated;
    use std::path::{Path, PathBuf};

    #[test]
    fn a_program_that_moved_to_a_newer_version_folder_is_found_there() {
        let base = Path::new(r"C:\Users\u\AppData\Local\Discord");
        let dirs = vec![base.join("app-1.0.9120"), base.join("app-1.0.9130"), base.join("app-1.0.10"), base.join("packages")];
        let have = |f: &Path| f.ends_with("Discord.exe") && !f.starts_with(base.join("app-1.0.9120"));
        let found = relocated(&base.join(r"app-1.0.9120\Discord.exe"), |_| dirs.clone(), have);
        assert_eq!(found, Some(base.join(r"app-1.0.9130\Discord.exe")), "the newest, numbers compared as numbers");
        // not a versioned folder: nothing is guessed
        let plain = Path::new(r"C:\Program Files\App\bin\app.exe");
        assert_eq!(relocated(plain, |_| vec![PathBuf::from(r"C:\Program Files\App\bin2")], |_| true), None);
        // another kind of folder beside it is not taken for a version of it
        let other = vec![base.join("packages"), base.join("tools-2.0")];
        assert_eq!(relocated(&base.join(r"app-1.0.9120\Discord.exe"), |_| other.clone(), |_| true), None);
    }

    #[test]
    fn heal_points_a_pin_at_the_new_version_and_writes_the_file() {
        use super::{IconRec, LaunchRec, OwnPin, PinFile, heal, load_checked, save, Loaded};
        let root = std::env::temp_dir().join(format!("rf-heal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let new_dir = root.join("App").join("app-2.0.1");
        std::fs::create_dir_all(&new_dir).unwrap();
        std::fs::create_dir_all(root.join("App").join("app-2.0.0")).unwrap();
        std::fs::write(new_dir.join("App.exe"), b"").unwrap();
        let old = root.join("App").join("app-1.9.0").join("App.exe");
        let pin = OwnPin {
            name: "App".into(),
            aumid: None,
            exe: Some(old.to_string_lossy().to_lowercase()),
            launch: LaunchRec::Exe { path: old.clone(), args: String::new() },
            icon: IconRec::File { path: old.clone() },
            screen: None,
        };
        let file_path = root.join("dock-pins.json");
        save(&file_path, &PinFile { version: 1, seeded: true, pins: vec![pin], left: Vec::new() }).unwrap();
        assert_eq!(heal(&file_path), 1);
        let Loaded::Found(f) = load_checked(&file_path) else { panic!("the file is gone") };
        let want = new_dir.join("App.exe");
        assert_eq!(f.pins[0].launch, LaunchRec::Exe { path: want.clone(), args: String::new() });
        assert_eq!(f.pins[0].exe, Some(want.to_string_lossy().to_lowercase()));
        assert_eq!(f.pins[0].icon, IconRec::File { path: want });
        assert_eq!(heal(&file_path), 0, "nothing more to move");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn heal_moves_an_addons_pin_while_the_older_version_is_still_there() {
        use super::{IconRec, LaunchRec, Loaded, OwnPin, PinFile, heal, load_checked, save};
        let root = std::env::temp_dir().join(format!("rf-heal-addon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let addon = root.join("addons").join("term");
        let program = |version: &str| addon.join(version).join("term.exe");
        for version in ["0.1.9", "0.2.0"] {
            std::fs::create_dir_all(addon.join(version)).unwrap();
            std::fs::write(program(version), b"").unwrap();
        }
        let pin = |version: &str| OwnPin {
            name: "Term".into(),
            aumid: None,
            exe: Some(program(version).to_string_lossy().to_lowercase()),
            launch: LaunchRec::Exe { path: program(version), args: String::new() },
            icon: IconRec::File { path: program(version) },
            screen: None,
        };
        let file_path = root.join("dock-pins.json");
        let pins = |pins: Vec<OwnPin>| save(&file_path, &PinFile { version: 1, seeded: true, pins, left: Vec::new() }).unwrap();
        let now = || {
            let Loaded::Found(f) = load_checked(&file_path) else { panic!("the file is gone") };
            f.pins
        };
        // the older version is the one in use: the pin stays
        std::fs::write(addon.join("installed.json"), br#"{"version":"0.1.9","exe":"term.exe"}"#).unwrap();
        pins(vec![pin("0.1.9")]);
        assert_eq!(heal(&file_path), 0);
        // updated while it ran, so 0.1.9 could not be removed
        std::fs::write(addon.join("installed.json"), br#"{"version":"0.2.0","exe":"term.exe"}"#).unwrap();
        assert_eq!(heal(&file_path), 1);
        assert_eq!(now(), vec![pin("0.2.0")]);
        assert_eq!(heal(&file_path), 0, "nothing more to move");
        // both pinned by hand: not the same pin twice
        pins(vec![pin("0.1.9"), pin("0.2.0")]);
        assert_eq!(heal(&file_path), 0);
        assert_eq!(now(), vec![pin("0.1.9"), pin("0.2.0")]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn heal_gives_a_saved_firefox_pin_its_own_icon_back() {
        use super::{IconRec, LaunchRec, Loaded, OwnPin, PinFile, heal, load_checked, save};
        let root = std::env::temp_dir().join(format!("rf-heal-firefox-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let firefox = PathBuf::from(r"C:\Program Files\Mozilla Firefox\firefox.exe");
        let site = PathBuf::from(r"C:\Users\u\AppData\Roaming\Mozilla\Firefox\Profiles\abc\taskbartabs\icons\site.ico");
        let pin = |name: &str, program: PathBuf, icon: PathBuf| OwnPin {
            name: name.into(),
            aumid: None,
            exe: Some(program.to_string_lossy().to_lowercase()),
            launch: LaunchRec::Exe { path: program, args: String::new() },
            icon: IconRec::File { path: icon },
            screen: None,
        };
        let custom = PathBuf::from(r"C:\icons\mine.ico");
        let other = PathBuf::from(r"C:\Apps\Other\other.exe");
        let pins = vec![pin("Firefox", firefox.clone(), site.clone()), pin("Firefox custom", firefox.clone(), custom.clone()), pin("Other", other, site)];
        let file_path = root.join("dock-pins.json");
        save(&file_path, &PinFile { version: 1, seeded: true, pins, left: Vec::new() }).unwrap();
        assert_eq!(heal(&file_path), 1);
        let Loaded::Found(f) = load_checked(&file_path) else { panic!("the file is gone") };
        assert_eq!(f.pins[0].icon, IconRec::File { path: firefox });
        assert_eq!(f.pins[1].icon, IconRec::File { path: custom }, "a chosen picture stays");
        assert!(matches!(&f.pins[2].icon, IconRec::File { path } if path.to_string_lossy().ends_with("site.ico")), "another program is left alone");
        assert_eq!(heal(&file_path), 0, "nothing more to repair");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn heal_keeps_the_site_icon_of_a_firefox_web_app_pinned_from_start() {
        // issue 2678: pinning a Firefox web app from its Start menu shortcut keeps the shortcut's program in `exe`, which is
        // firefox.exe; the pin is the site's own, so its taskbartabs icon must not be taken for one on the browser's pin
        use super::{IconRec, LaunchRec, Loaded, OwnPin, PinFile, heal, load_checked, save};
        let root = std::env::temp_dir().join(format!("rf-heal-firefox-site-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let firefox = PathBuf::from(r"C:\Program Files\Mozilla Firefox\firefox.exe");
        let site_ico = PathBuf::from(r"C:\Users\u\AppData\Roaming\Mozilla\Firefox\Profiles\abc\taskbartabs\icons\site.ico");
        let site = |name: &str, aumid: &str| OwnPin {
            name: name.into(),
            aumid: Some(aumid.into()),
            exe: Some(firefox.to_string_lossy().to_lowercase()),
            launch: LaunchRec::Link { path: PathBuf::from(format!(r"C:\cfg\dock-pins\{name}.lnk")) },
            icon: IconRec::Resource { file: site_ico.clone(), index: 0 },
            screen: None,
        };
        let plain_uuid = "123e4567-e89b-12d3-a456-426614174000";
        let packaged_site = "mozilla.firefox_n80bbvh6b1yt2!app:taskbartab-123e4567-e89b-12d3-a456-426614174000";
        let pins = vec![site("YouTube Music", plain_uuid), site("Gmail", packaged_site)];
        let file_path = root.join("dock-pins.json");
        save(&file_path, &PinFile { version: 1, seeded: true, pins: pins.clone(), left: Vec::new() }).unwrap();
        assert_eq!(heal(&file_path), 0, "the site pins keep their own icon");
        let Loaded::Found(f) = load_checked(&file_path) else { panic!("the file is gone") };
        assert_eq!(f.pins, pins);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn heal_stands_the_program_in_for_a_missing_icon_file() {
        // issue 5128: an MSI update removed the installer folder the pin's icon lived in, the program itself stayed
        use super::{IconRec, LaunchRec, Loaded, OwnPin, PinFile, heal, load_checked, save};
        let root = std::env::temp_dir().join(format!("rf-heal-icon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let program = root.join("frame-rust.exe");
        std::fs::write(&program, b"x").unwrap();
        let kept_icon = root.join("mine.ico");
        std::fs::write(&kept_icon, b"x").unwrap();
        let pin = |name: &str, icon: PathBuf| OwnPin {
            name: name.into(),
            aumid: None,
            exe: Some(program.to_string_lossy().to_lowercase()),
            launch: LaunchRec::Exe { path: program.clone(), args: String::new() },
            icon: IconRec::File { path: icon },
            screen: None,
        };
        let gone = root.join("Microsoft").join("Installer").join("{old-product}").join("AppIcon.ico");
        let pins = vec![pin("Gone", gone), pin("Kept", kept_icon.clone()), pin("Chosen", root.join("mine-gone.ico"))];
        let file_path = root.join("dock-pins.json");
        save(&file_path, &PinFile { version: 1, seeded: true, pins, left: Vec::new() }).unwrap();
        assert_eq!(heal(&file_path), 1);
        let Loaded::Found(f) = load_checked(&file_path) else { panic!("the file is gone") };
        assert_eq!(f.pins[0].icon, IconRec::File { path: program });
        assert_eq!(f.pins[1].icon, IconRec::File { path: kept_icon }, "an icon file that is still there stays");
        assert!(matches!(&f.pins[2].icon, IconRec::File { path } if path.ends_with("mine-gone.ico")), "a chosen picture that is away for now stays");
        assert_eq!(heal(&file_path), 0, "nothing more to repair");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_custom_virtual_pin_is_deduplicated_and_kept_alive() {
        use super::{IconRec, LaunchRec, OwnPin, PinFile};
        use std::path::{Path, PathBuf};

        let mut f = PinFile { version: 1, seeded: true, pins: Vec::new(), left: Vec::new() };
        let this_pc = OwnPin {
            name: "This PC".into(),
            aumid: Some("rustyfiles:virtual:::{20d04fe0-3aea-1069-a2d8-08002b30309d}".into()),
            exe: None,
            launch: LaunchRec::Exe { path: PathBuf::from(r"C:\app\rustyfiles.exe"), args: "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".into() },
            icon: IconRec::Shell { name: "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".into() },
            screen: None,
        };
        assert!(f.pin_custom(this_pc.clone()));
        assert!(!f.pin_custom(this_pc));
        let alive = f.alive(|p| p == Path::new(r"C:\app\rustyfiles.exe"));
        assert_eq!(alive.len(), 1);
        assert_eq!(alive[0].name, "This PC");
    }
}
