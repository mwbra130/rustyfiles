//! What a click on the dock does to other programs: start an app, bring one of its windows forward, minimise it.
//!
//! Everything here can wait on another program (a window that does not answer, a shell extension), so call it from a worker thread,
//! never from the UI thread. COM is initialised on the calling thread by the functions that need it.

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    GW_OWNER, GetClassNameW, GetLastActivePopup, GetWindow, HWND_TOP, IsIconic, IsWindow, IsWindowVisible, PostMessageW, SC_MINIMIZE, SC_RESTORE, SW_MINIMIZE, SW_RESTORE, SWP_ASYNCWINDOWPOS,
    SWP_NOMOVE, SWP_NOSIZE, SetWindowPos, ShowWindowAsync, WM_SYSCOMMAND,
};

use super::model::{ClickAction, IconSource, Launch};

/// Lets the program about to be started take the foreground.
///
/// WHY (Microsoft Store pinned to the Dock opened behind the window in front): the Dock's islands never become the active window, and
/// a packaged app is not started by this process but by the activation manager, so Windows' foreground lock applied to its window. A
/// program that hands the start to a copy of it already running has the same trouble. This process has just had the user's click, so
/// it may pass the right on, as the Start panel does before it starts an app (`let_it_come_forward`). Called right before the start:
/// the right passed on ends with the user's next click or key.
fn let_it_come_forward() {
    crate::look::win::allow_any_foreground();
}

/// Starts an app (a middle click starts another instance of one that is running: the same call). Packaged apps go through the
/// application activation manager, everything else through the shell's "open", as a double click in Explorer would.
pub fn start(launch: &Launch) -> anyhow::Result<()> {
    let_it_come_forward();
    match launch {
        Launch::Link(p) => open_with_shell(p.as_os_str(), "", None),
        Launch::Exe { path, args } => open_with_shell(path.as_os_str(), args, path.parent()),
        Launch::Packaged(id) => start_packaged(id),
    }
}

/// Starts an executable and asks for its task window to come forward. The shell's `SW_SHOWNORMAL` request can leave the window
/// behind the app that had the keyboard when a global shortcut was pressed.
pub fn start_and_activate(launch: &Launch, front: isize) -> anyhow::Result<()> {
    let Launch::Exe { path, .. } = launch else { return start(launch) };
    start(launch)?;
    let path = path.clone();
    // The shell thread is free to serve its other callers while HyperTask creates its window.
    if let Err(e) = std::thread::Builder::new().name("dock-activate-program".into()).spawn(move || {
        let target = wait_for_program_window(front, super::foreground_root, || crate::tasklist::window_for_program(&path), || {
            std::thread::sleep(std::time::Duration::from_millis(50));
        });
        if let Some(hwnd) = target
            && crate::tasklist::window_for_program(&path) == Some(hwnd)
            && super::foreground_root() == front
        {
            use crate::switcher::activate::{activate, Win32Ops};
            let _ = activate(&mut Win32Ops, hwnd);
        }
    }) {
        log::debug!("dock: cannot start the activation worker: {e}");
    }
    Ok(())
}

/// Give the program up to a second to create a window. If the user has moved to a different window, leave the focus there.
fn wait_for_program_window(front: isize, mut foreground: impl FnMut() -> isize, mut find: impl FnMut() -> Option<isize>, mut wait: impl FnMut()) -> Option<isize> {
    for attempt in 0..=20 {
        if foreground() != front {
            return None;
        }
        if let Some(hwnd) = find() {
            return (hwnd != front && foreground() == front).then_some(hwnd);
        }
        if attempt < 20 {
            wait();
        }
    }
    None
}

/// Opens `files` with an app, as dropping them on its dock icon does (issue 41: "drag-and-drop support for files onto running
/// applications in the Dock"). A program gets them as arguments after its own; a shortcut's program the same way, the shortcut's
/// arguments first; a packaged app, and a shortcut that leads to one, through the activation manager's "open" for files. A
/// shortcut whose program cannot be read (an installer's advertised shortcut) is opened by the shell with the files as its
/// parameters. `false` when the app takes no files: nothing was done.
pub fn open_files(launch: &Launch, files: &[std::path::PathBuf]) -> anyhow::Result<bool> {
    anyhow::ensure!(!files.is_empty(), "no files");
    let_it_come_forward();
    let quoted = quote_all(files);
    match launch {
        Launch::Exe { path, args } => {
            only_names(path, args, files)?;
            open_with_shell(path.as_os_str(), &after(args, &quoted), path.parent())?;
        }
        Launch::Packaged(id) => return open_packaged(id, files),
        Launch::Link(lnk) => {
            crate::shell::ensure_com();
            match super::pins::read_link(lnk) {
                Some(f) if f.target.is_file() => {
                    only_names(&f.target, &f.args, files)?;
                    open_with_shell(f.target.as_os_str(), &after(&f.args, &quoted), f.target.parent())?;
                }
                Some(f) if f.aumid.as_deref().is_some_and(|a| !a.is_empty()) => return open_packaged(f.aumid.as_deref().unwrap_or_default(), files),
                _ => open_with_shell(lnk.as_os_str(), &quoted, None)?,
            }
        }
    }
    Ok(true)
}

/// An error for a file whose name the program would read as more than a name (`rf_core::launchguard`): a shell's icon.
pub fn only_names(exe: &std::path::Path, args: &str, files: &[std::path::PathBuf]) -> anyhow::Result<()> {
    let names: Vec<String> = files.iter().map(|f| f.to_string_lossy().into_owned()).collect();
    let ok = rf_core::launchguard::takes_as_names(exe, &split(args), names.iter().map(String::as_str));
    anyhow::ensure!(ok, "{} would read the file's name as a command", exe.display());
    Ok(())
}

/// A shortcut's arguments one by one, as Windows' programs read them.
pub(super) fn split(args: &str) -> Vec<String> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::UI::Shell::CommandLineToArgvW;
    // (the first word is read by other rules, so it is not one of the arguments)
    let line: Vec<u16> = "program ".encode_utf16().chain(args.encode_utf16().filter(|&c| c != 0)).chain([0]).collect();
    let mut count = 0;
    unsafe {
        let list = CommandLineToArgvW(windows::core::PCWSTR(line.as_ptr()), &mut count);
        if list.is_null() {
            return Vec::new();
        }
        let out = std::slice::from_raw_parts(list, count.max(0) as usize).iter().skip(1).map(|p| String::from_utf16_lossy(p.as_wide())).collect();
        let _ = LocalFree(Some(HLOCAL(list.cast())));
        out
    }
}

/// The program behind a running window (for an app the dock has no way to start: it is given the files the same way).
pub fn program_of_window(hwnd: isize) -> Option<std::path::PathBuf> {
    let mut pid = 0u32;
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid)) };
    (pid != 0).then(|| crate::switcher::source::exe_of(pid)).flatten()
}

/// `first`, then `rest`, with one space between when both are there.
fn after(first: &str, rest: &str) -> String {
    match (first.trim(), rest) {
        ("", r) => r.to_string(),
        (f, "") => f.to_string(),
        (f, r) => format!("{f} {r}"),
    }
}

/// Paths as arguments: each in quotes. A path that ends in a backslash (a drive's root, `C:\`) gets a second one, or the closing
/// quote would be read as a quote character (`"C:\"` is `C:"` to the program).
fn quote_all(files: &[std::path::PathBuf]) -> String {
    files
        .iter()
        .map(|f| {
            let s = f.to_string_lossy();
            if s.ends_with('\\') { format!("\"{s}\\\"") } else { format!("\"{s}\"") }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A packaged app's "open" for files. On a thread of its own and not waited for: the activation manager can start the app and not
/// return (see `crate::activate`); what it answers is logged.
///
/// An app that declares no file types is not asked (`false`): Windows answers that it does not support the contract, but first repairs
/// the package's registration, which closes the running app and everything it started (issue 8893).
fn open_packaged(aumid: &str, files: &[std::path::PathBuf]) -> anyhow::Result<bool> {
    if !super::iconload::opens_files(aumid) {
        return Ok(false);
    }
    let (aumid, files) = (aumid.to_string(), files.to_vec());
    std::thread::Builder::new().name("dock-open-files".into()).spawn(move || {
        if let Err(e) = activate_for_files(&aumid, &files) {
            log::warn!("dock: {aumid} did not take the dropped files: {e:#}");
        }
    })?;
    Ok(true)
}

fn activate_for_files(aumid: &str, files: &[std::path::PathBuf]) -> anyhow::Result<()> {
    use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, CoCreateInstance};
    use windows::Win32::UI::Shell::{
        ApplicationActivationManager, IApplicationActivationManager, ILCreateFromPathW, ILFree, SHCreateShellItemArrayFromIDLists,
    };
    use windows::core::{PCWSTR, w};
    crate::shell::ensure_com();
    let pidls: Vec<_> = files
        .iter()
        .map(|f| {
            let w = crate::wide::wide(f.as_os_str());
            unsafe { ILCreateFromPathW(PCWSTR(w.as_ptr())) }
        })
        .filter(|p| !p.is_null())
        .collect();
    let list: Vec<_> = pidls.iter().map(|&p| p as *const _).collect();
    let array = unsafe { SHCreateShellItemArrayFromIDLists(&list) };
    for p in pidls {
        unsafe { ILFree(Some(p)) };
    }
    let array = array?;
    let manager: IApplicationActivationManager = unsafe { CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)? };
    let id = crate::wide::wide(aumid);
    unsafe { manager.ActivateForFile(PCWSTR(id.as_ptr()), &array, w!("open"))? };
    Ok(())
}

fn open_with_shell(file: &std::ffi::OsStr, args: &str, dir: Option<&std::path::Path>) -> anyhow::Result<()> {
    use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::PCWSTR;
    crate::shell::ensure_com();
    let file = crate::wide::wide(file);
    let args = (!args.is_empty()).then(|| crate::wide::wide(args));
    let dir = dir.filter(|d| !d.as_os_str().is_empty()).map(crate::wide::wide);
    let (mon_mask, monitor) = crate::shell::launch_monitor();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        // NOASYNC: the call returns when the shell is done. It runs on a thread that ends right after, and a verb the shell hands to
        // another thread (DDE, some extensions) would otherwise be lost with it.
        fMask: mon_mask | SEE_MASK_NOASYNC,
        // Null verb (the default action, as Explorer and `crate::shell` use): passing "open" on a `.lnk` makes `ShellExecuteExW`
        // enumerate and load every registered `ContextMenuHandlers` shell extension before starting the target.
        lpVerb: PCWSTR::null(),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: args.as_ref().map_or(PCWSTR::null(), |a| PCWSTR(a.as_ptr())),
        lpDirectory: dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        Anonymous: monitor,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info)? };
    Ok(())
}

fn start_packaged(aumid: &str) -> anyhow::Result<()> {
    start_packaged_with(aumid, "")
}

/// [`start`] of a packaged app with an argument string (a jump-list task such as "New window" carries one).
///
/// The activation goes through the one shared function (`crate::activate::packaged`: a thread of its own and a short wait, because
/// with no Explorer the activation manager starts the app and never returns). An error from it sends the start to the shell, as before;
/// when that fails too the error says both, so that "class not registered" from a shell that is not there is not taken for "the app
/// was moved". An activation that fails only AFTER its wait (it was reported as started) runs the same shell step from its own
/// thread, so the second step is not lost to a slow activation.
pub fn start_packaged_with(aumid: &str, args: &str) -> anyhow::Result<()> {
    let_it_come_forward();
    let first = match crate::activate::packaged_with(aumid, args, crate::activate::Late::Shell) {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    // an id the manager does not know (a classic app that sets an id of its own): the shell can start it by the same name
    log::debug!("dock: activation of {aumid} failed ({first}), trying the shell");
    crate::shellfolder::open(&format!("shell:AppsFolder\\{aumid}")).map_err(|second| anyhow::anyhow!("{first}; the shell: {second}"))
}

/// How a task window is brought forward, once its restore (if it was minimised) has been asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    /// The usual way: the foreground calls.
    Front,
    /// The way Alt+Tab itself switches (`SwitchToThisWindow`): for a minimised window whose restore Windows refused.
    AltTab,
}

/// The decision of [`activate`]. A restore is refused for a window of a program that runs with more rights than ours (as
/// administrator: `ShowWindowAsync` answers false, error 5), and a window that stays minimised cannot be brought forward by any
/// foreground call. Measured on a real PC (the app was the
/// one running as administrator): the restore was refused and the window stayed minimised, `SwitchToThisWindow` restored it and put
/// it in front.
pub fn way(minimized: bool, restore_taken: bool) -> Way {
    if minimized && !restore_taken { Way::AltTab } else { Way::Front }
}

/// Whether a restore from the dock goes without DWM's animation ([`disable_transitions`]).
///
/// With no Explorer (issue 2086) on any Windows. And on Windows 10 in every mode: two reports from Windows 10 (the rustyfiles
/// Discord, 2026-12-18; builds 19044 and 19045, the Dock standing in for the taskbar while Explorer runs underneath) describe the
/// same thing as issue 2086: a click on the icon of a minimised app gives it the keyboard (Alt+F4 closes it) but the window is
/// not seen until the next window change; with Windows' "Animate windows when minimizing and maximizing" off it came up every
/// time. Not tried on a Windows 10 PC of our own: there is none. On Windows 11 beside Explorer the animation works and stays.
/// Pure.
pub fn restore_without_animation(shell: bool, win11: bool) -> bool {
    shell || !win11
}

/// Turns DWM's minimize/restore animation off (`true`) or back on for one window. `false`: DWM refused (the window is gone).
///
/// Issue 2086: with no Explorer, a window restored from the dock stayed invisible until the next window change, although Windows
/// already had it restored, in front and uncloaked; with "Animate windows when minimizing and maximizing" off it showed at once. The
/// restore animation is what never got on the screen. Turned off for this one window, not system-wide (that is the user's setting).
fn disable_transitions(h: HWND, disabled: bool) -> bool {
    use windows::Win32::Graphics::Dwm::{DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute};
    // (a four-byte BOOL)
    let value = u32::from(disabled);
    unsafe { DwmSetWindowAttribute(h, DWMWA_TRANSITIONS_FORCEDISABLED, &value as *const u32 as *const _, size_of::<u32>() as u32) }
        .inspect_err(|e| log::debug!("dock: transitions disabled={disabled} for {h:?} refused: {e}"))
        .is_ok()
}

/// How a window should be restored or minimized (issue 4818).
///
/// Classic Delphi applications (such as EZDML) route taskbar minimization and restoration through a hidden/0x0 `TApplication`
/// window (either the task window itself or the window's `GW_OWNER`). Calling `ShowWindowAsync(SW_RESTORE)` directly on
/// `TApplication` un-minimizes that 0x0 window without running Delphi's `WM_SYSCOMMAND(SC_RESTORE)` handler
/// (`Application.Restore`), leaving the main form hidden. Posting `WM_SYSCOMMAND` with `SC_RESTORE` (as Explorer's taskbar does)
/// restores both `TApplication` and its owned forms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RestorePlan {
    /// Normal Win32 window: `ShowWindowAsync(target, SW_RESTORE)` as before.
    ShowWindow(isize),
    /// Delphi `TApplication` window: `PostMessageW(target, WM_SYSCOMMAND, SC_RESTORE, 0)`.
    SysCommand(isize),
}

impl RestorePlan {
    pub(crate) fn target(self) -> isize {
        match self {
            RestorePlan::ShowWindow(h) | RestorePlan::SysCommand(h) => h,
        }
    }
}

pub(crate) fn is_delphi_app_class(class: &str) -> bool {
    class.eq_ignore_ascii_case("TApplication")
}

/// Pure decision for [`restore_target_async`] and [`is_minimized_target`]: returns which handle to restore and how, plus whether
/// it is currently minimized.
pub(crate) fn plan_restore(hwnd: isize, class: &str, owner: Option<(isize, &str, bool)>, hwnd_minimized: bool) -> (RestorePlan, bool) {
    if is_delphi_app_class(class) {
        return (RestorePlan::SysCommand(hwnd), hwnd_minimized);
    }
    if let Some((owner_hwnd, owner_class, owner_minimized)) = owner
        && owner_hwnd != 0
        && is_delphi_app_class(owner_class)
        // Issue 5987 (MobaXterm): the form alone is minimized and its owner is not. Such a program ignores SC_RESTORE on the
        // owner; restoring the form itself works.
        && (owner_minimized || !hwnd_minimized)
    {
        return (RestorePlan::SysCommand(owner_hwnd), owner_minimized || hwnd_minimized);
    }
    (RestorePlan::ShowWindow(hwnd), hwnd_minimized)
}

fn class_of(h: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    if n <= 0 { String::new() } else { String::from_utf16_lossy(&buf[..n as usize]) }
}

/// The hidden `TApplication` window behind `h` (either `h` itself or its `GW_OWNER`), when `h` belongs to a classic Delphi app.
fn delphi_app_window(h: HWND) -> Option<HWND> {
    if is_delphi_app_class(&class_of(h)) {
        return Some(h);
    }
    let owner = unsafe { GetWindow(h, GW_OWNER) }.ok()?;
    if !owner.is_invalid() && is_delphi_app_class(&class_of(owner)) { Some(owner) } else { None }
}

fn inspect_restore(h: HWND) -> (RestorePlan, bool) {
    let class = class_of(h);
    let owner_hwnd = unsafe { GetWindow(h, GW_OWNER) }.ok().filter(|o| !o.is_invalid());
    let owner_info = owner_hwnd.map(|o| (o.0 as isize, class_of(o), unsafe { IsIconic(o).as_bool() }));
    let hwnd_min = unsafe { IsIconic(h).as_bool() };
    plan_restore(h.0 as isize, &class, owner_info.as_ref().map(|(oh, c, m)| (*oh, c.as_str(), *m)), hwnd_min)
}

/// Whether `h` (or its Delphi `TApplication` owner) is minimized.
pub(crate) fn is_minimized_target(h: HWND) -> bool {
    inspect_restore(h).1
}

/// The handle to restore (the window itself, or its Delphi `TApplication` owner).
pub(crate) fn restore_target(h: HWND) -> HWND {
    HWND(inspect_restore(h).0.target() as *mut _)
}

/// Asks to restore `h` (or its Delphi `TApplication` owner via `WM_SYSCOMMAND`/`SC_RESTORE`) without blocking on the target thread.
/// Returns `(restore_hwnd, minimized, accepted)`.
pub(crate) fn restore_target_async(h: HWND) -> (HWND, bool, bool) {
    let (plan, minimized) = inspect_restore(h);
    let target = HWND(plan.target() as *mut _);
    if !minimized {
        return (target, false, false);
    }
    let accepted = match plan {
        RestorePlan::ShowWindow(_) => unsafe { ShowWindowAsync(target, SW_RESTORE).as_bool() },
        RestorePlan::SysCommand(_) => unsafe { PostMessageW(Some(target), WM_SYSCOMMAND, WPARAM(SC_RESTORE as usize), LPARAM(0)).is_ok() },
    };
    (target, true, accepted)
}

/// A certificate warning can open while another app has the keyboard. Clicking the Dock then gave
/// the keyboard to the disabled window behind it. The warning may never have been active.
fn enabled_dialog(owner: HWND) -> Option<HWND> {
    use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
    use windows::Win32::UI::WindowsAndMessaging::{GW_ENABLEDPOPUP, GWL_EXSTYLE, GetWindowLongPtrW, GetWindowThreadProcessId, WS_EX_NOACTIVATE};

    // SAFETY: these queries borrow no window data. A popup can close between calls.
    unsafe {
        if IsWindowEnabled(owner).as_bool() {
            return None;
        }
        let dialog = GetWindow(owner, GW_ENABLEDPOPUP).ok()?;
        if dialog == owner || !IsWindowVisible(dialog).as_bool() || !IsWindowEnabled(dialog).as_bool() || IsIconic(dialog).as_bool()
            || GetWindowLongPtrW(dialog, GWL_EXSTYLE) as u32 & WS_EX_NOACTIVATE.0 != 0 || crate::tasklist::cloaked(dialog)
        {
            return None;
        }
        let (mut app, mut popup) = (0, 0);
        if GetWindowThreadProcessId(owner, Some(&mut app)) == 0 || GetWindowThreadProcessId(dialog, Some(&mut popup)) == 0
            || app != popup || GetWindow(dialog, GW_OWNER).ok()? != owner || IsWindowEnabled(owner).as_bool()
        {
            return None;
        }
        Some(dialog)
    }
}

/// Give a disabled window's dialog the keyboard. A Delphi TApplication keeps its own choice of form.
pub(crate) fn focus_target(h: HWND) -> HWND {
    let Some(app) = delphi_app_window(h) else { return enabled_dialog(h).unwrap_or(h) };
    let popup = unsafe { GetLastActivePopup(app) };
    if !popup.is_invalid() && popup != app && unsafe { IsWindowVisible(popup).as_bool() } { popup } else { h }
}

/// Brings a task window to the front and gives it the keyboard; a minimised one is restored first. The restore is asked
/// without waiting (a window that hangs must not hang the dock).
pub fn activate(hwnd: isize) {
    let h = HWND(hwnd as *mut _);
    let (restore_h, minimized, taken, disabled) = unsafe {
        if !IsWindow(Some(h)).as_bool() {
            return;
        }
        let (plan, minimized) = inspect_restore(h);
        let restore_h = HWND(plan.target() as *mut _);
        // Issue 2086: no animation for the restore where it never gets on the screen (`restore_without_animation`)
        let shell = crate::shellhost::mode::detect() == crate::shellhost::ShellMode::Shell;
        let disabled = minimized && restore_without_animation(shell, crate::osver::is_win11()) && disable_transitions(restore_h, true);
        let taken = if !minimized {
            false
        } else {
            match plan {
                RestorePlan::ShowWindow(_) => ShowWindowAsync(restore_h, SW_RESTORE).as_bool(),
                RestorePlan::SysCommand(_) => PostMessageW(Some(restore_h), WM_SYSCOMMAND, WPARAM(SC_RESTORE as usize), LPARAM(0)).is_ok(),
            }
        };
        (restore_h, minimized, taken, disabled)
    };
    if taken {
        // Issue 2086: the restore is carried out by the window's own thread, later. Asked for the foreground while it is still
        // minimised, Windows gave it nothing, and the window came up behind the others until the next key or click. A short wait,
        // given up on a window that does not answer.
        wait_restored(restore_h, std::time::Duration::from_millis(400));
    }
    // (the window's own animations again, once the restore is done or given up on; the attribute cannot be read, so this is "on")
    if disabled {
        disable_transitions(restore_h, false);
    }
    // Issue 2086: after Show Desktop the desktop stands above the programs until one of them gets the foreground (and only a second
    // after Win+D). When Windows refused the dock that foreground, the restored window stayed under the desktop. The user asked
    // for this window: Show Desktop is over whatever the foreground call answers, as it is for Explorer's taskbar.
    if crate::desktop::cover::is_raised() {
        crate::desktop::cover::set_raised(false);
        crate::desktop::cover::reinsert_all();
    }
    match way(minimized, taken) {
        Way::AltTab => unsafe { windows::Win32::UI::WindowsAndMessaging::SwitchToThisWindow(restore_h, true) },
        Way::Front => crate::window::bring_to_front(focus_target(h).0 as isize),
    }
    // Not only after a restore: a full-screen game that is always on top while it has the keyboard gives that up a moment after losing
    // it, and Windows then puts it above every ordinary window, the one just brought forward included. The app picked in the Dock
    // stayed behind the game until the second click.
    see_it_on_top(hwnd);
}

/// What [`see_it_on_top`] does at one of its looks. Pure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lift {
    /// It stands where it should, or the user is somewhere else by now.
    Leave,
    Raise,
    /// Raising did not help: the way Alt+Tab itself switches.
    AltTab,
}

fn lift(has_keyboard: bool, covered: bool, look: usize) -> Lift {
    match (has_keyboard && covered, look) {
        (false, _) => Lift::Leave,
        (true, 0) => Lift::Raise,
        (true, _) => Lift::AltTab,
    }
}

/// Looks twice, a moment after a window was brought forward, whether the window that got the keyboard also came above the others, and
/// lifts it when it did not. Issue 3446: some programs (Tauri windows) were left under the window that had been in front, with the raise that goes with the
/// foreground call already done; the same program run as administrator, whose restore goes the Alt+Tab way ([`way`]), always came up.
pub(crate) fn see_it_on_top(hwnd: isize) {
    const LOOKS_MS: [u64; 2] = [80, 250];
    let look = move || {
        let h = HWND(hwnd as *mut _);
        wait_restored(h, std::time::Duration::from_millis(400));
        for (n, ms) in LOOKS_MS.into_iter().enumerate() {
            std::thread::sleep(std::time::Duration::from_millis(ms));
            let over = normal_window_over(hwnd);
            let what = lift(super::foreground_among(&[hwnd]) == hwnd, over.is_some(), n);
            if what == Lift::Leave {
                continue;
            }
            log::warn!("dock: a window brought forward ({}) has the keyboard but stands under another ({}): {what:?}", class_of(h), over.map(class_of).unwrap_or_default());
            unsafe {
                match what {
                    Lift::Raise => {
                        let _ = SetWindowPos(h, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_ASYNCWINDOWPOS);
                    }
                    _ => windows::Win32::UI::WindowsAndMessaging::SwitchToThisWindow(h, true),
                }
            }
        }
    };
    if let Err(e) = std::thread::Builder::new().name("dock-restored-on-top".into()).spawn(look) {
        log::debug!("dock: cannot look after the window brought forward: {e}");
    }
}

/// The nearest ordinary window of another program that stands above `hwnd`: seen, with a size, not always on top (those belong above),
/// not a tool window, and not one of `hwnd`'s own dialogs.
fn normal_window_over(hwnd: isize) -> Option<HWND> {
    use windows::Win32::UI::WindowsAndMessaging::{
        GA_ROOTOWNER, GW_HWNDPREV, GWL_EXSTYLE, GetAncestor, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    };
    let own = std::process::id();
    let mut h = HWND(hwnd as *mut _);
    for _ in 0..2_000 {
        h = unsafe { GetWindow(h, GW_HWNDPREV) }.ok().filter(|w| !w.is_invalid())?;
        unsafe {
            if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() || GetAncestor(h, GA_ROOTOWNER).0 as isize == hwnd {
                continue;
            }
            let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
            if ex & (WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0 {
                continue;
            }
            let (mut pid, mut r) = (0u32, windows::Win32::Foundation::RECT::default());
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid == own || GetWindowRect(h, &mut r).is_err() || r.right - r.left < 8 || r.bottom - r.top < 8 {
                continue;
            }
            let mut cloaked = 0u32;
            use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
            let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, size_of::<u32>() as u32);
            if cloaked == 0 {
                return Some(h);
            }
        }
    }
    None
}

/// Waits until `h` is no longer minimised, at most `limit` (a window that hangs is left as it is).
fn wait_restored(h: HWND, limit: std::time::Duration) {
    let start = std::time::Instant::now();
    while unsafe { IsIconic(h) }.as_bool() && unsafe { IsWindow(Some(h)) }.as_bool() && start.elapsed() < limit {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Whether an owned Delphi form's `SC_MINIMIZE` sent to its `TApplication` owner ended up minimizing only the hidden owner
/// while leaving the form itself on screen (issue 5987, MobaXterm 23.2). `form_shown`: other Delphi programs hide the form with its
/// owner without making it iconic, and there nothing is left to do.
pub(crate) fn should_fallback_minimize(form_shown: bool, form_minimized: bool, owner_minimized: bool) -> bool {
    form_shown && !form_minimized && owner_minimized
}

/// Whether a window with this style can be minimized: one with a title bar and no minimize button cannot, as Windows' own taskbar has
/// it too. Such a window is often owned by a hidden one, and then Windows shrinks it to its title bar and leaves that on the
/// desktop (the Bluetooth file transfer wizard). A window without a title bar draws its own buttons, so its style says nothing.
fn can_minimize(style: u32) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{WS_CAPTION, WS_MINIMIZEBOX};
    style & WS_CAPTION.0 != WS_CAPTION.0 || style & WS_MINIMIZEBOX.0 != 0
}

/// Minimises a task window, without waiting for it. One that has no minimize button stays as it is ([`can_minimize`]).
pub fn minimize(hwnd: isize) {
    let h = HWND(hwnd as *mut _);
    if !unsafe { IsWindow(Some(h)).as_bool() } {
        return;
    }
    if let Some(app) = delphi_app_window(h) {
        let app_id = app.0 as isize;
        unsafe {
            let _ = PostMessageW(Some(app), WM_SYSCOMMAND, WPARAM(SC_MINIMIZE as usize), LPARAM(0));
        }
        if app != h {
            // Issue 5987: if only the hidden TApplication owner minimized (as MobaXterm 23.2 does), restore the owner and
            // minimize the form directly, off the Dock thread so clicking stays non-blocking.
            std::thread::spawn(move || {
                let form = HWND(hwnd as *mut _);
                let owner = HWND(app_id as *mut _);
                let start = std::time::Instant::now();
                let limit = std::time::Duration::from_millis(250);
                while start.elapsed() < limit {
                    if !unsafe { IsWindow(Some(form)).as_bool() } || unsafe { IsIconic(form).as_bool() } {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                if !unsafe { IsWindow(Some(form)).as_bool() } || !unsafe { IsWindow(Some(owner)).as_bool() } {
                    return;
                }
                let form_shown = unsafe { IsWindowVisible(form).as_bool() };
                let form_min = unsafe { IsIconic(form).as_bool() };
                let owner_min = unsafe { IsIconic(owner).as_bool() };
                if should_fallback_minimize(form_shown, form_min, owner_min) {
                    unsafe {
                        let _ = PostMessageW(Some(owner), WM_SYSCOMMAND, WPARAM(SC_RESTORE as usize), LPARAM(0));
                    }
                    // Wait until the owner is no longer iconic before minimizing the form, because
                    // ShowWindowAsync can run ahead of the posted SC_RESTORE and bring the form back up.
                    wait_restored(owner, limit);
                    if unsafe { IsWindow(Some(form)).as_bool() } {
                        unsafe {
                            let _ = ShowWindowAsync(form, SW_MINIMIZE);
                        }
                    }
                }
            });
        }
        return;
    }
    // SAFETY: a plain read of the window's style.
    if !can_minimize(unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(h, windows::Win32::UI::WindowsAndMessaging::GWL_STYLE) } as u32) {
        return;
    }
    // A window of a program that runs as administrator refuses this from us (error 5) and stayed in front without a word (issue 8507).
    // The command its own title bar button sends is the second way.
    if !unsafe { ShowWindowAsync(h, SW_MINIMIZE).as_bool() } {
        let refused = windows::core::Error::from_thread();
        if let Err(e) = unsafe { PostMessageW(Some(h), WM_SYSCOMMAND, WPARAM(SC_MINIMIZE as usize), LPARAM(0)) } {
            log::warn!("dock: a window cannot be minimized: {refused}; as a command: {e}");
        }
    }
}

/// What a click on an app does, once decided by [`super::model::click_action`]. `launch` is the app's way to start (needed for
/// [`ClickAction::Start`]; an app that cannot be started again just does nothing).
pub fn perform(action: ClickAction, launch: Option<&Launch>) -> anyhow::Result<()> {
    match action {
        ClickAction::Start => match launch {
            Some(l) => {
                // QQ and Weixin keep their signed-in main window hidden in the tray after the user closes it. Starting the program
                // again shows a sign-in screen, so bring the existing hidden window back first when no tray host callback handled it.
                if let Some(exe) = resolve_tray_chat_program(l)
                    && let Some(hwnd) = crate::tasklist::hidden_main_window_for_program(&exe)
                {
                    restore_hidden_main_window(hwnd);
                } else {
                    start(l)?;
                }
                Ok(())
            }
            None => Ok(()),
        },
        ClickAction::Raise(h) => {
            activate(h);
            Ok(())
        }
        ClickAction::Minimize(h) => {
            minimize(h);
            Ok(())
        }
    }
}

/// Whether the executable is one of the tray-resident chat clients (QQ / Weixin / WeChat) that hide their signed-in main window
/// to the tray on close and open a new login screen if launched a second time.
pub fn is_tray_chat_program(path: &std::path::Path) -> bool {
    path.file_name().is_some_and(|name| {
        let name = name.to_string_lossy();
        name.eq_ignore_ascii_case("qq.exe") || name.eq_ignore_ascii_case("weixin.exe") || name.eq_ignore_ascii_case("wechat.exe")
    })
}

/// Resolves the target executable of a Dock launch entry when it points to a tray-resident chat client (supporting both direct
/// `.exe` pins and `.lnk` shortcuts).
pub fn resolve_tray_chat_program(launch: &Launch) -> Option<std::path::PathBuf> {
    match launch {
        Launch::Exe { path, .. } => is_tray_chat_program(path).then(|| path.clone()),
        Launch::Link(lnk) => {
            crate::shell::ensure_com();
            let info = super::pins::read_link(lnk)?;
            is_tray_chat_program(&info.target).then_some(info.target)
        }
        Launch::Packaged(_) => None,
    }
}

/// Shows a hidden main window again and gives it the foreground. `SW_SHOW` keeps a maximized window maximized; `SW_RESTORE` is only
/// for a hidden window that is also minimized.
pub fn restore_hidden_main_window(hwnd: isize) {
    use windows::Win32::UI::WindowsAndMessaging::{BringWindowToTop, SW_SHOW, ShowWindow};
    let_it_come_forward();
    let h = HWND(hwnd as *mut _);
    if !unsafe { IsWindow(Some(h)).as_bool() } {
        return;
    }
    let minimized = unsafe { IsIconic(h).as_bool() };
    unsafe {
        let _ = ShowWindow(h, if minimized { SW_RESTORE } else { SW_SHOW });
    }
    if minimized {
        wait_restored(h, std::time::Duration::from_millis(400));
    }
    crate::window::bring_to_front(hwnd);
    unsafe {
        let _ = BringWindowToTop(h);
    }
}

/// What the app is called for a tooltip: the packaged app's display name, a program's file description (what Explorer's taskbar
/// shows), else the file's name. `None` when nothing can be read.
pub fn friendly_name(icon: &IconSource) -> Option<String> {
    match icon {
        IconSource::Packaged(id) => super::pins::packaged_name(id),
        IconSource::File(p) | IconSource::Resource { file: p, .. } => file_description(p).or_else(|| p.file_stem().map(|s| s.to_string_lossy().into_owned())),
        IconSource::Shell(_) | IconSource::Window(_) => None,
    }
}

/// `System.FileDescription` of a program (what Explorer's taskbar calls a classic program), `None` when it has none. Shell thread (see
/// [`crate::sta::call`]): [`known_names`] is the way to ask from anywhere else.
fn file_description(p: &std::path::Path) -> Option<String> {
    use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
    use windows::Win32::UI::Shell::PropertiesSystem::{GPS_DEFAULT, IPropertyStore, SHGetPropertyStoreFromParsingName};
    crate::shell::ensure_com();
    let w = crate::wide::wide(p);
    unsafe {
        SHGetPropertyStoreFromParsingName::<_, _, IPropertyStore>(windows::core::PCWSTR(w.as_ptr()), None, GPS_DEFAULT)
            .ok()
            .and_then(|store| {
                // System.FileDescription
                let key = windows::Win32::Foundation::PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0x0cef7d53_fa64_11d1_a203_0000f81fedee), pid: 3 };
                let v = store.GetValue(&key).ok()?;
                let s = PropVariantToStringAlloc(&v).ok()?;
                let out = s.to_string().ok();
                windows::Win32::System::Com::CoTaskMemFree(Some(s.0 as *const _));
                out
            })
            .filter(|s| !s.trim().is_empty())
    }
}

/// What the shell can say about an app's name, the two sources the app menu prefers over the bare file name (see
/// [`super::appmenu::menu_name`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnownNames {
    /// The name "All apps" (and so the Start panel) shows for a packaged app.
    pub display: Option<String>,
    /// The program file's description.
    pub description: Option<String>,
}

/// Asks the shell thread for the names of an app: the display name of a packaged app (`packaged`, its AppUserModelID) and the
/// description of a classic program (`exe`). Read-only; blocks up to a few seconds: a worker thread only.
pub fn known_names(packaged: Option<&str>, exe: Option<&std::path::Path>) -> KnownNames {
    let (packaged, exe) = (packaged.map(str::to_string), exe.map(std::path::Path::to_path_buf));
    crate::sta::call(std::time::Duration::from_secs(5), move || KnownNames {
        display: packaged.as_deref().and_then(super::pins::packaged_name),
        description: exe.as_deref().and_then(file_description),
    })
    .unwrap_or_default()
}

/// Of a jump-list identity's AppUserModelID (`model::jump_identity`), the part that is asked for a display name: only a packaged app's
/// id is (a classic program's explicit id is no package family). The `packaged` argument of [`known_names`].
pub fn packaged_id(aumid: Option<&str>) -> Option<&str> {
    aumid.filter(|a| super::model::looks_packaged(a))
}

#[cfg(test)]
mod name_tests {
    use super::packaged_id;

    #[test]
    fn only_a_packaged_apps_id_is_asked_for_a_display_name() {
        assert_eq!(packaged_id(Some("Microsoft.Paint_8wekyb3d8bbwe!App")), Some("Microsoft.Paint_8wekyb3d8bbwe!App"));
        assert_eq!(packaged_id(Some("Microsoft.VisualStudioCode")), None);
        assert_eq!(packaged_id(None), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn clicking_a_disabled_window_focuses_its_visible_dialog_even_if_it_never_had_focus() {
        use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, SW_HIDE, SW_SHOWNOACTIVATE, ShowWindow, WS_EX_NOACTIVATE, WS_POPUP};
        use windows::core::w;

        struct Pair(HWND);
        impl Drop for Pair {
            fn drop(&mut self) {
                // SAFETY: destroying the owner on this thread also destroys its popup.
                unsafe { let _ = DestroyWindow(self.0); }
            }
        }

        // SAFETY: both windows belong to this test. Neither takes the keyboard.
        unsafe {
            let make = |style, owner| CreateWindowExW(style, w!("STATIC"), w!(""), WS_POPUP, -3000, -3000, 16, 16, owner, None, None, None).unwrap();
            for (style, takes_focus) in [(Default::default(), true), (WS_EX_NOACTIVATE, false)] {
                let owner = Pair(make(Default::default(), None));
                let popup = make(style, Some(owner.0));
                let _ = ShowWindow(popup, SW_SHOWNOACTIVATE);
                assert_eq!(focus_target(owner.0), owner.0, "the main window still takes input");
                let _ = EnableWindow(owner.0, false);
                assert_eq!(focus_target(owner.0), if takes_focus { popup } else { owner.0 });
                let _ = ShowWindow(popup, SW_HIDE);
                assert_eq!(focus_target(owner.0), owner.0, "a hidden popup stays hidden");
            }
        }
    }

    #[test]
    fn a_restored_window_under_another_is_raised_and_then_switched_to() {
        assert_eq!(lift(true, false, 0), Lift::Leave, "on top");
        assert_eq!(lift(false, true, 0), Lift::Leave, "the user went to another window meanwhile");
        assert_eq!((lift(true, true, 0), lift(true, true, 1)), (Lift::Raise, Lift::AltTab));
    }

    /// Two real windows of another program (the Character Map, twice): the one with the keyboard is put under the other, as in issue
    /// 3446, and comes up again. `cargo test -p rf-win --lib -- --ignored a_covered_window_with_the_keyboard --nocapture`
    #[test]
    #[ignore = "opens two windows"]
    fn a_covered_window_with_the_keyboard_comes_up() {
        use windows::Win32::UI::WindowsAndMessaging::{HWND_BOTTOM, SWP_NOACTIVATE};
        // (ended whatever the test finds)
        struct App(std::process::Child);
        impl Drop for App {
            fn drop(&mut self) {
                let _ = self.0.kill();
            }
        }
        let null = std::process::Stdio::null;
        let apps: Vec<App> = (0..2).map(|_| App(std::process::Command::new("charmap.exe").stdout(null()).stderr(null()).spawn().unwrap())).collect();
        let find_now = |pid: u32| {
            let mut h = unsafe { windows::Win32::UI::WindowsAndMessaging::GetTopWindow(None) }.ok();
            while let Some(w) = h {
                let mut p = 0;
                unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(w, Some(&mut p)) };
                if p == pid && unsafe { IsWindowVisible(w) }.as_bool() {
                    return Some(w);
                }
                h = unsafe { GetWindow(w, windows::Win32::UI::WindowsAndMessaging::GW_HWNDNEXT) }.ok();
            }
            None
        };
        let find = |pid: u32| {
            for _ in 0..80 {
                if let Some(w) = find_now(pid) {
                    return w;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            panic!("no window");
        };
        let ms = |n| std::thread::sleep(std::time::Duration::from_millis(n));
        let (a, b) = (find(apps[0].0.id()), find(apps[1].0.id()));
        activate(a.0 as isize);
        ms(300);
        activate(b.0 as isize);
        ms(300);
        let front = super::super::foreground_among(&[b.0 as isize]) == b.0 as isize;
        let before = normal_window_over(b.0 as isize);
        unsafe { SetWindowPos(b, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) }.unwrap();
        ms(100);
        let covered = normal_window_over(b.0 as isize);
        see_it_on_top(b.0 as isize);
        ms(600);
        let after = normal_window_over(b.0 as isize);
        println!("front {front}, over it before {before:?}, put down {covered:?}, after {after:?}");
        assert!(front && before.is_none() && covered.is_some() && after.is_none());
    }

    #[test]
    fn every_way_the_dock_starts_something_lets_it_come_to_the_front() {
        let src = include_str!("launch.rs");
        for head in ["pub fn start(", "pub fn open_files(", "pub fn start_packaged_with("] {
            let body = src.split(head).nth(1).and_then(|rest| rest.split("\n}").next()).expect("the function is there");
            assert!(body.contains("let_it_come_forward();"), "{head} starts a program without the right to the foreground");
        }
    }

    #[test]
    fn nothing_to_start_is_not_an_error() {
        assert!(perform(ClickAction::Start, None).is_ok());
    }

    #[test]
    fn only_qq_and_weixin_use_the_tray_chat_restore_path() {
        assert!(is_tray_chat_program(std::path::Path::new(r"C:\Program Files\Tencent\QQNT\QQ.exe")));
        assert!(is_tray_chat_program(std::path::Path::new(r"C:\Program Files\Tencent\Weixin\Weixin.exe")));
        assert!(is_tray_chat_program(std::path::Path::new(r"C:\Program Files\Tencent\WeChat\WeChat.exe")));
        assert!(!is_tray_chat_program(std::path::Path::new(r"C:\Program Files\Google\Chrome\Application\chrome.exe")));
        assert!(!is_tray_chat_program(std::path::Path::new(r"C:\Program Files\Tencent\QQNT\QQEX.exe")));
        assert_eq!(
            resolve_tray_chat_program(&Launch::Exe { path: PathBuf::from(r"C:\Program Files\Tencent\QQNT\QQ.exe"), args: String::new() }),
            Some(PathBuf::from(r"C:\Program Files\Tencent\QQNT\QQ.exe"))
        );
        assert_eq!(resolve_tray_chat_program(&Launch::Packaged("Example.App".into())), None);
    }

    #[test]
    fn a_minimised_window_whose_restore_was_refused_is_switched_to_the_alt_tab_way() {
        assert_eq!(way(true, false), Way::AltTab, "a program that runs as administrator refuses our restore");
        assert_eq!(way(true, true), Way::Front, "the restore was taken: the usual calls follow");
        assert_eq!(way(false, false), Way::Front, "not minimised: nothing was asked, nothing was refused");
        assert_eq!(way(false, true), Way::Front);
    }

    #[test]
    fn a_window_without_a_minimize_button_is_not_minimized() {
        const CAPTION: u32 = 0x00C0_0000;
        const BOX: u32 = 0x0002_0000;
        const POPUP: u32 = 0x8000_0000;
        assert!(can_minimize(CAPTION | BOX) && can_minimize(POPUP) && can_minimize(0));
        assert!(can_minimize(0x0080_0000), "a border alone is no title bar");
        assert!(!can_minimize(CAPTION) && !can_minimize(CAPTION | POPUP | 0x0008_0000), "the Bluetooth file transfer wizard");
    }

    #[test]
    fn a_window_that_is_gone_is_left_alone() {
        // 0 and a stale number are not windows: neither call may touch anything or panic
        activate(0);
        minimize(0);
        assert!(perform(ClickAction::Raise(0), None).is_ok());
        assert!(perform(ClickAction::Minimize(0), None).is_ok());
    }

    /// The restore's animation is left out with no Explorer, and on Windows 10 in every mode; on Windows 11 beside Explorer it stays.
    #[test]
    fn a_restore_goes_without_animation_as_the_shell_and_on_windows_10() {
        assert!(restore_without_animation(true, true));
        assert!(restore_without_animation(true, false));
        assert!(restore_without_animation(false, false), "Windows 10 beside Explorer: the Dock stands in for the taskbar");
        assert!(!restore_without_animation(false, true), "Windows 11 beside Explorer: the animation works");
    }

    /// Read-only: names come from the file's version information and the shell.
    #[test]
    fn names_of_programs_and_apps() {
        let n = friendly_name(&IconSource::File(PathBuf::from(r"C:\Windows\explorer.exe"))).unwrap();
        assert!(!n.is_empty());
        eprintln!("explorer.exe is called {n:?}");
        assert_eq!(friendly_name(&IconSource::Window(5)), None);
        assert_eq!(friendly_name(&IconSource::Shell("shell:RecycleBinFolder".into())), None);
    }

    #[test]
    fn delphi_tapplication_and_owned_forms_restore_through_syscommand() {
        assert_eq!(plan_restore(10, "TApplication", None, true), (RestorePlan::SysCommand(10), true));
        assert_eq!(plan_restore(10, "tapplication", None, false), (RestorePlan::SysCommand(10), false));
        // Main form owned by a minimized TApplication: restore the TApplication owner via SC_RESTORE.
        assert_eq!(plan_restore(20, "TMainForm", Some((10, "TApplication", true)), false), (RestorePlan::SysCommand(10), true));
        // Issue 5987: the form is minimized and the owner is not: the form is restored.
        assert_eq!(plan_restore(20, "TMainForm", Some((10, "TApplication", false)), true), (RestorePlan::ShowWindow(20), true));
        assert_eq!(plan_restore(20, "TMainForm", Some((10, "TApplication", true)), true), (RestorePlan::SysCommand(10), true));
        assert_eq!(plan_restore(20, "TMainForm", Some((10, "TApplication", false)), false), (RestorePlan::SysCommand(10), false));
        // Ordinary Win32 windows keep ShowWindowAsync on themselves.
        assert_eq!(plan_restore(30, "Notepad", None, true), (RestorePlan::ShowWindow(30), true));
        assert_eq!(plan_restore(40, "Dialog", Some((30, "Notepad", true)), false), (RestorePlan::ShowWindow(40), false));
    }

    #[test]
    fn delphi_minimize_falls_back_only_when_owner_minimized_without_the_form() {
        assert!(should_fallback_minimize(true, false, true));
        assert!(!should_fallback_minimize(true, true, true));
        assert!(!should_fallback_minimize(true, true, false));
        assert!(!should_fallback_minimize(true, false, false));
        assert!(!should_fallback_minimize(false, false, true), "hidden with its owner: it is minimized already");
    }
}

#[cfg(test)]
mod open_files_tests {
    use super::{after, quote_all};
    use std::path::PathBuf;

    #[test]
    fn dropped_files_follow_the_programs_own_arguments_each_in_quotes() {
        let files = [PathBuf::from(r"C:\My Files\a.txt"), PathBuf::from(r"D:\")];
        assert_eq!(quote_all(&files), r#""C:\My Files\a.txt" "D:\\""#, "a root's backslash is doubled before the quote");
        assert_eq!(after("--profile work", &quote_all(&files[..1])), r#"--profile work "C:\My Files\a.txt""#);
        assert_eq!(after("  ", r#""x""#), r#""x""#);
    }
}

#[cfg(test)]
mod program_window_tests {
    use super::wait_for_program_window;
    use std::cell::Cell;

    #[test]
    fn a_window_that_appears_after_launch_can_be_activated() {
        let waits = Cell::new(0);
        let hwnd = wait_for_program_window(1, || 1, || (waits.get() == 2).then_some(2), || waits.set(waits.get() + 1));
        assert_eq!(hwnd, Some(2));
        assert_eq!(waits.get(), 2);
    }

    #[test]
    fn an_already_open_window_can_be_activated_but_one_in_front_is_left_alone() {
        assert_eq!(wait_for_program_window(1, || 1, || Some(2), || panic!("no wait")), Some(2));
        assert_eq!(wait_for_program_window(1, || 1, || Some(1), || panic!("no wait")), None);
    }

    #[test]
    fn changing_foreground_cancels_the_request_and_a_missing_window_times_out() {
        let front = Cell::new(1);
        assert_eq!(wait_for_program_window(1, || front.get(), || None, || front.set(3)), None);
        let waits = Cell::new(0);
        assert_eq!(wait_for_program_window(1, || 1, || None, || waits.set(waits.get() + 1)), None);
        assert_eq!(waits.get(), 20);
    }
}
