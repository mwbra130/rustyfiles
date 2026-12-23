//! The shell host's opt-in keyboard layer, the app's side (shell plan increment B7; the rules and the design are in
//! `docs/design/shell-keys.md`, the hook and its callback are `rf_win::winkey`).
//!
//! Two settings, both OFF by default, each one switch on the dock's Settings page:
//! * `shell_win_key`: a tap of the Windows key alone toggles OUR Start panel (`dock::toggle_start`) instead of Windows' Start;
//! * `shell_own_switcher`: Alt+Tab opens OUR switcher (`shell::switcher::open` with `hooked: true`) and the chord's effects drive it
//!   (`apply_effect`); `on_closed` tells the chord when the switcher closes by itself.
//!
//! The Dock and the primary file manager share the same service implementation. The elected host
//! also runs it for either panel shortcut alone. The UI owns permissions and the heartbeat while a
//! worker starts, checks and joins the hook. Dropping the host stops both tasks and the service.
//!
//! FAIL OPEN. The beat is what proves this thread is alive: when it stops (this thread stuck for a second) the hook passes every key
//! (`rf_win::winkey::shared`). An exclusive full-screen program in front stands the switcher down too (`dock::is_fullscreen` plus
//! exclusive Direct3D, stamped with the beat), but only while Explorer is there to answer Alt+Tab: as the shell there is no other
//! switcher (`windows_switcher_takes_full_screen`). A borderless full-screen window does not stand it down, because our switcher can
//! open over one, and choosing a window in it takes the game out of focus.
//!
//! WIN+E, WIN+D AND WIN+SHIFT+S (same switch as the Windows key, `shell_win_key`): Explorer answers these chords, and without it they are
//! dead. While the shell host runs with NO Explorer owning the shell window (`live::current()` is `Shell`), Win+E opens a rustyfiles
//! window (This PC / Home), Win+D shows the desktop (our Show Desktop, `rf_win::desktop::showdesktop`) and Win+Shift+S starts our own
//! screen snip (`crate::snip`). Win+. and Win+V fall back to the Windows input panel (issue 1097).
//! Beside Explorer the two input shortcuts have independent switches and one owner across both processes.
//!
//! LOGGING. Lines say what was DECIDED ("start: toggled", "switcher: opened"), never a key code. `RUSTYFILES_KEYS_LOG_ONLY=1` makes
//! the layer decide and log but swallow nothing, send nothing and open nothing: the first thing to try (the log says "would ...").
//!
//! The decision of what to do with a post is [`handle`], over the [`Actions`] trait; the tests drive it with a fake and with the real
//! service over a fake feed. The real [`GpuiActions`] is exercised only in a live run.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use gpui::*;
use rf_win::shellhost::ShellMode;
use rf_win::shellhost::input_panel::{self, View};
use rf_win::switcher::chord::{Effect, Scope};
use rf_win::winkey::{Beat, ClipKey, Combo, Deliver, EmojiKey, HEARTBEAT_EVERY_MS, KeyService, Posted, Shared};

use super::switcher::{self, Closing, OpenRequest};
use crate::dock::parts::Part;
use crate::settings::Settings;

/// `RUSTYFILES_KEYS_LOG_ONLY=1`: decide and log, swallow nothing, send nothing, open nothing.
pub const ENV_LOG_ONLY: &str = "RUSTYFILES_KEYS_LOG_ONLY";

/// Whether the value of [`ENV_LOG_ONLY`] switches log-only mode on: exactly "1".
pub fn log_only_from(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

/// Which of the two layers the settings ask for: (Windows key, Alt+Tab).
pub fn wanted(s: &Settings) -> (bool, bool) {
    // (the dock switch and each part's own value: `dock::parts`; the Windows key opens OUR Start only while our Start is on: with it
    // off the key is Windows' own, as the Start button's click is (issue 155: the key still opened ours))
    (crate::dock::parts::runs(s, Part::WinKey) && s.dock_own_start, crate::dock::parts::runs(s, Part::Switcher))
}

/// Whether the replacement-shell chords are ours: the Windows-key switch is on and Explorer is absent
/// (`mode` is what the host last saw; `None` leaves them to Windows).
pub fn combos_wanted(win_key: bool, mode: Option<ShellMode>) -> bool {
    win_key && mode == Some(ShellMode::Shell)
}

fn windows_switcher_takes_full_screen(exclusive_fullscreen: bool, mode: Option<ShellMode>) -> bool {
    exclusive_fullscreen && mode != Some(ShellMode::Shell)
}

/// Beside Explorer a history switch is enough. As the shell we still require our Start shortcut.
pub fn clip_panel_takes(view: View, switch_on: bool, win_key: bool, mode: Option<ShellMode>) -> bool {
    view == View::Clipboard && switch_on && (mode == Some(ShellMode::Beside) || combos_wanted(win_key, mode))
}

/// The one line the host writes when the layer is ready (or its state changed): what each key now does. Never names a key code.
pub fn ready_line(win_key: bool, own_switcher: bool, combos: bool, log_only: bool) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if win_key {
        parts.push("a tap of the Windows key opens our Start panel");
        parts.push(if combos {
            "Win+E opens a file window, Win+D shows the desktop, Win+R opens Run, Win+Shift+S starts the screen snip, and Win+. and Win+V ask for the Windows input panel"
        } else {
            "Win+E, Win+D, Win+R, Win+Shift+S, Win+. and Win+V are left to Explorer"
        });
    }
    if own_switcher {
        parts.push("Alt+Tab opens our switcher");
    }
    let tail = if log_only { " (log only: nothing is swallowed, sent or opened)" } else { "" };
    format!("keys: ready - {}{}", parts.join("; "), tail)
}

// ---------------------------------------------------------------- what a post does (pure over a trait)

/// What the host can be asked to do with a post.
pub trait Actions {
    /// Opens the Start panel, or closes it when it is open. False when it could not be opened.
    fn toggle_start(&mut self) -> bool;
    /// Asks Windows to open ITS Start (a tap of the Windows key, sent as an injected event, which the layer ignores). The way out when
    /// our panel could not open after the layer had already kept Windows' Start shut for this tap.
    fn windows_start(&mut self);
    /// Opens the switcher for the opening numbered `seq`. False when it could not be opened.
    fn open_switcher(&mut self, scope: Scope, backwards: bool, seq: u16) -> bool;
    /// Win+E: a rustyfiles file window.
    fn open_files_window(&mut self);
    /// Win+D: our Show Desktop (minimizes the windows, or brings them back).
    fn show_desktop(&mut self);
    /// Win+R: Windows' native Run dialog (issue 1075). False when it could not be opened.
    fn open_run_dialog(&mut self) -> bool;
    /// Fallback when Windows' native Run dialog cannot open without Explorer (issue 1075).
    fn open_quick_search(&mut self);
    /// Win+I: Windows Settings, which only Explorer opens for that key (issue 2279).
    fn open_windows_settings(&mut self);
    /// Win+X: the Start button's menu of system tools, which only Explorer opens for that key. False when there is no Dock to open it.
    fn open_system_menu(&mut self) -> bool;
    /// Win+Tab with no Explorer: our window switcher, open until a window is chosen (Explorer's Task View is not there). False when
    /// it could not be opened.
    fn open_task_view(&mut self) -> bool;
    /// Win+Shift+S: our screen snip.
    fn start_snip(&mut self);
    /// Win+. or Win+V: open our panel if enabled, otherwise the corresponding Windows view.
    fn show_input_panel(&mut self, view: View);
    /// A key of our clipboard panel's list (only posted while the panel is open): moves the selection, pastes, closes or deletes.
    fn clip_key(&mut self, key: ClipKey);
    fn emoji_key(&mut self, key: EmojiKey, session: u16);
    /// Win+Space: the window in front switches to the next keyboard layout.
    fn next_layout(&mut self);
    /// Win+1 .. Win+9: the dock's n-th app (0-based), as a click on its icon.
    fn dock_app(&mut self, n: u8);
    /// Win+S or Win+Q: the dock's search, as a click on it. False when it could not be opened.
    fn open_search(&mut self) -> bool;
    /// Win+A: the dock's control centre, as a click on its network or volume symbol. False when it could not be opened.
    fn toggle_control_centre(&mut self) -> bool;
    /// Win+N: the dock's notification panel, as a click on the bell. False when it could not be opened.
    fn toggle_notifications(&mut self) -> bool;
    /// Ctrl+Shift+Esc: the HyperTask add-on, or Windows' Task Manager when it cannot be had.
    fn open_task_manager(&mut self);
    /// An effect of the chord, for the open switcher.
    fn apply(&mut self, effect: Effect);
    /// Closes the switcher if one is open and says whether there was one.
    fn close_switcher(&mut self) -> bool;
    /// A log line (what was decided).
    fn log(&mut self, line: &str);
}

/// Does what a post asks. In log-only mode nothing is done and the line says what would have been.
pub fn handle(p: Posted, log_only: bool, shared: &Shared, a: &mut dyn Actions) {
    match p {
        Posted::StartTap => {
            if log_only {
                a.log("start: would toggle (log only)");
            } else if a.toggle_start() {
                a.log("start: toggled");
            } else {
                // the mask key already kept Windows' Start shut for this tap: without this the Windows key would do nothing at all
                a.windows_start();
                a.log("start: our panel could not be opened; Windows' Start was asked for");
            }
        }
        Posted::Chord { effect: Effect::Open { scope, backwards }, seq } => {
            if log_only {
                a.log("switcher: would open (log only)");
            } else if a.open_switcher(scope, backwards, seq) {
                a.log("switcher: opened");
            } else {
                // the swallowed chord is given up at once: Alt+Tab goes to Windows until Alt is released
                shared.give_up(seq);
                a.log("switcher: could not be opened; the chord was given up");
            }
        }
        Posted::Chord { effect, .. } => {
            // (what is said about the two effects that end a chord: the verb for log-only, the verb for done)
            let what = match effect {
                Effect::Choose => Some(("choose", "chose")),
                Effect::Cancel => Some(("cancel", "cancelled")),
                _ => None,
            };
            if log_only {
                if let Some((would, _)) = what {
                    a.log(&format!("switcher: would {would} (log only)"));
                }
                return;
            }
            a.apply(effect);
            if let Some((_, done)) = what {
                a.log(&format!("switcher: {done}"));
            }
        }
        Posted::WinCombo(Combo::Explorer) => {
            if log_only {
                a.log("win+e: would open a file window (log only)");
            } else {
                a.open_files_window();
                a.log("win+e: opened a file window");
            }
        }
        Posted::WinCombo(Combo::Desktop) => {
            if log_only {
                a.log("win+d: would show the desktop (log only)");
            } else {
                a.show_desktop();
                a.log("win+d: show desktop toggled");
            }
        }
        Posted::WinCombo(Combo::Run) => {
            if log_only {
                a.log("win+r: would open the Run dialog (log only)");
            } else if a.open_run_dialog() {
                a.log("win+r: opened the Run dialog");
            } else {
                a.open_quick_search();
                a.log("win+r: Windows' Run dialog could not be opened; quick search was opened");
            }
        }
        Posted::WinCombo(Combo::Settings) => {
            if log_only {
                a.log("win+i: would open Windows Settings (log only)");
            } else {
                a.open_windows_settings();
                a.log("win+i: opened Windows Settings");
            }
        }
        Posted::WinCombo(Combo::App(n)) => {
            if log_only {
                a.log(&format!("win+{}: would open the dock's app (log only)", n + 1));
            } else {
                a.dock_app(n);
                a.log(&format!("win+{}: the dock's app", n + 1));
            }
        }
        Posted::WinCombo(Combo::SystemMenu) => {
            if log_only {
                a.log("win+x: would open the system tools menu (log only)");
            } else if a.open_system_menu() {
                a.log("win+x: the system tools menu");
            } else {
                a.log("win+x: no Dock to open the system tools menu on");
            }
        }
        Posted::WinCombo(Combo::TaskView) => {
            if log_only {
                a.log("win+tab: would open the window switcher (log only)");
            } else if a.open_task_view() {
                a.log("win+tab: the window switcher");
            } else {
                a.log("win+tab: the window switcher could not be opened");
            }
        }
        Posted::WinCombo(Combo::Search) => {
            if log_only {
                a.log("win+s: would open the dock's search (log only)");
            } else if a.open_search() {
                a.log("win+s: the dock's search");
            } else {
                a.log("win+s: the dock's search could not be opened");
            }
        }
        Posted::WinCombo(Combo::ControlCentre) => {
            if log_only {
                a.log("win+a: would open the dock's control centre (log only)");
            } else if a.toggle_control_centre() {
                a.log("win+a: the dock's control centre");
            } else {
                a.log("win+a: the dock's control centre could not be opened");
            }
        }
        Posted::WinCombo(Combo::Notifications) => {
            if log_only {
                a.log("win+n: would open the dock's notifications (log only)");
            } else if a.toggle_notifications() {
                a.log("win+n: the dock's notifications");
            } else {
                a.log("win+n: the dock's notifications could not be opened");
            }
        }
        Posted::WinCombo(Combo::Snip) => {
            if log_only {
                a.log("win+shift+s: would start the screen snip (log only)");
            } else {
                a.start_snip();
                a.log("win+shift+s: screen snip started");
            }
        }
        Posted::WinCombo(Combo::InputPanel(view)) => {
            if log_only {
                a.log(&format!("{}: would ask for the Windows input panel (log only)", view.shortcut()));
            } else {
                a.show_input_panel(view);
            }
        }
        Posted::WinCombo(Combo::NextLayout) => {
            if log_only {
                a.log("win+space: would switch to the next keyboard layout (log only)");
            } else {
                a.next_layout();
            }
        }
        Posted::EmojiKey { key, session } => {
            if !log_only && session != 0 && session == shared.emoji_session() {
                a.emoji_key(key, session);
            }
        }
        Posted::ClipKey(key) => {
            if log_only {
                a.log("clipboard panel: would take a key (log only)");
            } else {
                a.clip_key(key);
            }
        }
        Posted::TaskManager => {
            if log_only {
                a.log("ctrl+shift+esc: would open the task manager (log only)");
            } else {
                a.open_task_manager();
                a.log("ctrl+shift+esc: the task manager");
            }
        }
        Posted::Lost => {
            if !log_only && a.close_switcher() {
                a.log("switcher: closed (the keyboard layer lost track of the chord)");
            }
        }
    }
}

// ---------------------------------------------------------------- the real actions

/// How long after a tap of the Windows key the window in front is looked at (Windows' Start needs a moment to come up).
const AFTER_TAP_MS: u64 = 700;

/// Whether a window's description (`rf_win::window::describe`: handle, program, class, title) is Windows' own Start menu or its
/// search, which is what a tap of the Windows key opens when nothing holds it shut. Pure.
pub fn is_windows_start(described: &str) -> bool {
    let d = described.to_ascii_lowercase();
    d.contains("startmenuexperiencehost.exe") || d.contains("searchhost.exe")
}

struct GpuiActions<'a> {
    cx: &'a mut App,
    shared: Arc<Shared>,
}

impl Actions for GpuiActions<'_> {
    fn toggle_start(&mut self) -> bool {
        let done = crate::dock::toggle_start(self.cx);
        // Whether the mask key kept Windows' own Start shut cannot be seen from the hook: only from what is in front a moment later
        // (`rf_win::winkey::mask`: "whether that holds on this Windows build is the first thing the live test looks at"). One line
        // for each tap that was taken; another window's title is written only when it is Windows' Start.
        self.cx
            .spawn(async move |cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(AFTER_TAP_MS)).await;
                let front = rf_win::window::describe(rf_win::window::foreground());
                if is_windows_start(&front) {
                    log::warn!("start: Windows' own Start is in front {AFTER_TAP_MS} ms after the tap ({front}): the mask key did not keep it shut");
                } else {
                    log::info!("start: Windows' own Start is not in front {AFTER_TAP_MS} ms after the tap");
                }
            })
            .detach();
        done
    }

    fn windows_start(&mut self) {
        // (the dock's own helper for the logo when our Start is switched off; injected, so the layer does not answer it)
        rf_win::dock::triggers::start_menu();
    }

    fn open_switcher(&mut self, scope: Scope, backwards: bool, seq: u16) -> bool {
        let shared = self.shared.clone();
        let req = OpenRequest {
            scope,
            backwards,
            hooked: true,
            // (however the switcher closes, the chord of this opening is over: without this it would go on swallowing Tab, the arrows,
            // Enter and Escape for a switcher that is gone)
            on_closed: Some(Rc::new(move |_how: Closing, _cx: &mut App| shared.chord_closed(seq))),
        };
        switcher::open(req, self.cx)
    }

    fn open_files_window(&mut self) {
        // in the file manager's own process: a window of its own, at the start place; in the dock: the program itself, as the dock's
        // places do (the running rustyfiles takes it, none running starts one; "This PC" is a place we show ourselves, so this never
        // goes to Explorer)
        if ROLE.get() == Some(&Role::Main) {
            // With Settings › "Open folders from other programs in a new window" off, a window that is open takes it as a tab, as it
            // does when the dock hands Win+E over: the same way in, so the setting holds whichever process caught the key (it was
            // a new window every time here).
            let prefs = self.cx.global::<crate::settings::Settings>();
            if !prefs.launch_in_new_window || (crate::workspace::can_restore_win_e_session(prefs) && !crate::workspace::has_browser_window(self.cx)) {
                crate::workspace::route_ipc_shown(crate::workspace::WIN_E_ARG.to_string(), self.cx);
                return;
            }
            // (in front: this program is not the one in front when the key comes, issue 367)
            if let Some(rf_win::switcher::activate::Outcome::Flashed) = crate::open_main_window_in_front(None, self.cx) {
                log::info!("win+e: Windows would not let the new window come to the front; its taskbar button flashes");
            }
            return;
        }
        crate::dock::actions::run_rustyfiles(vec![crate::workspace::WIN_E_ARG.to_string()]);
    }

    fn show_desktop(&mut self) {
        toggle_show_desktop();
    }

    fn open_run_dialog(&mut self) -> bool {
        rf_win::shell::open_run_dialog()
    }

    fn open_quick_search(&mut self) {
        crate::dock::actions::run_rustyfiles(vec![crate::quick_search::LAUNCH_ARG.to_string()]);
    }

    fn open_system_menu(&mut self) -> bool {
        crate::dock::open_system_menu(self.cx)
    }

    fn open_task_view(&mut self) -> bool {
        crate::shell::switcher::open_task_view(self.cx)
    }

    fn open_windows_settings(&mut self) {
        // (as the Start menu's Settings: lets Settings come to the front, opens on a thread of its own)
        crate::dock::panel_parts::open_uri("ms-settings:");
    }

    fn start_snip(&mut self) {
        crate::snip::start(self.cx);
    }

    fn show_input_panel(&mut self, view: View) {
        let ours = match view {
            View::Emoji => emoji_enabled(self.cx),
            View::Clipboard => crate::clip_panel::status(self.cx) == crate::clip_panel::Status::Ready,
        };
        crate::emoji_panel::toggle(view, ours, self.shared.clone(), self.cx);
    }
    fn clip_key(&mut self, key: ClipKey) {
        self.emoji_key(EmojiKey::Nav(key), self.shared.emoji_session());
    }
    fn emoji_key(&mut self, key: EmojiKey, session: u16) {
        crate::emoji_panel::key(key, session, self.cx);
    }
    fn next_layout(&mut self) {
        // (a message to another program's window: off the UI thread, like the input panel)
        self.cx.background_executor().spawn(async move {
            if !input_panel::next_keyboard_layout() {
                log::info!("win+space: no window in front to switch the keyboard layout of");
            }
        }).detach();
    }

    fn dock_app(&mut self, n: u8) {
        crate::dock::open_app_number(usize::from(n), self.cx);
    }

    fn open_search(&mut self) -> bool {
        crate::dock::open_search(self.cx)
    }

    fn toggle_control_centre(&mut self) -> bool {
        crate::dock::toggle_control_centre(self.cx)
    }

    fn toggle_notifications(&mut self) -> bool {
        crate::dock::toggle_notifications(self.cx)
    }

    fn open_task_manager(&mut self) {
        // (off the interface thread: the call is made on the shell thread inside; HyperTask first, Windows' Task Manager if it fails)
        crate::dock::actions::open_task_manager_using(true);
    }

    fn apply(&mut self, effect: Effect) {
        switcher::apply_effect(effect, self.cx);
    }

    fn close_switcher(&mut self) -> bool {
        if !switcher::is_open(self.cx) {
            return false;
        }
        switcher::close(Closing::Cancelled, self.cx);
        true
    }

    fn log(&mut self, line: &str) {
        log::info!("{line}");
    }
}

// ---------------------------------------------------------------- the host

/// Our Show Desktop. The driver remembers which windows it minimized, so it lives as long as the process; the work is done on a thread
/// of its own (it enumerates every window and asks each to minimize or restore, without waiting).
pub(crate) fn toggle_show_desktop() {
    use rf_win::desktop::showdesktop::{Driver, SystemOps};
    static DRIVER: parking_lot::Mutex<Option<Driver<SystemOps>>> = parking_lot::Mutex::new(None);
    let spawned = std::thread::Builder::new().name("rf-show-desktop".into()).spawn(|| {
        // Over Explorer's own desktop (no cover of ours): Explorer's Show Desktop. Ours minimizes the windows that have a minimize box
        // and then raises OUR desktop above the rest; without our desktop there was nothing to raise, so a program with no minimize
        // box (a game launcher drawing its own frame) stayed in front (issue 1811). Explorer's puts its desktop above those too.
        let driver_busy = DRIVER.lock().as_ref().is_some_and(|d| d.showing());
        if !driver_busy && !rf_win::desktop::cover::has_covers() && rf_win::desktop::showdesktop::explorer_running() {
            match rf_win::desktop::showdesktop::explorer_toggle_desktop() {
                Ok(()) => return,
                Err(e) => log::info!("show desktop: Explorer's did not answer ({e}), ours instead"),
            }
        }
        DRIVER.lock().get_or_insert_with(|| Driver::new(SystemOps)).toggle_show_desktop();
    });
    if let Err(e) = spawned {
        log::warn!("win+d: the thread did not start: {e}");
    }
}

struct KeysHost {
    shared: Option<Arc<Shared>>,
    installed: bool,
    log_only: bool,
    /// The last "ready" line written, so that the same state is not written again at every reload of the settings.
    last_ready: String,
    // (kept alive: dropping a task stops it)
    _beat: Task<()>,
    _posts: Task<()>,
}

impl Global for KeysHost {}

/// The primary file manager can host the input panel when there is no Dock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Dock,
    Main,
}

static ROLE: std::sync::OnceLock<Role> = std::sync::OnceLock::new();

/// Whether this process takes Win+E alone: rustyfiles is the default file manager, and (in the file manager's process) no dock runs.
///
/// WHY (issue 44): Windows 11 26H2 and 25H2 are given a new Win+E path that starts File Explorer directly,
/// without the registry key the default-file-manager setting writes (Directory Opus has the same trouble; their forum names a feature
/// flag, 63202390). Catching the chord with the keyboard layer is what still works, as long as a rustyfiles process runs.
pub fn win_e_wanted(role: Role, default_fm: bool, dock_enabled: bool) -> bool {
    default_fm && (role == Role::Dock || !dock_enabled)
}

/// Whether this process takes Ctrl+Shift+Esc for HyperTask: the setting is on, the add-on is installed, and (in the file manager's
/// process) no dock runs, so that one process takes it and never both. Needs no Windows key or Alt+Tab switch.
pub fn task_manager_wanted(role: Role, setting: bool, installed: bool, dock_enabled: bool) -> bool {
    setting && installed && (role == Role::Dock || !dock_enabled)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Probes {
    default_fm: bool,
    hypertask: bool,
    dock_answers: bool,
    mode: Option<ShellMode>,
}
impl Global for Probes {}

struct PanelOwner { _claim: rf_win::single_instance::InstanceGuard }
impl Global for PanelOwner {}

/// The dock setting as the file manager's process acts on it: on only while a dock answers too.
fn dock_in_charge(role: Role, dock_enabled: bool, dock_answers: bool) -> bool {
    dock_enabled && (role == Role::Dock || dock_answers)
}

pub fn on_settings(cx: &mut App) {
    apply(cx, Role::Dock);
}

struct Watch {
    _poll: Task<()>,
    _settings: Option<Subscription>,
}
impl Global for Watch {}

pub fn watch_main(cx: &mut App) {
    watch(cx, Role::Main);
    cx.on_app_quit(|cx| {
        stop(cx);
        std::future::ready(())
    }).detach();
}

pub fn watch(cx: &mut App, role: Role) {
    // The Dock already applies each settings reload. Only the promoted primary
    // needs an observer to release a local switch without waiting for the pipe.
    let settings = (role == Role::Main).then(|| cx.observe_global::<Settings>(|cx| apply(cx, Role::Main)));
    let poll = cx.spawn(async move |cx| {
        loop {
            let dock = cx.update(|cx| cx.try_global::<Settings>().is_some_and(|s| s.dock_enabled));
            let now = cx.background_executor().spawn(async move {
                Probes {
                    default_fm: rf_win::default_fm::is_enabled(rf_win::default_fm::CLASSES),
                    hypertask: crate::addons::program("hypertask").is_some(),
                    dock_answers: role != Role::Main || !dock || crate::dock::control::is_running(),
                    mode: (role == Role::Main).then(rf_win::shellhost::mode::detect),
                }
            }).await;
            cx.update(|cx| {
                let changed = cx.try_global::<Probes>() != Some(&now);
                cx.set_global(now);
                // A previous owner can still be disarming when we first see a handover.
                if changed || (!cx.has_global::<PanelOwner>() && cx.try_global::<Settings>().is_some_and(|s| s.emoji_panel || s.shell_clip_panel)) {
                    apply(cx, role);
                }
            });
            cx.background_executor().timer(Duration::from_secs(4)).await;
        }
    });
    cx.set_global(Watch { _poll: poll, _settings: settings });
}

fn eligible(role: Role, dock: bool, mode: Option<ShellMode>) -> bool {
    match role {
        Role::Dock => mode.is_some(),
        Role::Main => !dock && mode == Some(ShellMode::Beside),
    }
}

fn panel_live(cx: &App) -> bool {
    cx.has_global::<PanelOwner>() && cx.try_global::<KeysHost>().is_some_and(|h|
        h.installed && !h.log_only && h.shared.as_ref().is_some_and(|s| s.delivery_available()))
}

pub(crate) fn emoji_enabled(cx: &App) -> bool {
    panel_live(cx) && cx.global::<Settings>().emoji_panel
}

pub(crate) fn history_enabled(cx: &App) -> bool {
    if !panel_live(cx) { return false; }
    let s = cx.global::<Settings>();
    let mode = if ROLE.get() == Some(&Role::Dock) { super::live::current() } else { Some(ShellMode::Beside) };
    clip_panel_takes(View::Clipboard, s.shell_clip_panel, wanted(s).0, mode)
}

pub(crate) fn history_changed(cx: &App) {
    if let Some(shared) = cx.try_global::<KeysHost>().and_then(|h| h.shared.as_ref()) {
        shared.set_history(crate::clip_panel::status(cx) == crate::clip_panel::Status::Ready);
    }
}

fn release_panel(cx: &mut App) {
    if !cx.has_global::<PanelOwner>() { return; }
    if let Some(shared) = cx.try_global::<KeysHost>().and_then(|h| h.shared.as_ref()) {
        shared.set_emoji(false);
        shared.set_history(false);
    }
    crate::emoji_panel::cancel(cx);
    let claim = cx.remove_global::<PanelOwner>();
    crate::clip_panel::sync(cx);
    drop(claim);
}

fn apply(cx: &mut App, role: Role) {
    let _ = ROLE.set(role);
    let Some(s) = cx.try_global::<Settings>() else { return };
    let probes = cx.try_global::<Probes>().copied().unwrap_or_default();
    let (win, alt) = if role == Role::Dock { wanted(s) } else { (false, false) };
    let mode = if role == Role::Dock { super::live::current() } else { probes.mode };
    let dock_enabled = dock_in_charge(role, s.dock_enabled, probes.dock_answers);
    let win_e = win_e_wanted(role, probes.default_fm, dock_enabled);
    let task_manager = task_manager_wanted(role, s.hypertask_key, probes.hypertask, dock_enabled);
    let combos = role == Role::Dock && combos_wanted(win, mode);
    let emoji = s.emoji_panel;
    let history = clip_panel_takes(View::Clipboard, s.shell_clip_panel, win, mode);
    if !eligible(role, dock_enabled, mode) || !(emoji || history) {
        release_panel(cx);
    } else if !cx.has_global::<PanelOwner>() && let Some(claim) = input_panel::try_claim() {
        cx.set_global(PanelOwner { _claim: claim });
    }
    let owner = cx.has_global::<PanelOwner>();
    if !win && !alt && !win_e && !task_manager && !owner {
        stop_because(cx, "no shortcuts wanted");
        if role == Role::Dock { note_hook(win, alt, true); }
        return;
    }
    if !cx.has_global::<KeysHost>() {
        start(cx, role);
    }
    let (emoji, history) = (owner && emoji, owner && history);
    let win_search = cx.try_global::<Settings>().is_some_and(|s| s.dock_win_search);
    // (the same chord as a registered hotkey: the hook does not see keys pressed over a program running as administrator)
    crate::snip::set_backup_hotkey(combos, cx);
    // (Alt+` left to the program in front: issue 4712)
    let grave_left = cx.try_global::<Settings>().is_some_and(|s| s.dock_switcher_leave_grave);
    let (own_cc, own_notes) = cx.try_global::<Settings>().map_or((false, false), |s| (s.dock_own_control_centre, s.dock_own_notifications));
    let host = cx.global_mut::<KeysHost>();
    let Some(shared) = &host.shared else { return };
    shared.set_combos(combos);
    shared.set_win_e(win_e && host.installed);
    shared.set_emoji(emoji && host.installed);
    if !history || !host.installed { shared.set_history(false); }
    shared.set_task_manager(task_manager && host.installed);
    shared.set_grave_left(grave_left);
    let dock_keys = role == Role::Dock && win && dock_enabled;
    shared.set_digits(dock_keys);
    shared.set_search(dock_keys && win_search);
    shared.set_panels(dock_keys && own_cc, dock_keys && own_notes);
    shared.set_wanted(win && host.installed, alt && host.installed);
    if host.installed {
        // the one line that says the layer is ready and what it does now (again when that changes, e.g. Explorer came back)
        let mut line = ready_line(win, alt, combos, host.log_only);
        if win_e && !combos {
            // (with Win+E taken for the default file manager, only the other three chords are left to Explorer)
            line = line.replace("Win+E, Win+D", "Win+D");
            line = if win || alt { format!("{line}; Win+E opens rustyfiles (the default file manager)") } else { "keys: ready - Win+E opens rustyfiles (the default file manager)".to_string() };
        }
        if task_manager {
            // (Ctrl+Shift+Esc needs no other switch: the line says it, whatever else is on)
            line = if win || alt || win_e { format!("{line}; Ctrl+Shift+Esc opens HyperTask") } else { "keys: ready - Ctrl+Shift+Esc opens HyperTask".to_string() };
        }
        if emoji || history {
            let routes = match (emoji, history) {
                (true, true) => "Win+. and Win+V open our input panel when ready",
                (false, true) => "Win+. asks Windows and Win+V opens our clipboard history when ready",
                _ => "Win+. opens our emoji panel and Win+V asks Windows",
            };
            if combos {
                line = line.replace("Win+. and Win+V ask for the Windows input panel", routes);
            } else {
                line = line.replace(", Win+Shift+S, Win+. and Win+V are left to Explorer", " and Win+Shift+S are left to Explorer");
                if win || alt || win_e || task_manager { line.push_str("; "); }
                line.push_str(routes);
            }
        }
        if line != host.last_ready {
            log::info!("{line}");
            host.last_ready = line;
        }
        if role == Role::Dock {
            note_hook(win, alt, true);
        }
    } else if role == Role::Dock {
        note_hook(win, alt, false);
    }
    crate::emoji_panel::settings_changed(cx);
    crate::clip_panel::sync(cx);
    history_changed(cx);
}

/// Tells the Dock page whether the hook of the parts that want it could be had (one hook serves both).
fn note_hook(win: bool, alt: bool, ok: bool) {
    use crate::dock::parts::Why;
    for (part, wanted) in [(Part::WinKey, win), (Part::Switcher, alt)] {
        crate::dock::parts_status::note(part, (wanted && !ok).then_some(Why::HookRefused));
    }
}

/// The shell window came or went (`live::on_shell_changed`): Win+E and Win+D follow who owns it.
pub fn shell_changed(cx: &mut App) {
    if ROLE.get() == Some(&Role::Dock) {
        on_settings(cx);
    }
}

/// Removes the hook and everything that served it, because the host ends. Safe to call at any time.
pub fn stop(cx: &mut App) {
    // A pending probe must not retake the claim during Dock shutdown.
    if cx.has_global::<Watch>() { cx.remove_global::<Watch>(); }
    release_panel(cx);
    stop_because(cx, "the host is ending");
}

/// Disarm before dropping the tasks. The service can still be joining its threads.
fn stop_because(cx: &mut App, why: &str) {
    if !cx.has_global::<KeysHost>() {
        return;
    }
    crate::emoji_panel::cancel(cx);
    let host = cx.remove_global::<KeysHost>();
    if let Some(shared) = &host.shared {
        shared.set_wanted(false, false);
        shared.set_win_e(false);
        shared.set_task_manager(false);
    }
    drop(host);
    log::info!("keys: stopping the layer ({why})");
    crate::snip::set_backup_hotkey(false, cx);
    // (the panel's keys went with the layer: the panel goes too, and the history stops listening, since nothing can open it now)
    crate::clip_panel::sync(cx);
}

fn start(cx: &mut App, role: Role) {
    let log_only = log_only_from(std::env::var(ENV_LOG_ONLY).ok().as_deref());
    if log_only {
        log::info!("keys: log-only mode ({ENV_LOG_ONLY}): decisions are logged, no key is swallowed or sent, nothing is opened");
    }
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<Posted>();
    let deliver: Deliver = Arc::new(move |p| {
        let _ = tx.unbounded_send(p);
    });
    let posts = cx.spawn(async move |cx| {
        while let Some(p) = rx.next().await {
            cx.update(|cx| on_posted(p, cx));
        }
    });
    // Starting, reinstalling and joining the hook can wait on Windows. Only the UI
    // stamps the heartbeat. The worker gets one request per reply and exits when
    // the host drops its task, even if the first install is still in progress.
    let (tick, mut ticks) = futures::channel::mpsc::unbounded::<()>();
    let (report, mut reports) = futures::channel::mpsc::unbounded::<(Arc<Shared>, bool, bool, Beat)>();
    cx.background_executor().spawn(async move {
        let mut service = KeyService::system(deliver, log_only);
        if let Err(e) = service.start_disarmed() {
            log::warn!("keys: the keyboard layer could not start: {e:#}");
        }
        let Some(shared) = service.shared() else { return };
        let mut result = Beat::Idle;
        loop {
            shared.set_remote(rf_win::winkey::remote::foreground_is_remote_client());
            let full = rf_win::dock::fullscreen::exclusive_d3d();
            let live = service.installed() && shared.delivery_available();
            if report.unbounded_send((shared.clone(), live, full, result)).is_err() || ticks.next().await.is_none() {
                break;
            }
            result = service.check_hook();
        }
    }).detach();
    let beat = cx.spawn(async move |cx| {
        while let Some((shared, live, full, result)) = reports.next().await {
            cx.update(|cx| {
                shared.beat(windows_switcher_takes_full_screen(full, super::live::current()));
                let host = cx.global_mut::<KeysHost>();
                let changed = host.shared.is_none() || host.installed != live;
                host.shared = Some(shared);
                host.installed = live;
                if changed || matches!(result, Beat::Reinstalled(_)) {
                    apply(cx, role);
                }
            });
            cx.background_executor().timer(Duration::from_millis(HEARTBEAT_EVERY_MS)).await;
            if tick.unbounded_send(()).is_err() { break; }
        }
    });
    cx.set_global(KeysHost { shared: None, installed: false, log_only, last_ready: String::new(), _beat: beat, _posts: posts });
}

fn on_posted(p: Posted, cx: &mut App) {
    let Some((log_only, shared)) = cx.try_global::<KeysHost>().and_then(|h| h.shared.clone().map(|s| (h.log_only, s))) else { return };
    if p == Posted::Lost && !log_only {
        crate::emoji_panel::cancel(cx);
    }
    let mut actions = GpuiActions { cx, shared: shared.clone() };
    handle(p, log_only, &shared, &mut actions);
}

#[cfg(test)]
mod win_e_tests {
    use super::{Role, win_e_wanted};

    #[test]
    fn win_e_is_taken_by_one_process_only_and_only_for_the_default_file_manager() {
        assert!(!win_e_wanted(Role::Dock, false, true) && !win_e_wanted(Role::Main, false, false), "not the default file manager: never");
        assert!(win_e_wanted(Role::Dock, true, true), "the dock runs: the dock takes it");
        assert!(!win_e_wanted(Role::Main, true, true), "... and the file manager leaves it to the dock");
        assert!(win_e_wanted(Role::Main, true, false), "no dock: the file manager takes it");
        // the Dock switched on but its process gone: the file manager acts as if there were none
        assert!(!super::dock_in_charge(Role::Main, true, false) && super::dock_in_charge(Role::Main, true, true));
        assert!(super::dock_in_charge(Role::Dock, true, false), "the dock itself never waits for itself");
        assert!(!super::dock_in_charge(Role::Main, false, true));
    }
}

#[cfg(test)]
mod tests {
    // (explicit names: `super::*` would bring in the toolkit's own `test` attribute, which replaces the standard one)
    use super::{Actions, Settings, clip_panel_takes, combos_wanted, handle, is_windows_start, log_only_from, ready_line, wanted, windows_switcher_takes_full_screen};
    use rf_win::shellhost::input_panel::View;
    use rf_win::switcher::chord::{Effect, Scope};
    use rf_win::winkey::fakes::FakeCanary;
    use rf_win::winkey::{ClipKey, Combo, Deliver, EmojiKey, KeyService, Posted, Shared};
    use std::sync::Arc;
    use std::time::Duration;
    use rf_win::switcher::chord::Dir;
    use rf_win::switcher::hook::{FakeFeed, LLKHF_ALTDOWN, VK_LMENU, VK_TAB};
    use rf_win::winkey::fakes::{FakeMask, FakeProbe};
    use rf_win::winkey::{Clock, KeyProbe};

    #[derive(Default)]
    struct Fake {
        started: u32,
        windows_started: u32,
        /// Whether our Start panel can open.
        start_works: bool,
        opened: Vec<(Scope, bool, u16)>,
        applied: Vec<Effect>,
        closed: u32,
        lines: Vec<String>,
        can_open: bool,
        switcher_up: bool,
        files: u32,
        desktops: u32,
        runs: u32,
        settings: u32,
        run_works: bool,
        quick_searches: u32,
        task_views: u32,
        snips: u32,
        input_panels: Vec<View>,
        clip_keys: Vec<ClipKey>,
        task_managers: u32,
        layouts: u32,
        apps: Vec<u8>,
        searches: u32,
    }

    impl Actions for Fake {
        fn toggle_start(&mut self) -> bool {
            self.started += 1;
            self.start_works
        }
        fn windows_start(&mut self) {
            self.windows_started += 1;
        }
        fn open_switcher(&mut self, scope: Scope, backwards: bool, seq: u16) -> bool {
            self.opened.push((scope, backwards, seq));
            self.switcher_up = self.can_open;
            self.can_open
        }
        fn open_files_window(&mut self) {
            self.files += 1;
        }
        fn show_desktop(&mut self) {
            self.desktops += 1;
        }
        fn open_run_dialog(&mut self) -> bool {
            self.runs += 1;
            self.run_works
        }
        fn open_quick_search(&mut self) {
            self.quick_searches += 1;
        }
        fn open_system_menu(&mut self) -> bool {
            true
        }
        fn open_task_view(&mut self) -> bool {
            self.task_views += 1;
            true
        }

        fn open_windows_settings(&mut self) {
            self.settings += 1;
        }
        fn dock_app(&mut self, n: u8) {
            self.apps.push(n);
        }
        fn start_snip(&mut self) {
            self.snips += 1;
        }
        fn emoji_key(&mut self, key: EmojiKey, _: u16) {
            if let EmojiKey::Nav(key) = key { self.clip_key(key); }
        }
        fn show_input_panel(&mut self, view: View) {
            self.input_panels.push(view);
        }
        fn clip_key(&mut self, key: ClipKey) {
            self.clip_keys.push(key);
        }
        fn next_layout(&mut self) {
            self.layouts += 1;
        }
        fn open_search(&mut self) -> bool {
            self.searches += 1;
            true
        }
        fn toggle_control_centre(&mut self) -> bool {
            true
        }
        fn toggle_notifications(&mut self) -> bool {
            true
        }
        fn open_task_manager(&mut self) {
            self.task_managers += 1;
        }
        fn apply(&mut self, effect: Effect) {
            self.applied.push(effect);
        }
        fn close_switcher(&mut self) -> bool {
            self.closed += 1;
            std::mem::take(&mut self.switcher_up)
        }
        fn log(&mut self, line: &str) {
            self.lines.push(line.to_string());
        }
    }

    fn shared() -> Shared {
        Shared::new(Arc::new(Clock::manual()), false)
    }

    #[test]
    fn one_host_applies_for_the_panel_across_dock_and_explorer_changes() {
        use super::{Role, eligible, dock_in_charge};
        use rf_win::shellhost::ShellMode::{Beside, Shell};
        let main = |enabled, answers, mode| eligible(Role::Main, dock_in_charge(Role::Main, enabled, answers), mode);
        assert!(main(false, false, Some(Beside)));
        assert!(main(true, false, Some(Beside)));
        assert!(!main(true, true, Some(Beside)));
        assert!(!main(false, false, Some(Shell)));
        assert!(!main(false, false, None));
        assert!(eligible(Role::Dock, true, Some(Shell)));
        assert!(eligible(Role::Dock, true, Some(Beside)));
        assert!(!eligible(Role::Dock, true, None));
    }

    #[test]
    fn history_beside_explorer_needs_no_start_switch() {
        use rf_win::shellhost::ShellMode;
        // on, shell mode, Windows key switch on: ours, for the clipboard view only
        assert!(clip_panel_takes(View::Clipboard, true, true, Some(ShellMode::Shell)));
        assert!(!clip_panel_takes(View::Emoji, true, true, Some(ShellMode::Shell)), "Win+. stays Windows'");
        // As the shell we keep the existing Windows key gate.
        assert!(!clip_panel_takes(View::Clipboard, false, true, Some(ShellMode::Shell)));
        assert!(!clip_panel_takes(View::Clipboard, true, false, Some(ShellMode::Shell)));
        assert!(!clip_panel_takes(View::Clipboard, true, true, None));
        for win in [false, true] {
            assert!(clip_panel_takes(View::Clipboard, true, win, Some(ShellMode::Beside)));
            assert!(!clip_panel_takes(View::Clipboard, false, win, Some(ShellMode::Beside)));
            assert!(!clip_panel_takes(View::Emoji, true, win, Some(ShellMode::Beside)));
        }
    }

    #[test]
    fn a_stale_emoji_choice_never_reaches_the_next_grid() {
        let mut actions = Fake::default();
        let shared = shared();
        shared.set_emoji(true);
        shared.set_emoji_session(2);
        let choose = |session| Posted::EmojiKey { key: EmojiKey::Nav(ClipKey::Enter), session };
        handle(choose(1), false, &shared, &mut actions);
        handle(choose(2), true, &shared, &mut actions);
        assert!(actions.clip_keys.is_empty());
        handle(choose(2), false, &shared, &mut actions);
        assert_eq!(actions.clip_keys, vec![ClipKey::Enter]);
    }

    #[test]
    fn a_clip_key_post_reaches_the_panel_and_respects_log_only() {
        let mut actions = Fake::default();
        let shared = shared();
        handle(Posted::ClipKey(ClipKey::Down), true, &shared, &mut actions);
        assert!(actions.clip_keys.is_empty(), "log only opens and moves nothing");
        handle(Posted::ClipKey(ClipKey::Down), false, &shared, &mut actions);
        handle(Posted::ClipKey(ClipKey::Enter), false, &shared, &mut actions);
        assert_eq!(actions.clip_keys, vec![ClipKey::Down, ClipKey::Enter]);
    }

    #[test]
    fn input_panel_posts_keep_the_requested_view_and_respect_log_only() {
        let mut actions = Fake::default();
        let shared = shared();
        for view in [View::Emoji, View::Clipboard] {
            let post = Posted::WinCombo(Combo::InputPanel(view));
            handle(post, true, &shared, &mut actions);
            assert!(actions.lines.last().unwrap().starts_with(view.shortcut()));
        }
        assert!(actions.input_panels.is_empty());

        for view in [View::Emoji, View::Clipboard] {
            handle(Posted::WinCombo(Combo::InputPanel(view)), false, &shared, &mut actions);
        }
        assert_eq!(actions.input_panels, [View::Emoji, View::Clipboard]);
    }

    #[test]
    fn both_layers_come_with_the_dock_switch_unless_their_own_values_hold_them_off() {
        let d = Settings::default();
        assert_eq!(wanted(&d), (false, false), "the dock is off: no hook");
        assert_eq!(wanted(&Settings::parse_lenient_pub("theme = \"dark\"\n").unwrap()), (false, false));
        let on = Settings { dock_enabled: true, ..Default::default() };
        assert_eq!(wanted(&on), (true, true));
        let text = toml::to_string(&on).unwrap();
        let back = Settings::parse_lenient_pub(&text).unwrap();
        assert_eq!(wanted(&back), (true, true));
        // wrong values hold the layer off (a typo must not install a keyboard hook); a false does too
        assert_eq!(wanted(&Settings::parse_lenient_pub("dock_enabled = true\nshell_win_key = \"evet\"\nshell_own_switcher = 3\n").unwrap()), (false, false));
        let own_off = Settings { dock_enabled: true, shell_win_key: true, dock_own_start: false, ..Default::default() };
        assert!(!wanted(&own_off).0, "our Start off: the Windows key is Windows' own (issue 155)");
        let one = Settings { dock_enabled: true, shell_win_key: false, ..Default::default() };
        assert_eq!(wanted(&one), (false, true));
        // the file an older build saved: every part false, the dock on: no hook is installed by the update
        let old = Settings::parse_lenient_pub("dock_enabled = true\nshell_win_key = false\nshell_own_switcher = false\n").unwrap();
        assert_eq!(wanted(&old), (false, false));
    }

    #[test]
    fn only_a_one_switches_log_only_mode_on() {
        assert!(log_only_from(Some("1")));
        assert!(log_only_from(Some(" 1 ")));
        assert!(!log_only_from(Some("0")));
        assert!(!log_only_from(Some("true")));
        assert!(!log_only_from(Some("")));
        assert!(!log_only_from(None));
    }

    #[test]
    fn windows_own_start_is_told_from_any_other_window_in_front() {
        assert!(is_windows_start("0x1a2b StartMenuExperienceHost.exe[4120] Windows.UI.Core.CoreWindow 'Başlat'"));
        assert!(is_windows_start("0x77 SearchHost.exe[991] Windows.UI.Core.CoreWindow 'Ara'"));
        assert!(!is_windows_start("0x5 rustyfiles.exe[10] Zed::Window ''"));
        assert!(!is_windows_start("0x9 chrome.exe[7] Chrome_WidgetWin_1 'start menu experience host - Google'"), "a title does not make it Start");
        assert!(!is_windows_start("none"));
    }

    #[test]
    fn a_tap_toggles_the_start_panel_and_says_so() {
        let mut f = Fake { start_works: true, ..Default::default() };
        handle(Posted::StartTap, false, &shared(), &mut f);
        assert_eq!((f.started, f.windows_started), (1, 0));
        assert_eq!(f.lines, vec!["start: toggled"]);
    }

    #[test]
    fn a_tap_whose_panel_could_not_open_asks_windows_for_its_start_and_does_not_say_toggled() {
        // the mask key had already kept Windows' Start shut for this tap
        let mut f = Fake { start_works: false, ..Default::default() };
        handle(Posted::StartTap, false, &shared(), &mut f);
        assert_eq!((f.started, f.windows_started), (1, 1));
        assert_eq!(f.lines, vec!["start: our panel could not be opened; Windows' Start was asked for"]);
    }

    #[test]
    fn in_log_only_mode_nothing_is_done_and_the_lines_say_would() {
        let mut f = Fake::default();
        let s = shared();
        handle(Posted::StartTap, true, &s, &mut f);
        handle(Posted::Chord { effect: Effect::Open { scope: Scope::AllWindows, backwards: false }, seq: 1 }, true, &s, &mut f);
        handle(Posted::Chord { effect: Effect::Step { backwards: false }, seq: 1 }, true, &s, &mut f);
        handle(Posted::Chord { effect: Effect::Choose, seq: 1 }, true, &s, &mut f);
        handle(Posted::Chord { effect: Effect::Cancel, seq: 1 }, true, &s, &mut f);
        handle(Posted::Lost, true, &s, &mut f);
        assert_eq!((f.started, f.windows_started, f.opened.len(), f.applied.len(), f.closed), (0, 0, 0, 0, 0), "log-only opens, toggles and applies nothing");
        assert!(f.lines.iter().all(|l| l.contains("would")), "{:?}", f.lines);
        assert_eq!(f.lines.len(), 4);
        assert_eq!(s.take_reset(), None, "and gives nothing up");
    }

    #[test]
    fn the_chord_opens_the_switcher_then_drives_it() {
        let mut f = Fake { can_open: true, ..Default::default() };
        let s = shared();
        handle(Posted::Chord { effect: Effect::Open { scope: Scope::ThisApp, backwards: true }, seq: 4 }, false, &s, &mut f);
        assert_eq!(f.opened, vec![(Scope::ThisApp, true, 4)]);
        handle(Posted::Chord { effect: Effect::Step { backwards: false }, seq: 4 }, false, &s, &mut f);
        handle(Posted::Chord { effect: Effect::Move(Dir::Left), seq: 4 }, false, &s, &mut f);
        handle(Posted::Chord { effect: Effect::Choose, seq: 4 }, false, &s, &mut f);
        assert_eq!(f.applied, vec![Effect::Step { backwards: false }, Effect::Move(Dir::Left), Effect::Choose]);
        assert_eq!(f.lines, vec!["switcher: opened", "switcher: chose"]);
        assert_eq!(s.take_reset(), None);
    }

    #[test]
    fn a_switcher_that_could_not_be_opened_gives_the_chord_up_at_once() {
        let mut f = Fake { can_open: false, ..Default::default() };
        let s = shared();
        handle(Posted::Chord { effect: Effect::Open { scope: Scope::AllWindows, backwards: false }, seq: 9 }, false, &s, &mut f);
        assert_eq!(s.take_reset(), Some(rf_win::winkey::shared::Reset { seq: 9, give_up: true }));
        assert_eq!(f.lines, vec!["switcher: could not be opened; the chord was given up"]);
    }

    #[test]
    fn a_layer_that_lost_track_closes_the_switcher_only_if_one_is_open() {
        let mut f = Fake { switcher_up: true, ..Default::default() };
        let s = shared();
        handle(Posted::Lost, false, &s, &mut f);
        assert_eq!(f.lines, vec!["switcher: closed (the keyboard layer lost track of the chord)"]);
        handle(Posted::Lost, false, &s, &mut f);
        assert_eq!(f.closed, 2);
        assert_eq!(f.lines.len(), 1, "no switcher was open the second time: nothing to say");
    }

    #[test]
    fn no_log_line_names_a_key() {
        // every line this module can write, from the code that writes them
        let src = include_str!("keylayer.rs");
        let code: String = src.split("#[cfg(test)]").next().unwrap_or(src).lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
        for stmt in code.split("a.log(").skip(1).chain(code.split("log::").skip(1)) {
            let line = stmt.split(';').next().unwrap_or("");
            for banned in ["vk", "scan", "flags", "Key::", "RawKey", "KeyInput", "{p", "{effect", "{:?}"] {
                assert!(!line.contains(banned), "a log line mentions `{banned}`: {line}");
            }
        }
    }

    /// The whole path but the window: the real service over a fake feed, its posts into `handle`, a fake in place of GPUI.
    struct SharedProbe(Arc<FakeProbe>);
    impl KeyProbe for SharedProbe {
        fn down(&self, vk: u32) -> bool {
            self.0.down(vk)
        }
    }

    #[test]
    fn alt_tab_through_the_service_the_dispatcher_and_the_handler_opens_chooses_and_masks() {
        let got: Arc<parking_lot::Mutex<Vec<Posted>>> = Default::default();
        let g = got.clone();
        let deliver: Deliver = Arc::new(move |p| g.lock().push(p));
        let clock = Arc::new(Clock::manual());
        clock.set(50);
        let mask = Arc::new(FakeMask::default());
        let mut svc = KeyService::new(FakeFeed::default(), mask.clone(), Box::new(SharedProbe(Arc::new(FakeProbe::default()))), Box::new(FakeCanary::default()), deliver, clock, false);
        svc.set_wanted(false, true).unwrap();
        let shared = svc.shared().unwrap();
        let f = svc.feed_mut();
        f.push_raw(VK_LMENU, 0x38, LLKHF_ALTDOWN, true);
        assert!(f.push_raw(VK_TAB, 0x0F, LLKHF_ALTDOWN, true));
        f.push_raw(VK_TAB, 0x0F, LLKHF_ALTDOWN, false);
        f.push_raw(VK_LMENU, 0x38, 0, false);
        for _ in 0..400 {
            if got.lock().len() >= 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let posts = got.lock().clone();
        let mut fake = Fake { can_open: true, ..Default::default() };
        for p in posts {
            handle(p, false, &shared, &mut fake);
        }
        assert_eq!(fake.opened.len(), 1);
        assert_eq!(fake.applied, vec![Effect::Choose]);
        assert_eq!(mask.sent(), 1, "the Alt release was masked");
    }

    #[test]
    fn when_the_switcher_cannot_open_the_next_tab_goes_to_windows_through_the_whole_path() {
        let got: Arc<parking_lot::Mutex<Vec<Posted>>> = Default::default();
        let g = got.clone();
        let deliver: Deliver = Arc::new(move |p| g.lock().push(p));
        let clock = Arc::new(Clock::manual());
        clock.set(50);
        let mut svc = KeyService::new(FakeFeed::default(), Arc::new(FakeMask::default()), Box::new(SharedProbe(Arc::new(FakeProbe::default()))), Box::new(FakeCanary::default()), deliver, clock, false);
        svc.set_wanted(true, true).unwrap();
        let shared = svc.shared().unwrap();
        svc.feed_mut().push_raw(VK_LMENU, 0x38, LLKHF_ALTDOWN, true);
        assert!(svc.feed_mut().push_raw(VK_TAB, 0x0F, LLKHF_ALTDOWN, true), "swallowed first");
        for _ in 0..400 {
            if !got.lock().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let first = got.lock()[0];
        let mut fake = Fake { can_open: false, ..Default::default() };
        handle(first, false, &shared, &mut fake);
        svc.feed_mut().push_raw(VK_TAB, 0x0F, LLKHF_ALTDOWN, false);
        assert!(!svc.feed_mut().push_raw(VK_TAB, 0x0F, LLKHF_ALTDOWN, true), "given up: the next Tab is Windows'");
    }

    #[test]
    fn the_keyboard_layer_calls_no_window_function_of_its_own() {
        // the file asks the switcher and the dock for everything, and never touches a window handle or a hook itself
        let src = include_str!("keylayer.rs");
        let code: String = src.split("#[cfg(test)]").next().unwrap_or(src).lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
        for banned in ["SetWindowsHookEx", "SendInput", "RegisterHotKey", "SetWindowPos", "ShowWindow", "PostMessage", "SendMessage"] {
            assert!(!code.contains(banned), "{banned}");
        }
    }

    #[test]
    fn win_e_opens_a_file_window_and_win_d_shows_the_desktop_and_each_says_so() {
        let mut f = Fake::default();
        handle(Posted::WinCombo(rf_win::winkey::Combo::Explorer), false, &shared(), &mut f);
        handle(Posted::WinCombo(rf_win::winkey::Combo::Desktop), false, &shared(), &mut f);
        assert_eq!((f.files, f.desktops), (1, 1));
        assert_eq!(f.lines, vec!["win+e: opened a file window", "win+d: show desktop toggled"]);
    }

    #[test]
    fn win_space_switches_the_layout_and_nothing_in_log_only_mode() {
        let mut f = Fake::default();
        handle(Posted::WinCombo(rf_win::winkey::Combo::NextLayout), true, &shared(), &mut f);
        assert_eq!(f.layouts, 0);
        assert!(f.lines.last().unwrap().contains("would"));
        handle(Posted::WinCombo(rf_win::winkey::Combo::NextLayout), false, &shared(), &mut f);
        assert_eq!(f.layouts, 1);
    }

    #[test]
    fn win_shift_s_starts_the_screen_snip_and_says_so() {
        let mut f = Fake::default();
        handle(Posted::WinCombo(rf_win::winkey::Combo::Snip), false, &shared(), &mut f);
        assert_eq!((f.snips, f.files, f.desktops), (1, 0, 0));
        assert_eq!(f.lines, vec!["win+shift+s: screen snip started"]);
    }

    #[test]
    fn win_r_opens_the_run_dialog_or_falls_back_to_quick_search() {
        let mut ok = Fake { run_works: true, ..Default::default() };
        handle(Posted::WinCombo(rf_win::winkey::Combo::Run), false, &shared(), &mut ok);
        assert_eq!((ok.runs, ok.quick_searches), (1, 0));
        assert_eq!(ok.lines, vec!["win+r: opened the Run dialog"]);

        let mut fb = Fake { run_works: false, ..Default::default() };
        handle(Posted::WinCombo(rf_win::winkey::Combo::Run), false, &shared(), &mut fb);
        assert_eq!((fb.runs, fb.quick_searches), (1, 1));
        assert_eq!(fb.lines, vec!["win+r: Windows' Run dialog could not be opened; quick search was opened"]);
    }

    #[test]
    fn win_i_opens_windows_settings_and_nothing_in_log_only_mode() {
        let mut f = Fake::default();
        handle(Posted::WinCombo(rf_win::winkey::Combo::Settings), true, &shared(), &mut f);
        assert_eq!(f.settings, 0);
        assert!(f.lines.last().unwrap().contains("would"));
        handle(Posted::WinCombo(rf_win::winkey::Combo::Settings), false, &shared(), &mut f);
        assert_eq!(f.settings, 1);
        assert_eq!(f.lines.last().unwrap(), "win+i: opened Windows Settings");
    }

    #[test]
    fn ctrl_shift_esc_opens_the_task_manager_and_says_so() {
        let mut f = Fake::default();
        handle(Posted::TaskManager, false, &shared(), &mut f);
        assert_eq!(f.task_managers, 1);
        assert_eq!(f.lines, vec!["ctrl+shift+esc: the task manager"]);
        let mut f = Fake::default();
        handle(Posted::TaskManager, true, &shared(), &mut f);
        assert_eq!(f.task_managers, 0, "log only: nothing opens");
    }

    #[test]
    fn ctrl_shift_esc_is_taken_by_one_process_only_and_only_with_the_add_on() {
        use super::{Role, task_manager_wanted};
        assert!(!task_manager_wanted(Role::Dock, false, true, true), "the setting is off: never");
        assert!(!task_manager_wanted(Role::Dock, true, false, true) && !task_manager_wanted(Role::Main, true, false, false), "no add-on: Windows keeps the key");
        assert!(task_manager_wanted(Role::Dock, true, true, true), "the dock runs: the dock takes it");
        assert!(!task_manager_wanted(Role::Main, true, true, true), "... and the file manager leaves it to the dock");
        assert!(task_manager_wanted(Role::Main, true, true, false), "no dock: the file manager takes it");
    }

    #[test]
    fn win_s_opens_the_docks_search_and_says_so() {
        let mut f = Fake::default();
        handle(Posted::WinCombo(rf_win::winkey::Combo::Search), false, &shared(), &mut f);
        assert_eq!((f.searches, f.snips), (1, 0));
        assert_eq!(f.lines, vec!["win+s: the dock's search"]);
        let mut f = Fake::default();
        handle(Posted::WinCombo(rf_win::winkey::Combo::Search), true, &shared(), &mut f);
        assert_eq!(f.searches, 0, "log only: nothing opens");
    }

    #[test]
    fn win_a_and_win_n_open_the_docks_panels_and_say_so() {
        let mut f = Fake::default();
        handle(Posted::WinCombo(rf_win::winkey::Combo::ControlCentre), false, &shared(), &mut f);
        handle(Posted::WinCombo(rf_win::winkey::Combo::Notifications), false, &shared(), &mut f);
        assert_eq!(f.lines, vec!["win+a: the dock's control centre", "win+n: the dock's notifications"]);
        let mut f = Fake::default();
        handle(Posted::WinCombo(rf_win::winkey::Combo::ControlCentre), true, &shared(), &mut f);
        handle(Posted::WinCombo(rf_win::winkey::Combo::Notifications), true, &shared(), &mut f);
        assert_eq!(f.lines, vec!["win+a: would open the dock's control centre (log only)", "win+n: would open the dock's notifications (log only)"]);
    }

    #[test]
    fn in_log_only_mode_the_chords_open_and_toggle_nothing() {
        let mut f = Fake::default();
        handle(Posted::WinCombo(rf_win::winkey::Combo::Explorer), true, &shared(), &mut f);
        handle(Posted::WinCombo(rf_win::winkey::Combo::Desktop), true, &shared(), &mut f);
        handle(Posted::WinCombo(rf_win::winkey::Combo::Run), true, &shared(), &mut f);
        handle(Posted::WinCombo(rf_win::winkey::Combo::Snip), true, &shared(), &mut f);
        assert_eq!((f.files, f.desktops, f.runs, f.quick_searches, f.snips), (0, 0, 0, 0, 0));
        assert!(f.lines.iter().all(|l| l.contains("would")), "{:?}", f.lines);
    }

    #[test]
    fn the_chords_are_ours_only_with_the_switch_on_and_no_explorer_as_the_shell() {
        use rf_win::shellhost::ShellMode::{Beside, Shell};
        assert!(combos_wanted(true, Some(Shell)));
        assert!(!combos_wanted(true, Some(Beside)), "Explorer answers them itself");
        assert!(!combos_wanted(true, None), "the host has not looked yet: left to Windows");
        assert!(!combos_wanted(false, Some(Shell)), "the switch is off");
    }

    #[test]
    fn an_exclusive_full_screen_program_keeps_alt_tab_for_windows_only_while_explorer_is_there() {
        use rf_win::shellhost::ShellMode::{Beside, Shell};
        assert!(windows_switcher_takes_full_screen(true, Some(Beside)), "Explorer's switcher takes an exclusive full-screen program out of full screen");
        assert!(windows_switcher_takes_full_screen(true, None), "the host has not looked yet: left to Windows, as before");
        assert!(!windows_switcher_takes_full_screen(true, Some(Shell)), "as the shell nothing else answers Alt+Tab: ours opens");
        assert!(!windows_switcher_takes_full_screen(false, Some(Beside)) && !windows_switcher_takes_full_screen(false, Some(Shell)), "a borderless full-screen window (not exclusive) never takes Alt+Tab for Windows");
    }

    #[test]
    fn the_ready_line_says_what_each_key_does_and_names_no_key_code() {
        assert_eq!(ready_line(true, false, true, false), "keys: ready - a tap of the Windows key opens our Start panel; Win+E opens a file window, Win+D shows the desktop, Win+R opens Run, Win+Shift+S starts the screen snip, and Win+. and Win+V ask for the Windows input panel");
        assert_eq!(ready_line(true, true, false, false), "keys: ready - a tap of the Windows key opens our Start panel; Win+E, Win+D, Win+R, Win+Shift+S, Win+. and Win+V are left to Explorer; Alt+Tab opens our switcher");
        assert_eq!(ready_line(false, true, false, true), "keys: ready - Alt+Tab opens our switcher (log only: nothing is swallowed, sent or opened)");
    }
}
