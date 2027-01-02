//! Settings › Advanced › "rustyfiles as the Windows shell" (experimental): the per-user Winlogon `Shell` value, which Windows reads at
//! sign-in instead of starting Explorer. It names `rustyfiles-shellguard.exe`, the watchdog that starts rustyfiles' shell and gives the
//! user Explorer back when it cannot (a crash loop, Safe Mode, Shift held at sign-in: see rf-shellguard's `machine`).
//!
//! Only `HKCU\Software\Microsoft\Windows NT\CurrentVersion\Winlogon\Shell` is written or deleted: one value of the user's own, no
//! administrator rights, nothing machine-wide. It takes effect at the next sign-in; switching it off and signing out again brings
//! Explorer back. A running Explorer is never closed from here (on this PC, closing Explorer could hang its process: notes of
//! 2026-11-12).

use std::path::{Path, PathBuf};

const WINLOGON: &str = r"Software\Microsoft\Windows NT\CurrentVersion\Winlogon";

/// The guard's file name, next to rustyfiles.exe in an installed copy.
pub const GUARD_FILE: &str = "rustyfiles-shellguard.exe";

/// Path to Windows' `ShellAppRuntime.exe` (present on Windows 11 22H2+; absent on Windows 10),
/// matching `rf-shellguard`'s lookup.
pub fn shell_app_runtime_path_in(system_root: Option<&std::ffi::OsStr>) -> PathBuf {
    let root = system_root.filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join("System32").join("ShellAppRuntime.exe")
}

/// Whether `ShellAppRuntime.exe` exists on this Windows installation. Without it (such as on Windows 10), packaged UWP apps,
/// Windows Settings, and some native file dialogs cannot complete activation or RPC when `explorer.exe` is not running.
pub fn has_shell_app_runtime() -> bool {
    shell_app_runtime_path_in(std::env::var_os("SystemRoot").as_deref()).is_file()
}

/// The guard next to `exe` (rustyfiles.exe), when there is one: a build without it (a development build) cannot offer the switch.
/// Normalized through [`crate::package::stable_install_path`] so versioned installs (e.g. Scoop) register their `current` path.
pub fn guard_next_to(exe: &Path) -> Option<PathBuf> {
    let guard = exe.parent()?.join(GUARD_FILE);
    guard.is_file().then(|| crate::package::stable_install_path(&guard))
}

/// The value written for `guard`: its path in quotes (a path with spaces is one program to Winlogon then).
pub fn value_for(guard: &Path) -> String {
    format!("\"{}\"", guard.display())
}

/// Whether `value` (the `Shell` value as read) names `guard`, quoted or not, in any letter case, or resolves to the same file
/// through a directory junction/symlink (such as Scoop's `current` link).
pub fn names_guard(value: &str, guard: &Path) -> bool {
    let v = value.trim().trim_matches('"');
    if v.eq_ignore_ascii_case(&guard.display().to_string()) {
        return true;
    }
    same_file(Path::new(v), guard)
}

fn same_file(a: &Path, b: &Path) -> bool {
    let Ok(ra) = std::fs::canonicalize(a) else { return false };
    let Ok(rb) = std::fs::canonicalize(b) else { return false };
    ra == rb
}

/// Whether `cur` and `guard` live under the same versioned-package root whose active directory is a `current` junction/symlink
/// (e.g. `<root>\1.3.6-beta.1\current\rustyfiles-shellguard.exe` vs `<root>\current\current\rustyfiles-shellguard.exe`).
fn same_versioned_root(cur: &Path, guard: &Path) -> bool {
    for ancestor in guard.ancestors().skip(1) {
        if ancestor.file_name().is_some_and(|n| n.eq_ignore_ascii_case("current"))
            && let Some(root) = ancestor.parent()
            && std::fs::symlink_metadata(ancestor).is_ok_and(|m| m.file_type().is_symlink() || {
                use std::os::windows::fs::MetadataExt;
                m.file_attributes() & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
            })
            && cur.starts_with(root)
        {
            return true;
        }
    }
    false
}

/// Whether an existing `Winlogon\Shell` value should be rewritten to `guard`: only when it already names our guard, differs from
/// `value_for(guard)`, and either its target vanished, points to the same file via a versioned path, or sits in a sibling version
/// folder under the same `current`-linked package root.
pub fn should_heal(current_value: &str, guard: &Path) -> bool {
    if !is_ours(current_value) {
        return false;
    }
    let trimmed = current_value.trim().trim_matches('"');
    let want = guard.display().to_string();
    if trimmed.eq_ignore_ascii_case(&want) {
        return false;
    }
    let cur = Path::new(trimmed);
    !cur.is_file() || same_file(cur, guard) || same_versioned_root(cur, guard)
}

/// Re-points a stale or version-pinned `Winlogon\Shell` entry to `guard` (analogous to `default_fm::heal`). Returns `true` when
/// the registry value was updated.
pub fn heal(guard: &Path) -> bool {
    let Some(cur) = current() else { return false };
    if !should_heal(&cur, guard) {
        return false;
    }
    set(guard, true).is_ok()
}

/// The user's `Shell` value now, when there is one.
pub fn current() -> Option<String> {
    windows_registry::CURRENT_USER.open(WINLOGON).ok()?.get_string("Shell").ok().filter(|v| !v.trim().is_empty())
}

/// Whether the switch is on: the user's `Shell` value names this guard.
pub fn is_on(guard: &Path) -> bool {
    current().is_some_and(|v| names_guard(&v, guard))
}

/// Turns it on (from the next sign-in) or off (Explorer at the next sign-in). Off deletes the value only when it names a guard of
/// ours: a shell the user set up some other way is left alone.
pub fn set(guard: &Path, on: bool) -> windows::core::Result<()> {
    let key = windows_registry::CURRENT_USER.create(WINLOGON)?;
    if on {
        key.set_string("Shell", value_for(guard))
    } else {
        match key.get_string("Shell") {
            Ok(v) if v.to_ascii_lowercase().contains(&GUARD_FILE.to_ascii_lowercase()) => key.remove_value("Shell"),
            _ => Ok(()),
        }
    }
}

/// Whether a `Shell` value (as read) is one of ours: it names the guard, wherever that copy was installed. Pure.
pub fn is_ours(value: &str) -> bool {
    value.to_ascii_lowercase().contains(&GUARD_FILE.to_ascii_lowercase())
}

/// Whether Explorer is this session's shell right now: the shell's window is a visible window of an explorer.exe process.
pub fn explorer_is_shell() -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId, IsWindowVisible};
    // SAFETY: plain queries; the process handle is closed here.
    unsafe {
        let hwnd = GetShellWindow();
        if hwnd.0.is_null() || !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let named = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(process);
        named && Path::new(&String::from_utf16_lossy(&buf[..len as usize])).file_name().is_some_and(|n| n.eq_ignore_ascii_case("explorer.exe"))
    }
}

/// The start at sign-in waits here until Explorer has its desktop, `longest` at most; how long it waited, `None` when it had no reason
/// to. WHY: the sign-in task starts the app beside Explorer, before Explorer has made its desktop and its taskbar. On a user's
/// Windows 10 Explorer then never made them: no Win+R, and none of the start-up programs, which Windows starts from there. With the
/// task off all of it came (2027-01-01). What of ours held Explorer up is not known, so nothing of ours runs before it is ready.
/// Not where rustyfiles is the shell: there is no Explorer to wait for.
pub fn wait_for_explorers_desktop(longest: std::time::Duration) -> Option<std::time::Duration> {
    // (the value too: the task can start the app before Winlogon has started the guard)
    let ours = std::env::var_os(crate::shellhost::ready::VAR).is_some() || current().is_some_and(|v| is_ours(&v)) || guard_running();
    wait_until(ours, longest, std::time::Duration::from_millis(50), explorer_is_shell)
}

fn wait_until(ours: bool, longest: std::time::Duration, step: std::time::Duration, ready: impl Fn() -> bool) -> Option<std::time::Duration> {
    if ours || ready() {
        return None;
    }
    let began = std::time::Instant::now();
    while began.elapsed() < longest {
        std::thread::sleep(step);
        if ready() {
            break;
        }
    }
    Some(began.elapsed())
}

/// The event a guard watching this session's shell keeps open for its whole life (its escape chord's, see rf-shellguard's `main`).
pub const GUARD_EVENT: &str = "Local\\rustyfiles-shellguard-escape";

/// Whether a guard may be watching this session's shell: its event can be opened, or any `rustyfiles-shellguard.exe` runs in this
/// session. The process counts too because a guard Winlogon has just started makes its event only after it has started the app in
/// the background (the sign-in of 2026-12-11: that app saw no event, started a second guard, the two shell hosts met, and the first
/// guard fell back to Explorer with the Shell value deleted). After an update none runs at all: Velopack ends them all.
pub fn guard_running() -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows::Win32::System::Threading::{GetCurrentProcessId, OpenEventW, SYNCHRONIZATION_SYNCHRONIZE};
    let name: Vec<u16> = GUARD_EVENT.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `name` is NUL-terminated; every handle opened is closed here.
    unsafe {
        if let Ok(h) = OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, windows::core::PCWSTR(name.as_ptr())) {
            let _ = CloseHandle(h);
            return true;
        }
        let mut mine = 0u32;
        let _ = ProcessIdToSessionId(GetCurrentProcessId(), &mut mine);
        // a list that cannot be read counts as "a guard runs": starting a second one is the harm to avoid
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return true };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = false;
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more {
            let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            if String::from_utf16_lossy(&e.szExeFile[..n]).eq_ignore_ascii_case(GUARD_FILE) {
                let mut session = u32::MAX;
                if ProcessIdToSessionId(e.th32ProcessID, &mut session).is_err() || session == mine {
                    found = true;
                    break;
                }
            }
            more = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        found
    }
}

/// Lets this process, and every program it starts, take Ctrl+C again. A process started in a process group of its own (the Dock's,
/// started by the main app; the guard, when [`start_guard`] starts it again) has Ctrl+C turned off, and what it starts inherits
/// that: `ping -t` in a cmd opened from there could not be stopped (issue 3318; PowerShell and Windows Terminal turn it back on for
/// themselves, cmd does not).
pub fn allow_ctrl_c() {
    use windows::Win32::System::Console::SetConsoleCtrlHandler;
    // SAFETY: no handler is added; this only clears the process's "ignore Ctrl+C" mark.
    unsafe {
        let _ = SetConsoleCtrlHandler(None, false);
    }
}

/// Starts `guard` as this session's shell, the way Winlogon starts it at sign-in: its own process, no console, its working folder
/// the user's profile (one inside the install folder would keep the next update from replacing it), and without the shell host's
/// ready event in its environment (the guard makes its own).
pub fn start_guard(guard: &Path) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    let mut cmd = std::process::Command::new(guard);
    if let Some(home) = std::env::var_os("USERPROFILE").filter(|h| !h.is_empty()) {
        cmd.current_dir(home);
    }
    cmd.env_remove(crate::shellhost::ready::VAR)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .map(|_| ())
}

/// At uninstall: Windows gets Explorer back. Returns whether the switch was on.
///
/// WHY (issue 1086: "Uninstall leaves HKCU\...\Winlogon\Shell pointing to deleted rustyfiles-shellguard.exe"). The uninstall took
/// every other change in Windows back but not this one, so the next sign-in tried to start a file that was gone and the user had
/// no desktop and no taskbar until the value was deleted by hand. The value goes first, which is what the next sign-in reads. And
/// when rustyfiles is the shell of THIS session, Explorer is started so that the session is not left with no shell either: with
/// the value gone and no shell running, a started explorer.exe becomes the shell. When Explorer is the shell already (the switch
/// was only set for the next sign-in) nothing is started: a second explorer.exe would just open a folder window.
/// NOT tried on a session whose shell is rustyfiles (the real shell is never switched on this PC).
pub fn undo_for_uninstall() -> bool {
    if !current().is_some_and(|v| is_ours(&v)) {
        return false;
    }
    if let Err(e) = set(Path::new(""), false) {
        log::warn!("uninstall: the Winlogon Shell value could not be removed: {e}");
    }
    if !explorer_is_shell() {
        let root = std::env::var_os("SystemRoot").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        if let Err(e) = std::process::Command::new(root.join("explorer.exe")).spawn() {
            log::warn!("uninstall: Explorer could not be started: {e}");
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sign_in_start_waits_for_explorers_desktop_and_not_for_ever() {
        use std::cell::Cell;
        use std::time::Duration;
        let ms = Duration::from_millis;
        assert_eq!(wait_until(true, ms(1000), ms(1), || false), None, "rustyfiles is the shell: nothing to wait for");
        assert_eq!(wait_until(false, ms(1000), ms(1), || true), None, "the desktop is there");
        let asked = Cell::new(0);
        let waited = wait_until(false, Duration::from_secs(60), ms(1), || {
            asked.set(asked.get() + 1);
            asked.get() == 4
        });
        assert!(waited.is_some());
        assert_eq!(asked.get(), 4, "goes on as soon as the desktop comes");
        assert!(wait_until(false, ms(5), ms(1), || false).is_some_and(|w| w >= ms(5)), "no desktop: the start goes on all the same");
    }

    #[test]
    fn a_shell_value_is_ours_when_it_names_the_guard_wherever_it_was_installed() {
        assert!(is_ours(r#""C:\Users\Me\AppData\Local\rustyfiles\current\rustyfiles-shellguard.exe""#));
        assert!(is_ours(r"D:\Apps\RUSTYFILES-SHELLGUARD.EXE"));
        assert!(!is_ours("explorer.exe"));
        assert!(!is_ours(r"C:\Program Files\OtherShell\shell.exe"));
    }

    /// (on a developer's or CI's ordinary session Explorer is the shell; where the tests run with no desktop there is no shell
    /// window at all and the answer is no)
    #[test]
    fn the_shell_question_answers_without_failing() {
        let _ = explorer_is_shell();
    }

    #[test]
    fn the_value_is_the_guard_in_quotes_and_is_recognised_either_way() {
        let g = Path::new(r"C:\Users\Me\AppData\Local\rustyfiles\current\rustyfiles-shellguard.exe");
        assert_eq!(value_for(g), r#""C:\Users\Me\AppData\Local\rustyfiles\current\rustyfiles-shellguard.exe""#);
        assert!(names_guard(&value_for(g), g));
        assert!(names_guard(r"c:\users\me\appdata\local\rustyfiles\current\RUSTYFILES-SHELLGUARD.EXE", g));
        assert!(!names_guard("explorer.exe", g));
    }

    #[test]
    fn shell_app_runtime_path_falls_back_to_c_windows() {
        use std::ffi::OsStr;
        assert_eq!(shell_app_runtime_path_in(None), Path::new(r"C:\Windows\System32\ShellAppRuntime.exe"));
        assert_eq!(shell_app_runtime_path_in(Some(OsStr::new(""))), Path::new(r"C:\Windows\System32\ShellAppRuntime.exe"));
        assert_eq!(shell_app_runtime_path_in(Some(OsStr::new(r"D:\Win"))), Path::new(r"D:\Win\System32\ShellAppRuntime.exe"));
    }

    #[test]
    fn should_heal_rewrites_missing_or_sibling_versioned_guard_but_leaves_other_shells_alone() {
        let root = std::env::temp_dir().join(format!("rf-shell-heal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let v1 = root.join("1.3.6-beta.1").join("current");
        let v3 = root.join("1.3.6-beta.3").join("current");
        let other = root.join("other-install");
        std::fs::create_dir_all(&v1).unwrap();
        std::fs::create_dir_all(&v3).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let g_v1 = v1.join(GUARD_FILE);
        let g_v3 = v3.join(GUARD_FILE);
        let g_other = other.join(GUARD_FILE);
        std::fs::write(&g_v1, b"v1").unwrap();
        std::fs::write(&g_v3, b"v3").unwrap();
        std::fs::write(&g_other, b"other").unwrap();

        // Create a Windows directory junction `root\current -> root\1.3.6-beta.3` (no admin needed, same as Scoop).
        let junction = root.join("current");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(root.join("1.3.6-beta.3"))
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J failed");

        let g_current = junction.join("current").join(GUARD_FILE);
        // Stable install path rewrites the active versioned path to `current`, but not an older version.
        assert_eq!(crate::package::stable_install_path(&g_v3), g_current);
        assert_eq!(crate::package::stable_install_path(&g_v1), g_v1);
        // `names_guard` recognizes the `current` junction and the active versioned path as the same guard.
        assert!(names_guard(&value_for(&g_current), &g_v3));
        assert!(names_guard(&value_for(&g_v3), &g_current));
        // `should_heal` updates: (1) active versioned path -> `current`, (2) sibling older version -> `current`, (3) missing guard -> `current`.
        assert!(should_heal(&value_for(&g_v3), &g_current));
        assert!(should_heal(&value_for(&g_v1), &g_current));
        assert!(should_heal(r#""Z:\gone\rustyfiles-shellguard.exe""#, &g_current));
        // `should_heal` does NOT touch: already exact, explorer.exe, or an unrelated existing install.
        assert!(!should_heal(&value_for(&g_current), &g_current));
        assert!(!should_heal("explorer.exe", &g_current));
        assert!(!should_heal(&value_for(&g_other), &g_v3));

        let _ = std::fs::remove_dir_all(&root);
    }
}
