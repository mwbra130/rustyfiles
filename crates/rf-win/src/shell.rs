//! Shell actions (open, properties). Each call initializes COM on the calling thread,
//! so run them on a worker thread — shell extensions can block for seconds.

use std::path::Path;

use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx};
use windows::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_HMONITOR, SEE_MASK_INVOKEIDLIST, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, SHELLEXECUTEINFOW_0, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::PCWSTR;

use crate::wide::wide;

/// The monitor under the pointer, as `ShellExecuteExW` wants it (`SEE_MASK_HMONITOR` and the handle): a program started from
/// rustyfiles opens where the user clicked. Without it a window that takes Windows' default place comes up on the primary monitor,
/// over a full-screen window there, and the Dock shows itself over it for as long as that window is in front (issue 3216).
/// `(0, default)` when the pointer cannot be read: the shell then chooses as before.
pub fn launch_monitor() -> (u32, SHELLEXECUTEINFOW_0) {
    use windows::Win32::Foundation::{HANDLE, POINT};
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut pt = POINT::default();
    // SAFETY: plain queries
    let mon = unsafe {
        if GetCursorPos(&mut pt).is_err() {
            return (0, SHELLEXECUTEINFOW_0::default());
        }
        MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST)
    };
    if mon.is_invalid() {
        return (0, SHELLEXECUTEINFOW_0::default());
    }
    (SEE_MASK_HMONITOR, SHELLEXECUTEINFOW_0 { hMonitor: HANDLE(mon.0) })
}

/// Initializes an STA on the current thread (idempotent; errors ignored when already initialized).
pub fn ensure_com() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
    }
}

thread_local! {
    static UI_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Marks the calling thread as the interface's (the GPUI thread of the app, DirectLook, the dock), first thing when the app runs.
pub fn mark_ui_thread() {
    UI_THREAD.with(|c| c.set(true));
}

/// Runs `f` on a thread of its own when called on the interface's thread, and waits for it; elsewhere runs it here.
///
/// WHY (a crash log on issue 674, 1.0.5: "RefCell already borrowed", the stack through `ShellExecuteExW`, `CFSFolder`,
/// `CallWindowProcW`): `ShellExecuteEx` can pump the calling thread's messages while it works. On the interface's thread that
/// delivered our own windows' messages while the app was busy handling the click that asked for the launch, and the second borrow
/// of the app panicked. A thread of its own has no windows to pump for; the interface's thread only waits, without pumping.
fn off_ui<R: Send>(f: impl FnOnce() -> R + Send) -> R {
    if !UI_THREAD.with(|c| c.get()) {
        return f();
    }
    std::thread::scope(|s| s.spawn(f).join()).unwrap_or_else(|e| std::panic::resume_unwind(e))
}

fn exec(path: &Path, verb: Option<&str>, args: Option<&str>) -> anyhow::Result<()> {
    off_ui(|| exec_here(path, verb, args))
}

fn exec_here(path: &Path, verb: Option<&str>, args: Option<&str>) -> anyhow::Result<()> {
    ensure_com();
    let file = wide(path);
    let verb_w = verb.map(wide);
    let args_w = args.map(wide);
    // An address (https://…, ms-windows-store://…) goes to its protocol handler, not to a shell item: it has no ID list to ask
    // for, and its "folder" (`Path::parent`) is no folder to run in (issue 2203: the links in Settings did nothing).
    let launch = rf_core::addrcmd::launch(path);
    let dir = launch.dir.map(wide);
    let (mon_mask, monitor) = launch_monitor();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: mon_mask | if launch.address { SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI } else { SEE_MASK_INVOKEIDLIST | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI },
        lpVerb: verb_w.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: args_w.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
        lpDirectory: dir.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        Anonymous: monitor,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info)? };
    Ok(())
}

/// Starts a program (an `.exe`, a script, a shortcut) with a command line of its own and a working directory: what "Open with" does
/// for a program the user named. No error box of the shell's: the caller says what went wrong.
pub fn run_program(program: &Path, args: &str, dir: Option<&Path>) -> anyhow::Result<()> {
    off_ui(|| run_program_here(program, args, dir))
}

fn run_program_here(program: &Path, args: &str, dir: Option<&Path>) -> anyhow::Result<()> {
    ensure_com();
    let (file, args_w, dir_w) = (wide(program), wide(args), dir.map(wide));
    let (mon_mask, monitor) = launch_monitor();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: mon_mask | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(args_w.as_ptr()),
        lpDirectory: dir_w.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        Anonymous: monitor,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info)? };
    Ok(())
}

/// Tells Windows that the user opened this file: it goes to Windows' recent items (Home, Start, the jump lists), as a file opened
/// from Explorer does. Windows keeps that list for what Explorer and the file dialogs open; a file opened by another program is in it
/// only when that program says so (issue 341). Nothing happens when the user switched the recent items off.
pub fn note_recent(path: &Path) {
    use windows::Win32::UI::Shell::{SHARD_PATHW, SHAddToRecentDocs};
    // An address (`ftp://user:password@host/...`) is never written to Windows' recent items: it can carry a password, and Windows
    // keeps the list in plain text (a private security report: a closed FTP tab's folder went there).
    if !records_recent(path) {
        return;
    }
    let file = wide(path);
    unsafe { SHAddToRecentDocs(SHARD_PATHW.0 as u32, Some(file.as_ptr().cast())) };
}

/// Whether `path` may go to Windows' recent items: a path on a disk or a share, not an address (anything with `://`).
pub fn records_recent(path: &Path) -> bool {
    !path.to_string_lossy().contains("://")
}

/// CLSID of Windows' shell Run dialog (`shell:::{2559a1f3-21d7-11d4-bdaf-00c04f60b9f0}`).
const RUN_DIALOG_CLSID: &str = "{2559a1f3-21d7-11d4-bdaf-00c04f60b9f0}";

/// Whether `raw` names Windows' shell Run dialog (as a `shell:::` URI, a `::` parsing name, or its bare CLSID).
pub(crate) fn is_run_dialog_clsid(raw: &str) -> bool {
    let s = raw.trim().trim_matches('"').to_ascii_lowercase();
    let s = s.strip_prefix("shell:").unwrap_or(&s);
    let s = s.strip_prefix("::").unwrap_or(s);
    s == RUN_DIALOG_CLSID
}

fn is_run_dialog_path(path: &Path) -> bool {
    if is_run_dialog_clsid(&path.to_string_lossy()) {
        return true;
    }
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
        && off_ui(|| crate::shortcut::target_parsing_name(path)).is_some_and(|t| is_run_dialog_clsid(&t))
}

/// Opens a file with its default handler (same as double-click in Explorer).
///
/// A file whose type no program opens gets Windows' "Pick an app" chooser straight away ([`open_with`]), as File Explorer does,
/// instead of the shell's "open" on it. That "open" goes through the fallback verb of unknown types (`HKCR\Unknown\shell\openas`),
/// which other programs rewrite: 360 Total Security points it at its own program and renames its `DelegateExecute`, after which the
/// chooser never appeared from rustyfiles while it still did from Explorer (issue 1147, found by the reporter).
pub fn open(path: &Path) -> anyhow::Result<()> {
    // A file straight under `\\server` can only be a shared printer (disk shares are folders): connect it as File Explorer's double
    // click does (issue 2488).
    if path.parent().is_some_and(|p| crate::network::server_root(p).is_some()) && path.to_str().is_some_and(|s| s.starts_with(r"\\")) {
        std::process::Command::new("rundll32.exe")
            .arg("printui.dll,PrintUIEntry")
            .arg("/in")
            .arg(format!("/n{}", path.display()))
            .spawn()?;
        return Ok(());
    }
    // Windows Settings is kept suspended until the shell resumes it, which no Explorer does (issue 2279)
    if let Some(family) = path.to_str().and_then(crate::plm::family_of_link) {
        crate::plm::after_launch(family);
    }
    // Issue 1075: `shell:::{2559a1f3-...}` (Start button menu's Run row) and `Run.lnk` both hand off to Explorer's taskbar and
    // silently do nothing when Explorer is not the shell; open RunFileDlg directly instead.
    if !crate::shell_switch::explorer_is_shell() && is_run_dialog_path(path) {
        if open_run_dialog() {
            return Ok(());
        }
        anyhow::bail!("Windows' Run dialog could not be opened");
    }
    if no_app_opens(path) {
        if UI_THREAD.with(|c| c.get()) {
            // (the chooser is modal: never on the interface's thread)
            let p = path.to_path_buf();
            std::thread::spawn(move || {
                if let Err(e) = open_with(&p) {
                    log::warn!("open with: {e:#}");
                }
            });
            return Ok(());
        }
        return open_with(path);
    }
    match exec(path, None, None) {
        // The type has a command, but its program is gone (an uninstalled program left its entry behind): Windows answers "no
        // application" and File Explorer shows the chooser, so does rustyfiles now (issue 1520: `.inp` still pointed at a removed
        // MobaRTE.exe, and a double click did nothing at all).
        Err(e) if app_missing(&e) => {
            log::info!("open {}: its program is gone ({e:#}); showing Open with", path.display());
            if UI_THREAD.with(|c| c.get()) {
                let p = path.to_path_buf();
                std::thread::spawn(move || {
                    if let Err(e) = open_with(&p) {
                        log::warn!("open with: {e:#}");
                    }
                });
                return Ok(());
            }
            open_with(path)
        }
        r => r,
    }
}

/// Whether an open failed because the program the file's type names cannot be found or the type has no program: `CO_E_APPNOTFOUND`
/// (0x800401F5, the error of issue 1520) and `ERROR_NO_ASSOCIATION` (0x80070483).
fn app_missing(e: &anyhow::Error) -> bool {
    e.chain().filter_map(|c| c.downcast_ref::<windows::core::Error>()).any(|w| is_app_missing(w.code().0 as u32))
}

fn is_app_missing(hr: u32) -> bool {
    matches!(hr, 0x8004_01F5 | 0x8007_0483)
}

/// Whether `path` is a file of a type Windows knows nothing about: no program name, no command line and no delegate for "open"
/// (asked without Windows' fallback for unknown types), and no class of its own. Anything that is not a file (a folder, an
/// address) keeps the shell's own "open".
///
/// WHY all of these: a program (`.exe`, `.bat`, `.cmd`, `.com`, `.scr`) has a command line ("%1") but no program name, a Store
/// app's type has a name and a delegate but no command line, and a shortcut (`.lnk`), a Control Panel item (`.cpl`) and the like
/// have none of the three but a class the shell opens them through. Asking for the program name alone took all of those for "no
/// program", and double-clicking an .exe showed "Pick an app" (found in the 1.1.3 test package, before its release).
fn no_app_opens(path: &Path) -> bool {
    use windows::Win32::UI::Shell::{ASSOCF_INIT_IGNOREUNKNOWN, ASSOCSTR, ASSOCSTR_COMMAND, ASSOCSTR_DELEGATEEXECUTE, ASSOCSTR_FRIENDLYAPPNAME, AssocQueryStringW};
    if !path.is_file() {
        return false;
    }
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_else(|| ".".to_string());
    let ext_w = wide(&ext);
    let has = |what: ASSOCSTR| {
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let hr = unsafe {
            AssocQueryStringW(
                ASSOCF_INIT_IGNOREUNKNOWN,
                what,
                PCWSTR(ext_w.as_ptr()),
                windows::core::w!("open"),
                Some(windows::core::PWSTR(buf.as_mut_ptr())),
                &mut len,
            )
        };
        hr.is_ok()
    };
    if has(ASSOCSTR_FRIENDLYAPPNAME) || has(ASSOCSTR_COMMAND) || has(ASSOCSTR_DELEGATEEXECUTE) {
        return false;
    }
    !has_class(&ext)
}

/// Whether the extension `ext` (".lnk") names a class of its own (`HKEY_CLASSES_ROOT\.lnk` = "lnkfile").
fn has_class(ext: &str) -> bool {
    use windows::Win32::System::Registry::{HKEY_CLASSES_ROOT, RRF_RT_REG_SZ, RegGetValueW};
    let key = wide(ext);
    let mut buf = [0u16; 260];
    let mut len = (buf.len() * 2) as u32;
    let r = unsafe { RegGetValueW(HKEY_CLASSES_ROOT, PCWSTR(key.as_ptr()), PCWSTR::null(), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut len)) };
    r.is_ok() && buf[0] != 0
}

/// Windows' own part behind "Open with" (`OpenWith.exe`), as the registry names it for files of an unknown type.
const CHOOSER_DELEGATE: &str = "{e44e9428-bdbc-4987-a099-40dc8fd255e7}";

/// Whether the chooser may be asked for through the `openas` verb of `HKCR\Unknown` ([`explorer_chooser`]): on Windows 11, and only
/// while that verb is still Windows' own. 360 Total Security renames its `DelegateExecute`, and the chooser then never appears
/// (issue 1147).
fn windows_chooser(win11: bool, delegate: Option<&str>) -> bool {
    win11 && delegate.is_some_and(|d| d.eq_ignore_ascii_case(CHOOSER_DELEGATE))
}

/// The chooser File Explorer shows, with "Always" beside "Just once" (issue 5177). The verb is taken from the `Unknown` class
/// whatever the file's own type is, so a type without an `openas` verb of its own (`.cmd`, issue 207) gets it too. `owner`: the
/// window the chooser belongs to (the Properties window's "Change"), or none.
fn explorer_chooser(path: &Path, owner: Option<windows::Win32::Foundation::HWND>) -> anyhow::Result<()> {
    use windows::Win32::UI::Shell::SEE_MASK_CLASSNAME;
    ensure_com();
    let file = wide(path);
    let (mon_mask, monitor) = launch_monitor();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: mon_mask | SEE_MASK_CLASSNAME | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        hwnd: owner.unwrap_or_default(),
        lpVerb: windows::core::w!("openas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpClass: windows::core::w!("Unknown"),
        nShow: SW_SHOWNORMAL.0,
        Anonymous: monitor,
        ..Default::default()
    };
    // SAFETY: info and the path buffer outlive the call
    unsafe { ShellExecuteExW(&mut info)? };
    Ok(())
}

/// Shows the shell's "Open with" chooser for `path`, and opens the file with the app picked there (with "Always" the app becomes the
/// type's default). Modal: run it on the STA shell thread.
///
/// Through `SHOpenWithDialog`, not the `openas` verb: types such as `.cmd`, `.bat` and `.exe` have no `openas` verb, and asking for
/// it failed without a word (issue 207: "When I do a right click on a .cmd file and select open with, nothing appear"). The verb is
/// still tried when the chooser cannot be shown at all. Cancelling the chooser is not an error.
///
/// OAIF_REGISTER_EXT matches the Properties chooser. Without it the right click chooser hid the Always choice on Windows 10
/// (issue 2528). Windows 11 leaves "Always" out of `SHOpenWithDialog` with any flags, so there File Explorer's own way comes first
/// ([`explorer_chooser`], which returns once the chooser is up).
pub fn open_with(path: &Path) -> anyhow::Result<()> {
    use windows::Win32::Foundation::ERROR_CANCELLED;
    use windows::Win32::System::Registry::HKEY_CLASSES_ROOT;
    use windows::Win32::UI::Shell::{OAIF_ALLOW_REGISTRATION, OAIF_EXEC, OAIF_REGISTER_EXT, OPENASINFO, SHOpenWithDialog};
    let delegate = crate::bench::reg_string(HKEY_CLASSES_ROOT, r"Unknown\shell\openas\command", "DelegateExecute");
    if windows_chooser(crate::osver::is_win11(), delegate.as_deref()) {
        match off_ui(|| explorer_chooser(path, None)) {
            Ok(()) => return Ok(()),
            Err(e) => log::warn!("open with: File Explorer's chooser could not be shown ({e:#}); trying SHOpenWithDialog"),
        }
    }
    ensure_com();
    let file = wide(path);
    let info = OPENASINFO { pcszFile: PCWSTR(file.as_ptr()), pcszClass: PCWSTR::null(), oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_REGISTER_EXT | OAIF_EXEC };
    // SAFETY: info and the path buffer outlive the modal call
    match unsafe { SHOpenWithDialog(None, &info) } {
        Ok(()) => Ok(()),
        Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => Ok(()),
        Err(e) => {
            log::warn!("open with: the chooser could not be shown ({e}); trying the openas verb");
            exec(path, Some("openas"), None)
        }
    }
}

/// Shows the Windows properties dialog for the item.
pub fn properties(path: &Path) -> anyhow::Result<()> {
    // A known folder (Downloads, Pictures, Music... wherever it was moved to) is opened by the item the shell has for it, not by its
    // path: only that item's sheet has the Location tab, and a folder moved to a drive's root would show the drive's sheet without it.
    if let Some(id) = crate::known::known_folder_id_for(path) {
        match off_ui(|| known_folder_properties(&id)) {
            Ok(()) => return Ok(()),
            Err(e) => log::warn!("properties of a known folder {}: {e:#}; by its path instead", path.display()),
        }
    }
    exec(path, Some("properties"), None)
}

fn known_folder_properties(id: &windows::core::GUID) -> anyhow::Result<()> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{KF_FLAG_DEFAULT, SHGetKnownFolderIDList};
    ensure_com();
    let verb = wide("properties");
    let (mon_mask, monitor) = launch_monitor();
    // SAFETY: the ID list is ours until it is freed below; the call returns when the sheet is closed (SEE_MASK_NOASYNC)
    unsafe {
        let pidl = SHGetKnownFolderIDList(id, KF_FLAG_DEFAULT.0 as u32, None)?;
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: mon_mask | SEE_MASK_INVOKEIDLIST | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpIDList: pidl as *mut _,
            nShow: SW_SHOWNORMAL.0,
            Anonymous: monitor,
            ..Default::default()
        };
        let r = ShellExecuteExW(&mut info);
        CoTaskMemFree(Some(pidl as *const _));
        r?;
    }
    Ok(())
}

/// Settings > Developer tools > "Terminal": the program "Open in Terminal" starts (issue 224), and the Windows Terminal profile or
/// the arguments it opens with. Empty program: Windows Terminal, else PowerShell; empty profile: Windows Terminal's default one.
static TERMINAL: std::sync::Mutex<(String, String, Vec<String>)> = std::sync::Mutex::new((String::new(), String::new(), Vec::new()));

/// Sets the terminal [`open_terminal`] starts: a program's path or name (`cmd.exe`, `pwsh.exe`, `C:\Tools\Cmder\Cmder.exe`), or empty
/// for the automatic one; and the profile Windows Terminal opens with (its GUID or name, see [`crate::wt_profiles`]), used only when
/// the program is Windows Terminal. So are `args`, its arguments written by hand, which take the profile's place ([`wt_custom_args`]).
pub fn set_terminal(program: &str, profile: &str, args: Vec<String>) {
    *TERMINAL.lock().unwrap_or_else(|e| e.into_inner()) = (program.trim().trim_matches('"').to_string(), profile.trim().to_string(), args);
}

/// Whether a terminal program (its path or name) is Windows Terminal.
pub fn is_windows_terminal(program: &str) -> bool {
    let name = Path::new(program.trim().trim_matches('"')).file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    matches!(name.as_str(), "wt" | "wt.exe" | "windowsterminal" | "windowsterminal.exe")
}

/// Whether a terminal program (its path or name) is the inalterm add-on.
pub fn is_inalterm(program: &str) -> bool {
    let name = Path::new(program.trim().trim_matches('"')).file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    matches!(name.as_str(), "inalterm" | "inalterm.exe")
}

/// Whether the currently configured terminal in Settings is inalterm.
pub fn is_inalterm_selected() -> bool {
    let chosen = &TERMINAL.lock().unwrap_or_else(|e| e.into_inner()).0;
    is_inalterm(chosen)
}

/// The profile Windows Terminal opens `dir` with; empty for its default one. `profile`, the one chosen in Settings, counts only when
/// Windows Terminal is the terminal `chosen`; the automatic one opens the default profile.
///
/// WHY a folder of a WSL distribution gets that distribution's own profile instead: any other one came up as a Windows shell on
/// `\\wsl.localhost\...`, where Linux's programs are not there and cmd.exe does not even stay in the folder.
fn wt_profile_in(dir: &Path, chosen: &str, profile: String) -> String {
    let profile = if is_windows_terminal(chosen) { profile } else { String::new() };
    if !chosen.is_empty() && !is_windows_terminal(chosen) {
        return profile;
    }
    crate::wt_profiles::for_wsl_folder(dir, &profile).unwrap_or(profile)
}

/// `-p <profile>` for Windows Terminal, before its other arguments; nothing for the default profile. (`;` is escaped as in a folder:
/// Windows Terminal splits its command line there.)
fn wt_profile_args(profile: &str) -> Vec<String> {
    if profile.is_empty() { Vec::new() } else { vec!["-p".into(), wt_escaped(profile)] }
}

/// What stands for the folder in Windows Terminal arguments written by hand, as in the toolbar's commands.
const FOLDER: &str = "{folder}";

/// Windows Terminal's options that take a value, and its words that take none and can stand before the program a tab runs
/// (AppCommandlineArgs.cpp of 1.25). Anything else starts that program's own command line.
const WT_VALUE_OPTIONS: &[&str] = &[
    "-w", "--window", "--pos", "-s", "--size", "--saved", "-p", "--profile", "-d", "--startingDirectory", "--title", "--tabColor", "--colorScheme",
    "--sessionId",
];
const WT_PLAIN_WORDS: &[&str] = &[
    "new-tab", "nt", "split-pane", "sp", "-M", "--maximized", "-F", "--fullscreen", "-f", "--focus", "-H", "--horizontal", "-V", "--vertical", "-D",
    "--duplicate", "--suppressApplicationTitle", "--useApplicationTitle", "--appendCommandLine", "--inheritEnvironment", "--reloadEnvironment",
];

/// Arguments cut into Windows Terminal's commands as it cuts them: at each `;` without a backslash before it, also inside an argument.
fn wt_commands(args: &[String]) -> Vec<Vec<&str>> {
    let mut commands = vec![Vec::new()];
    for arg in args {
        let mut start = 0;
        for (at, _) in arg.match_indices(';') {
            if arg[..at].ends_with('\\') {
                continue;
            }
            if start < at {
                commands.last_mut().unwrap().push(&arg[start..at]);
            }
            commands.push(Vec::new());
            start = at + 1;
        }
        if start < arg.len() || arg.is_empty() {
            commands.last_mut().unwrap().push(&arg[start..]);
        }
    }
    commands
}

/// The arguments written by hand, for `dir`. The separators become arguments of their own first: right after a drive's root
/// (`C:\;`) one would read as an escaped semicolon.
///
/// WHY `{folder}` is the folder only at the start of a `-d` value: a folder's name is data, and the starting folder is the one
/// place where it stays that. It is never put into the command line of a program, which can be started as administrator from here.
///
/// A tab or pane that is Windows PowerShell's, with no program of its own, is told a folder it would misread, as with a profile
/// chosen (issue 1091: it came up in its own folder). `default_ps`: whether the default profile is Windows PowerShell; asked only then.
fn wt_custom_args(args: &[String], dir: &str, default_ps: &dyn Fn() -> bool) -> Vec<String> {
    let mut out = Vec::new();
    for (i, command) in wt_commands(args).into_iter().enumerate() {
        if i > 0 {
            out.push(";".to_string());
        }
        // (`own`: still among Windows Terminal's own words, before the program's)
        let (mut own, mut option) = (true, None);
        // (what the tab starts in and as; `known`: not another pane's profile, nor a program line added to)
        let (mut start, mut profile, mut known) = (None, "", true);
        for arg in command {
            let mut folder = None;
            if own {
                match option.take() {
                    Some("-d" | "--startingDirectory") => folder = arg.strip_prefix(FOLDER),
                    Some("-p" | "--profile") => profile = arg,
                    Some(_) => {}
                    None if WT_VALUE_OPTIONS.contains(&arg) => option = Some(arg),
                    None => {
                        own = WT_PLAIN_WORDS.contains(&arg);
                        known &= !matches!(arg, "-D" | "--duplicate" | "--appendCommandLine");
                    }
                }
            }
            match folder {
                Some(rest) => {
                    out.push(format!("{}{rest}", wt_escaped(dir)));
                    start = Some(format!("{dir}{}", rest.replace(r"\;", ";")));
                }
                None => out.push(arg.to_string()),
            }
        }
        if own && known
            && let Some(start) = start.filter(|start| ps_misreads(start))
            && (if profile.is_empty() { default_ps() } else { is_windows_powershell_profile(profile) })
        {
            out.push(powershell().to_string_lossy().into_owned());
            out.extend(ps_start_args(&start).iter().map(|a| wt_escaped(a)));
        }
    }
    out
}

/// Whether `{folder}` stands where [`wt_custom_args`] leaves it as written: Settings does not save such arguments.
pub fn wt_folder_misplaced(args: &[String]) -> bool {
    wt_custom_args(args, "", &|| false).iter().any(|arg| arg.contains(FOLDER))
}

/// The arguments that do what choosing `profile` does (empty: the default one), as a text to start writing one's own from.
pub fn wt_arguments_for(profile: &str) -> String {
    let mut args = wt_profile_args(profile);
    args.extend(["-d".to_string(), FOLDER.to_string()]);
    command_line(&args)
}

/// `args` as one text that `CommandLineToArgvW`, and so Windows Terminal, reads back as the same arguments: for `ShellExecuteExW`,
/// which takes no list. Backslashes count only before a quote, so those are doubled there and before the closing one.
fn command_line(args: &[String]) -> String {
    let quoted = |arg: &String| {
        if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
            return arg.clone();
        }
        let (mut out, mut slashes) = (String::from("\""), 0);
        for c in arg.chars() {
            if c == '"' {
                out.push_str(&"\\".repeat(slashes + 1));
            }
            slashes = if c == '\\' { slashes + 1 } else { 0 };
            out.push(c);
        }
        out.push_str(&"\\".repeat(slashes));
        out.push('"');
        out
    };
    args.iter().map(quoted).collect::<Vec<_>>().join(" ")
}

/// The arguments that make a terminal `program` (its file name, lower case) start in `dir`, for the ones that do not take the folder
/// they are started in (Cmder and ConEmu keep their own start folder). Others are only started in `dir`.
///
/// `wt_ps`: Windows Terminal's default profile is Windows PowerShell (see [`ps_misreads`]).
fn terminal_dir_args(program: &str, dir: &str, wt_ps: bool) -> Vec<String> {
    match program {
        "cmder.exe" => vec!["/START".into(), dir.into()],
        "conemu.exe" | "conemu64.exe" => vec!["-Dir".into(), dir.into()],
        "wt.exe" | "windowsterminal.exe" => wt_start_args(dir, wt_ps),
        "wezterm.exe" | "wezterm-gui.exe" => vec!["start".into(), "--cwd".into(), dir.into()],
        "inalterm.exe" => vec!["--cwd".into(), dir.into()],
        "alacritty.exe" => vec!["--working-directory".into(), dir.into()],
        // Rex ignores the folder it is started in and takes it as its argument (issue 2056)
        "rexapp.exe" => vec![dir.into()],
        "powershell.exe" => ps_start_args(dir),
        "pwsh.exe" => vec!["-NoExit".into()],
        _ => Vec::new(),
    }
}

/// Opens a terminal in `dir`: the one chosen in Settings, else Windows Terminal if present, else PowerShell.
pub fn open_terminal(dir: &Path) -> anyhow::Result<()> {
    off_ui(|| open_terminal_here(dir))
}

fn open_terminal_here(dir: &Path) -> anyhow::Result<()> {
    let (chosen, profile, custom) = TERMINAL.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let profile = wt_profile_in(dir, &chosen, profile);
    let custom = (is_windows_terminal(&chosen) && !custom.is_empty()).then(|| wt_custom_args(&custom, &dir.to_string_lossy(), &wt_default_is_windows_powershell));
    let wt_ps = ps_misreads(&dir.to_string_lossy()) && wt_profile_is_windows_powershell(&profile);
    if !chosen.is_empty() {
        let name = Path::new(&chosen).file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        let name = if name.ends_with(".exe") || name.contains('.') { name } else { format!("{name}.exe") };
        let args = custom.clone().unwrap_or_else(|| {
            let mut args = wt_profile_args(&profile);
            args.extend(terminal_dir_args(&name, &dir.to_string_lossy(), wt_ps));
            args
        });
        match std::process::Command::new(&chosen).args(&args).current_dir(dir).spawn() {
            Ok(_) => return Ok(()),
            // (a terminal that is gone: the automatic one rather than nothing)
            Err(e) => log::warn!("terminal {chosen}: {e}"),
        }
    }
    let d = dir.to_string_lossy();
    let wt = match windows_terminal() {
        Some(wt) => {
            let args = custom.unwrap_or_else(|| [wt_profile_args(&profile), wt_start_args(&d, wt_ps)].concat());
            std::process::Command::new(wt).args(args).spawn().is_ok()
        }
        None => false,
    };
    if !wt {
        std::process::Command::new(powershell()).args(ps_start_args(&d)).current_dir(dir).spawn()?;
    }
    Ok(())
}

/// Whether Windows PowerShell 5.1 does not come up in `dir` when it is only started there.
///
/// WHY (issue 1091: "The Open in Terminal in a tab does not work if the path contains square brackets"). Windows PowerShell 5.1
/// reads the folder it is started in as a wildcard pattern. In `C:\Downloads\[TEST]` the brackets are a set of letters that
/// matches no folder, and it comes up in its own program folder (`System32\WindowsPowerShell\v1.0`) with no error. Measured here on
/// 2026-12-04, started directly and as a tab of Windows Terminal 1.25 (`-d`); a backtick in the name does no harm. Told the folder
/// with `Set-Location -LiteralPath` it lands in it, started either way. PowerShell 7 (`pwsh.exe`) was not tried and is left as it was.
fn ps_misreads(dir: &str) -> bool {
    dir.contains(['[', ']'])
}

/// The PowerShell command that goes to `dir`, whatever letters its name has.
fn ps_go_to(dir: &str) -> String {
    format!("Set-Location -LiteralPath '{}'", ps_single_quoted(dir))
}

/// Windows PowerShell's arguments for a start in `dir` (it is started there too): told the folder itself where it would misread it.
fn ps_start_args(dir: &str) -> Vec<String> {
    let mut args = vec!["-NoExit".to_string()];
    if ps_misreads(dir) {
        args.extend(["-Command".to_string(), ps_go_to(dir)]);
    }
    args
}

/// Windows Terminal's arguments for a tab in `dir`. Where its default profile is Windows PowerShell (`wt_ps`) and that would
/// misread the folder, the tab is given Windows PowerShell with the folder told: a command line with no `-p` still gets the default
/// profile's look, only its program line is replaced. A semicolon is escaped in the command as in `-d` ([`wt_escaped`]).
fn wt_start_args(dir: &str, wt_ps: bool) -> Vec<String> {
    let mut args = vec!["-d".to_string(), wt_escaped(dir)];
    if wt_ps && ps_misreads(dir) {
        args.push(powershell().to_string_lossy().into_owned());
        args.extend(ps_start_args(dir).iter().map(|a| wt_escaped(a)));
    }
    args
}

/// The built-in "Windows PowerShell" profile of Windows Terminal: the same id on every PC.
const WT_WINDOWS_POWERSHELL: &str = "{61c54bbd-c2c6-5271-96e7-009a87ff44bf}";

/// `defaultProfile` out of the text of Windows Terminal's settings.json (an id, or a profile's name). Pure.
pub(crate) fn wt_default_profile(settings: &str) -> Option<&str> {
    const KEY: &str = "\"defaultProfile\"";
    let rest = &settings[settings.find(KEY)? + KEY.len()..];
    let rest = rest.trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    Some(&rest[..rest.find('"')?])
}

/// Whether a tab of Windows Terminal starts Windows PowerShell: the settings of the installed one, the Preview or an unpackaged
/// copy, in that order. No settings file (never started) or another profile: no, and the tab is opened as before.
fn wt_default_is_windows_powershell() -> bool {
    let Some(local) = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from) else { return false };
    [
        r"Packages\Microsoft.WindowsTerminal_8wekyb3d8bbwe\LocalState\settings.json",
        r"Packages\Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe\LocalState\settings.json",
        r"Microsoft\Windows Terminal\settings.json",
    ]
    .iter()
    .find_map(|p| std::fs::read_to_string(local.join(p)).ok())
    .and_then(|s| wt_default_profile(&s).map(is_windows_powershell_profile))
    .unwrap_or(false)
}

/// Whether a profile (its id or its name) is Windows Terminal's built-in "Windows PowerShell". Pure.
fn is_windows_powershell_profile(profile: &str) -> bool {
    profile.eq_ignore_ascii_case(WT_WINDOWS_POWERSHELL) || profile.eq_ignore_ascii_case("Windows PowerShell")
}

/// Whether the tab Windows Terminal opens with `profile` (empty: its default one) starts Windows PowerShell, which misreads some
/// folders (issue 1091): a profile chosen in Settings is asked itself, rather than the default one.
fn wt_profile_is_windows_powershell(profile: &str) -> bool {
    if profile.is_empty() { wt_default_is_windows_powershell() } else { is_windows_powershell_profile(profile) }
}

/// Windows Terminal by its full path (the app alias Windows puts in the user's WindowsApps folder), `None` when it is not installed.
///
/// The programs are named by their full paths: a bare name is looked for in more places than Windows' own (issue 422).
fn windows_terminal() -> Option<std::path::PathBuf> {
    let p = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(r"Microsoft\WindowsApps\wt.exe");
    // (the alias is a reparse point of its own kind: looked at itself, not followed)
    std::fs::symlink_metadata(&p).is_ok().then_some(p)
}

/// Windows PowerShell by its full path in the Windows folder (see [`windows_terminal`] for why).
fn powershell() -> std::path::PathBuf {
    let root = std::env::var_os("SystemRoot").map(std::path::PathBuf::from).unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"));
    root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
}

/// A folder for Windows Terminal's `-d`: Windows Terminal reads `;` as a separator of its own, even inside an argument; `\;` is its
/// escape for a plain semicolon (issue 422).
fn wt_escaped(dir: &str) -> String {
    dir.replace(';', r"\;")
}

/// A text inside a PowerShell single-quoted string: PowerShell takes the typographic single quotes (‘ ’ ‚ ‛) for quote marks as well
/// as `'`, so each of them is doubled, as PowerShell escapes any of them (issue 422).
fn ps_single_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(c);
        }
        out.push(c);
    }
    out
}

/// Opens an elevated terminal in `dir` (Windows asks for permission: UAC): the terminal chosen in
/// Settings, else Windows Terminal if present, else PowerShell. Declining the permission prompt is not an error.
pub fn open_terminal_admin(dir: &Path) -> anyhow::Result<()> {
    off_ui(|| open_terminal_admin_here(dir))
}

/// Starts `program` with `args` in `dir` as administrator (Windows asks for permission): the terminal add-on, when it is the
/// terminal chosen, for "Open in terminal as administrator". A "no" at the prompt is not an error.
pub fn run_elevated(program: &Path, args: &[String], dir: &Path) -> anyhow::Result<()> {
    off_ui(|| {
        ensure_com();
        let (file, args, verb, cwd) = (wide(program), wide(command_line(args)), wide("runas"), wide(dir));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(args.as_ptr()),
            lpDirectory: PCWSTR(cwd.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        match unsafe { ShellExecuteExW(&mut info) } {
            Ok(()) => Ok(()),
            // ERROR_CANCELLED: the user said no at the prompt
            Err(e) if e.code().0 as u32 == 0x8007_04C7 => Ok(()),
            Err(e) => Err(e.into()),
        }
    })
}

/// The terminal chosen in Settings for the administrator row: its program and its arguments as one line. Nothing when no
/// terminal was chosen or Windows Terminal was chosen: the row then opens Windows Terminal as before. A chosen terminal
/// that is told its folder by an argument gets that argument (issue 4635: inalterm set by hand opened Windows Terminal
/// as administrator). The shells that only take the folder they start in are told to go to `dir` themselves, since an
/// elevated process starts in System32 whatever directory is asked for.
fn chosen_admin_terminal(chosen: &str, dir: &Path) -> Option<(String, String)> {
    if chosen.is_empty() || is_windows_terminal(chosen) {
        return None;
    }
    let name = Path::new(chosen).file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let name = if name.ends_with(".exe") || name.contains('.') { name } else { format!("{name}.exe") };
    let d = dir.to_string_lossy();
    let args = match name.as_str() {
        "powershell.exe" | "pwsh.exe" => vec!["-NoExit".into(), "-Command".into(), ps_go_to(&d)],
        "cmd.exe" => vec!["/K".into(), "cd".into(), "/d".into(), d.into_owned()],
        _ => terminal_dir_args(&name, &d, false),
    };
    Some((chosen.to_string(), command_line(&args)))
}

fn open_terminal_admin_here(dir: &Path) -> anyhow::Result<()> {
    let run = |file: &str, args: &str| -> windows::core::Result<()> {
        ensure_com();
        let (file, args, verb, cwd) = (wide(file), wide(args), wide("runas"), wide(dir));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(args.as_ptr()),
            lpDirectory: PCWSTR(cwd.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        unsafe { ShellExecuteExW(&mut info) }
    };
    // ERROR_CANCELLED: the user said no at the prompt (asking again with PowerShell would nag)
    let declined = |e: &windows::core::Error| e.code().0 as u32 == 0x8007_04C7;
    // the profile or the arguments chosen for Windows Terminal, when Windows Terminal is the terminal chosen
    let (chosen, profile, custom) = TERMINAL.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let profile = wt_profile_in(dir, &chosen, profile);
    let custom = (is_windows_terminal(&chosen) && !custom.is_empty()).then(|| command_line(&wt_custom_args(&custom, &dir.to_string_lossy(), &wt_default_is_windows_powershell)));
    // a terminal chosen in Settings that is not Windows Terminal starts as administrator itself (issue 4635); one that
    // is gone falls through to Windows Terminal rather than nothing, as the plain row does
    if let Some((file, args)) = chosen_admin_terminal(&chosen, dir) {
        match run(&file, &args) {
            Ok(()) => return Ok(()),
            Err(e) if declined(&e) => return Ok(()),
            Err(e) => log::warn!("terminal (admin) {file}: {e}"),
        }
    }
    // (both by their full paths: see `windows_terminal`)
    let first = match windows_terminal() {
        Some(wt) => {
            let args = custom.unwrap_or_else(|| terminal_args(dir, &profile, ps_misreads(&dir.to_string_lossy()) && wt_profile_is_windows_powershell(&profile)));
            run(&wt.to_string_lossy(), &args)
        }
        None => Err(windows::core::Error::from(windows::Win32::Foundation::ERROR_FILE_NOT_FOUND.to_hresult())),
    };
    match first {
        Ok(()) => Ok(()),
        Err(e) if declined(&e) => Ok(()),
        Err(_) => match run(&powershell().to_string_lossy(), &powershell_args(dir)) {
            Ok(()) => Ok(()),
            Err(e) if declined(&e) => Ok(()),
            Err(e) => Err(e.into()),
        },
    }
}

/// `-d "C:\some dir"` for Windows Terminal, after `-p "profile"` when one is chosen. A trailing backslash would escape the closing
/// quote (`"C:\"`), so it is doubled. With `wt_ps`, for a folder Windows PowerShell would misread, the tab is given Windows
/// PowerShell with the folder told, as in [`wt_start_args`] (issue 1091; this line was tried without the elevation only).
fn terminal_args(dir: &Path, profile: &str, wt_ps: bool) -> String {
    let d = wt_escaped(&dir.to_string_lossy());
    let tail = if d.ends_with('\\') { "\\" } else { "" };
    let profile = if profile.is_empty() { String::new() } else { format!("-p \"{}\" ", wt_escaped(&profile.replace('"', ""))) };
    let ps = if wt_ps && ps_misreads(&d) { format!(" \"{}\" {}", powershell().display(), wt_escaped(&powershell_args(dir))) } else { String::new() };
    format!("{profile}-d \"{d}{tail}\"{ps}")
}

/// An elevated process starts in System32 whatever directory is asked for: PowerShell is told
/// to go to the folder itself (single quotes doubled, as PowerShell escapes them).
fn powershell_args(dir: &Path) -> String {
    format!("-NoExit -Command \"{}\"", ps_go_to(&dir.to_string_lossy()))
}

/// `shell:Downloads`, `shell:startup`, `shell:sendto`… → file-system path (None for virtual
/// folders like `shell:RecycleBinFolder`). Blocking (shell namespace): off the UI thread.
pub fn resolve_shell_path(s: &str) -> Option<std::path::PathBuf> {
    use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH};
    ensure_com();
    let w = crate::wide::wide(s.trim());
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(windows::core::PCWSTR(w.as_ptr()), None).ok()?;
        let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let out = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        out.map(std::path::PathBuf::from)
    }
}

#[cfg(test)]
mod shell_path_tests {
    #[test]
    fn resolves_known_shell_paths() {
        let p = super::resolve_shell_path("shell:Windows").expect("shell:Windows");
        assert!(p.to_string_lossy().to_lowercase().ends_with("windows"), "{p:?}");
        assert!(super::resolve_shell_path("shell:RecycleBinFolder").is_none());
    }
}

/// No "There is no disk in the drive" / "Insert a disk" system boxes when touching an empty
/// card reader or an ejected disc: such calls just fail (and the app shows "drive not ready").
/// Process-wide; call once at startup.
pub fn suppress_critical_error_dialogs() {
    use windows::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SEM_NOOPENFILEERRORBOX, SetErrorMode};
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX);
    }
}

/// Tells the shell (Explorer windows, desktop, file dialogs) that `dir`'s contents changed,
/// the way the shell's own copy engine does when it finishes.
pub fn notify_updated(dir: &std::path::Path) {
    use windows::Win32::UI::Shell::{SHCNE_UPDATEDIR, SHCNF_PATHW, SHChangeNotify};
    let w = crate::wide::wide(dir);
    // SAFETY: a NUL-terminated wide path, read during the call
    unsafe { SHChangeNotify(SHCNE_UPDATEDIR, SHCNF_PATHW, Some(w.as_ptr() as *const _), None) };
}

/// Explorer's "Change..." next to "Opens with": the shell's app chooser for `path`, whose "Always" makes the chosen app the default
/// for the extension. With OAIF_EXEC, because without it Windows 10 and later show only a message pointing to Settings › Default
/// apps (SHOpenWithDialog's remarks; issue 1289): the chooser then also opens the file with the app picked, as "Open with" does.
/// Modal: run it on the STA shell thread.
pub fn open_with_dialog(owner: windows::Win32::Foundation::HWND, path: &Path) -> anyhow::Result<()> {
    use windows::Win32::System::Registry::HKEY_CLASSES_ROOT;
    use windows::Win32::UI::Shell::{OAIF_ALLOW_REGISTRATION, OAIF_EXEC, OAIF_REGISTER_EXT, OPENASINFO, SHOpenWithDialog};
    // Windows 11 leaves "Always" out of SHOpenWithDialog here too, so "Change" only opened the file once and set no default (the
    // user, 2026-12-23): File Explorer's own chooser first, as in `open_with` (issue 5177)
    let delegate = crate::bench::reg_string(HKEY_CLASSES_ROOT, r"Unknown\shell\openas\command", "DelegateExecute");
    if windows_chooser(crate::osver::is_win11(), delegate.as_deref()) {
        match explorer_chooser(path, Some(owner)) {
            Ok(()) => return Ok(()),
            Err(e) => log::warn!("properties: File Explorer's chooser could not be shown ({e:#}); trying SHOpenWithDialog"),
        }
    }
    ensure_com();
    let file = wide(path);
    let info = OPENASINFO { pcszFile: PCWSTR(file.as_ptr()), pcszClass: PCWSTR::null(), oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_REGISTER_EXT | OAIF_EXEC };
    // SAFETY: info and the path buffer outlive the modal call
    unsafe { SHOpenWithDialog(Some(owner), &info)? };
    Ok(())
}

/// Ordinal of `RunFileDlg` in `shell32.dll` (Windows' native Run dialog, with its `RunMRU` history).
///
/// WHY (issue 1075): launching `shell:::{2559a1f3-21d7-11d4-bdaf-00c04f60b9f0}` returns success (> 32) and silently opens
/// nothing when Explorer is not running as the shell (no `Shell_TrayWnd`). Calling `RunFileDlg` directly from `shell32.dll`
/// opens the native Run dialog without Explorer and without spawning `rundll32.exe` (and uses the full 6-argument ABI cleanly
/// on both x64 and ARM64).
const RUN_FILE_DLG_ORDINAL: usize = 61;

type RunFileDlgFn = unsafe extern "system" fn(
    windows::Win32::Foundation::HWND,
    windows::Win32::UI::WindowsAndMessaging::HICON,
    PCWSTR,
    PCWSTR,
    PCWSTR,
    u32,
);

static RUN_DLG_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static RUN_DLG_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

#[derive(Default)]
struct RunDialogState {
    cbt_hook: isize,
    prepared: bool,
}

thread_local! {
    static RUN_TIMER_TICKS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static RUN_DLG_STATE: std::cell::RefCell<RunDialogState> = std::cell::RefCell::new(RunDialogState::default());
}

/// Bottom-left (or bottom-right on RTL layouts) position for the Run dialog inside a monitor's work area, matching where
/// Explorer places it above the taskbar/dock (issue 1075). Without `Shell_TrayWnd`, `RunFileDlg` otherwise opens at `(0, 0)`.
fn run_dialog_position(work: [i32; 4], dlg_w: i32, dlg_h: i32, dpi: u32, rtl: bool) -> (i32, i32) {
    let margin = (12 * dpi.max(96) as i32 + 48) / 96;
    let max_x = (work[2] - dlg_w).max(work[0]);
    let max_y = (work[3] - dlg_h).max(work[1]);
    let raw_x = if rtl { work[2] - dlg_w - margin } else { work[0] + margin };
    let raw_y = work[3] - dlg_h - margin;
    (raw_x.clamp(work[0], max_x), raw_y.clamp(work[1], max_y))
}

fn resolve_run_file_dlg() -> Option<RunFileDlgFn> {
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
    use windows::core::{PCSTR, w};
    unsafe {
        let hmod = GetModuleHandleW(w!("shell32.dll")).or_else(|_| LoadLibraryW(w!("shell32.dll"))).ok()?;
        let proc = GetProcAddress(hmod, PCSTR(RUN_FILE_DLG_ORDINAL as *const u8))?;
        Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, RunFileDlgFn>(proc))
    }
}

/// Opens Windows' native Run dialog on a dedicated STA thread so the interface thread never waits (issue 1075).
/// Positions the dialog above the taskbar/dock corner (matching Explorer when `Shell_TrayWnd` is absent), and brings an
/// existing Run dialog to the front instead of stacking a second one.
/// Returns `false` when `RunFileDlg` cannot be resolved or its thread cannot be started so the caller can fall back.
pub fn open_run_dialog() -> bool {
    use std::sync::atomic::Ordering;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint};
    use windows::Win32::System::Com::CoUninitialize;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, EnumThreadWindows, GWL_EXSTYLE, GetClassNameW, GetWindowLongW, GetWindowRect, HCBT_ACTIVATE,
        HHOOK, HICON, IsWindowVisible, KillTimer, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetTimer, SetWindowPos,
        SetWindowsHookExW, UnhookWindowsHookEx, WH_CBT, WS_EX_LAYOUTRTL,
    };
    use windows::core::BOOL;

    let existing = RUN_DLG_HWND.load(Ordering::Acquire);
    if existing != 0 && crate::window::exists(existing) {
        let _ = std::thread::Builder::new().name("rf-run-focus".into()).spawn(move || {
            crate::window::bring_to_front_quietly(existing);
        });
        return true;
    }
    let Some(run_file_dlg) = resolve_run_file_dlg() else {
        return false;
    };
    if RUN_DLG_OPEN.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return true;
    }

    unsafe fn is_dialog_class(hwnd: HWND) -> bool {
        let mut buf = [0u16; 16];
        let n = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
        // Standard Win32 dialog class `#32770`
        n == 6 && buf[..6] == [b'#' as u16, b'3' as u16, b'2' as u16, b'7' as u16, b'7' as u16, b'0' as u16]
    }

    unsafe fn prepare_run_dialog(hwnd: HWND) {
        let (already, hook) = RUN_DLG_STATE.with(|s| {
            let mut st = s.borrow_mut();
            if st.prepared {
                return (true, 0);
            }
            st.prepared = true;
            let hook = std::mem::take(&mut st.cbt_hook);
            (false, hook)
        });
        if already {
            return;
        }
        RUN_DLG_HWND.store(hwnd.0 as isize, Ordering::Release);
        // Unhook immediately so any secondary dialog on this thread (such as Browse...) is never moved.
        if hook != 0 {
            let _ = unsafe { UnhookWindowsHookEx(HHOOK(hook as *mut _)) };
        }
        unsafe {
            let mut rc = RECT::default();
            if GetWindowRect(hwnd, &mut rc).is_ok() {
                let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
                let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
                if GetMonitorInfoW(mon, &mut mi).as_bool() {
                    let work = [mi.rcWork.left, mi.rcWork.top, mi.rcWork.right, mi.rcWork.bottom];
                    let dpi = GetDpiForWindow(hwnd);
                    let rtl = (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_LAYOUTRTL.0) != 0;
                    let (x, y) = run_dialog_position(work, rc.right - rc.left, rc.bottom - rc.top, dpi, rtl);
                    let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
        }
    }

    // Thread-local CBT hook catches RunFileDlg on HCBT_ACTIVATE (after WM_INITDIALOG sizes it, before its first visible paint)
    // so it lands above the taskbar/dock corner without flashing at (0, 0).
    unsafe extern "system" fn run_cbt_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if code == HCBT_ACTIVATE as i32 {
            let hwnd = HWND(wp.0 as *mut _);
            if unsafe { is_dialog_class(hwnd) } {
                unsafe { prepare_run_dialog(hwnd) };
            }
        }
        unsafe { CallNextHookEx(None, code, wp, lp) }
    }

    unsafe extern "system" fn find_run_dialog(hwnd: HWND, lp: LPARAM) -> BOOL {
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                return BOOL(1);
            }
            if is_dialog_class(hwnd) {
                *(lp.0 as *mut isize) = hwnd.0 as isize;
                return BOOL(0);
            }
            BOOL(1)
        }
    }

    // Runs inside RunFileDlg's own modal message loop to ensure it is positioned and brought in front of the active app.
    unsafe extern "system" fn bring_run_timer(_hwnd: HWND, _msg: u32, id: usize, _time: u32) {
        let ticks = RUN_TIMER_TICKS.with(|c| {
            let next = c.get().saturating_add(1);
            c.set(next);
            next
        });
        let mut found: isize = 0;
        unsafe {
            let _ = EnumThreadWindows(GetCurrentThreadId(), Some(find_run_dialog), LPARAM(&mut found as *mut isize as isize));
            if found != 0 {
                prepare_run_dialog(HWND(found as *mut _));
                let _ = KillTimer(None, id);
                crate::window::bring_to_front_quietly(found);
            } else if ticks >= 30 {
                let _ = KillTimer(None, id);
            }
        }
    }

    struct Cleanup {
        timer_id: usize,
        com_ok: bool,
    }
    impl Drop for Cleanup {
        fn drop(&mut self) {
            if self.timer_id != 0 {
                let _ = unsafe { KillTimer(None, self.timer_id) };
            }
            RUN_DLG_STATE.with(|s| {
                let st = std::mem::take(&mut *s.borrow_mut());
                if st.cbt_hook != 0 {
                    let _ = unsafe { UnhookWindowsHookEx(HHOOK(st.cbt_hook as *mut _)) };
                }
            });
            RUN_DLG_HWND.store(0, Ordering::Release);
            RUN_DLG_OPEN.store(false, Ordering::Release);
            if self.com_ok {
                unsafe { CoUninitialize() };
            }
        }
    }

    let spawned = std::thread::Builder::new().name("rf-run-dialog".into()).spawn(move || {
        let com_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
        RUN_TIMER_TICKS.with(|c| c.set(0));
        let cbt_hook = unsafe { SetWindowsHookExW(WH_CBT, Some(run_cbt_hook), None, GetCurrentThreadId()) }.map_or(0, |h| h.0 as isize);
        RUN_DLG_STATE.with(|s| {
            *s.borrow_mut() = RunDialogState { cbt_hook, prepared: false };
        });
        let timer_id = unsafe { SetTimer(None, 0, 20, Some(bring_run_timer)) };
        let _cleanup = Cleanup { timer_id, com_ok };
        unsafe {
            run_file_dlg(HWND::default(), HICON::default(), PCWSTR::null(), PCWSTR::null(), PCWSTR::null(), 0);
        }
    });
    if spawned.is_err() {
        RUN_DLG_OPEN.store(false, Ordering::Release);
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    /// Issue 3216: the start's monitor is the pointer's: the flag is set exactly when a monitor handle comes with it.
    #[test]
    fn a_program_is_started_on_the_pointers_monitor() {
        let (mask, mon) = super::launch_monitor();
        if mask == 0 {
            // SAFETY: both union fields are a handle; reading it only compares it with null
            assert!(unsafe { mon.hMonitor }.is_invalid());
        } else {
            assert_eq!(mask, windows::Win32::UI::Shell::SEE_MASK_HMONITOR);
            assert!(!unsafe { mon.hMonitor }.is_invalid());
        }
    }

    /// Issue 1520: "no application" from a type whose program is gone leads to the chooser; other failures stay errors.
    #[test]
    fn a_missing_program_is_told_from_other_open_failures() {
        assert!(super::is_app_missing(0x8004_01F5));
        assert!(super::is_app_missing(0x8007_0483));
        assert!(!super::is_app_missing(0x8007_0002), "the file itself missing is an error, not a missing program");
        assert!(!super::is_app_missing(0x8007_0005));
        let e = anyhow::Error::new(windows::core::Error::from_hresult(windows::core::HRESULT(0x8004_01F5u32 as i32))).context("open");
        assert!(super::app_missing(&e));
    }

    /// Issue 5177: Windows 11's own chooser (the one with "Always") is used only while its registry entry is Windows' own.
    #[test]
    fn windows_own_chooser_is_used_only_while_nothing_replaced_it() {
        let own = "{e44e9428-bdbc-4987-a099-40dc8fd255e7}";
        assert!(super::windows_chooser(true, Some(own)));
        assert!(super::windows_chooser(true, Some(&own.to_uppercase())), "a CLSID is the same in capitals");
        assert!(!super::windows_chooser(true, None), "360 Total Security renames the value (issue 1147)");
        assert!(!super::windows_chooser(true, Some("{00000000-0000-0000-0000-000000000000}")), "another program's");
        assert!(!super::windows_chooser(false, Some(own)), "Windows 10 has \"Always\" in SHOpenWithDialog (issue 2528)");
    }

    /// Issue 1147: a type nothing opens is told from one a program (a Store app too) opens, without Windows' fallback.
    #[test]
    fn a_file_type_nothing_opens_is_told_apart() {
        let dir = std::env::temp_dir().join(format!("rf-noapp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let unknown = dir.join("a.rfzzqq9");
        let text = dir.join("a.txt");
        std::fs::write(&unknown, b"x").unwrap();
        std::fs::write(&text, b"x").unwrap();
        assert!(super::no_app_opens(&unknown));
        assert!(!super::no_app_opens(&text), "Notepad opens .txt on every Windows");
        // a program runs itself and a shortcut opens its target: neither is a type nothing opens (the 1.1.3 test package showed
        // "Pick an app" for an .exe)
        for name in ["a.exe", "a.bat", "a.cmd", "a.lnk", "a.cpl"] {
            let f = dir.join(name);
            std::fs::write(&f, b"x").unwrap();
            assert!(!super::no_app_opens(&f), "{name}");
        }
        assert!(!super::no_app_opens(&dir), "a folder is not a file");
        assert!(!super::no_app_opens(Path::new("https://rustyfiles.com")), "an address is not a file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// a private security report: an FTP address (which can hold a password) never goes to Windows' recent items.
    #[test]
    fn addresses_are_not_recorded_as_recent() {
        assert!(super::records_recent(Path::new(r"C:\Users\me\Documents")));
        assert!(super::records_recent(Path::new(r"\\nas\share\folder")));
        assert!(!super::records_recent(Path::new("ftp://user:secret@example.com/pub")));
        assert!(!super::records_recent(Path::new("ftp://example.com/pub")));
    }

    #[test]
    fn elevated_terminal_arguments() {
        assert_eq!(super::terminal_args(Path::new(r"C:\Users\a b"), "", false), r#"-d "C:\Users\a b""#);
        // a drive root: the backslash must not escape the closing quote
        assert_eq!(super::terminal_args(Path::new(r"D:\"), "", false), r#"-d "D:\\""#);
        // a Windows Terminal profile goes first; a quote cannot end its argument, its separator is escaped
        assert_eq!(super::terminal_args(Path::new(r"C:\w"), "{2ece5bfe-50ed-5f3a-ab87-5cd4baafed2b}", false), r#"-p "{2ece5bfe-50ed-5f3a-ab87-5cd4baafed2b}" -d "C:\w""#);
        assert_eq!(super::terminal_args(Path::new(r"C:\w"), r#"My "odd";name"#, false), r#"-p "My odd\;name" -d "C:\w""#);
        assert!(super::is_windows_terminal("wt.exe") && super::is_windows_terminal(r"C:\x\WindowsTerminal.exe") && super::is_windows_terminal("WT"));
        assert!(!super::is_windows_terminal("pwsh.exe") && !super::is_windows_terminal(""));
        assert_eq!(super::wt_profile_args("Git Bash"), ["-p", "Git Bash"]);
        assert!(super::wt_profile_args("").is_empty());
        // a chosen profile is asked itself whether it is Windows PowerShell (issue 1091), not Windows Terminal's default one
        assert!(super::wt_profile_is_windows_powershell("{61C54BBD-c2c6-5271-96e7-009a87ff44bf}"));
        assert!(super::wt_profile_is_windows_powershell("Windows PowerShell"));
        assert!(!super::wt_profile_is_windows_powershell("{2ece5bfe-50ed-5f3a-ab87-5cd4baafed2b}"));
        // with a profile and a folder Windows PowerShell misreads, the profile comes first and its program line is replaced
        let ps = super::terminal_args(Path::new(r"C:\dl\[TEST]"), super::WT_WINDOWS_POWERSHELL, true);
        assert!(ps.starts_with(r#"-p "{61c54bbd-c2c6-5271-96e7-009a87ff44bf}" -d "C:\dl\[TEST]" "#), "{ps}");
        assert!(ps.ends_with(r#"-NoExit -Command "Set-Location -LiteralPath 'C:\dl\[TEST]'""#), "{ps}");
        assert_eq!(super::powershell_args(Path::new(r"C:\it's")), r#"-NoExit -Command "Set-Location -LiteralPath 'C:\it''s'""#);
    }

    /// Issue 422: a folder's name stays one folder name in the terminal's arguments.
    #[test]
    fn a_folder_name_stays_a_folder_name_in_the_elevated_terminal() {
        // PowerShell's typographic single quotes are doubled like the plain one
        let ps = super::powershell_args(Path::new("C:\\x\u{2019}y\u{2018}"));
        assert_eq!(ps, "-NoExit -Command \"Set-Location -LiteralPath 'C:\\x\u{2019}\u{2019}y\u{2018}\u{2018}'\"");
        for q in ['\u{201A}', '\u{201B}'] {
            assert_eq!(super::ps_single_quoted(&q.to_string()), format!("{q}{q}"));
        }
        // Windows Terminal's separator is escaped
        assert_eq!(super::terminal_args(Path::new(r"C:\a;b"), "", false), r#"-d "C:\a\;b""#);
        // and the programs are named by their full paths
        assert!(super::powershell().is_absolute());
        assert!(super::powershell().ends_with(r"WindowsPowerShell\v1.0\powershell.exe"));
    }

    /// Issue 1075: shell32.dll exports `RunFileDlg` at ordinal 61 so Win+R can open Windows' Run dialog without Explorer.
    #[test]
    fn run_file_dlg_ordinal_is_exported_by_shell32() {
        assert!(super::resolve_run_file_dlg().is_some());
    }

    /// Issue 1075: the Run dialog CLSID is recognised whether given as `shell:::`, `::` (from Run.lnk's ID list), or bare.
    #[test]
    fn run_dialog_clsid_and_shell_uri_are_recognised() {
        assert!(super::is_run_dialog_clsid("shell:::{2559a1f3-21d7-11d4-bdaf-00c04f60b9f0}"));
        assert!(super::is_run_dialog_clsid("::{2559A1F3-21D7-11D4-BDAF-00C04F60B9F0}"));
        assert!(super::is_run_dialog_clsid("  \"{2559a1f3-21d7-11d4-bdaf-00c04f60b9f0}\" "));
        assert!(!super::is_run_dialog_clsid("shell:MyComputerFolder"));
        assert!(!super::is_run_dialog_clsid("shell:::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"));
    }

    /// Issue 1075: without Explorer's taskbar, the Run dialog lands at the bottom corner of the primary monitor's work area.
    #[test]
    fn run_dialog_lands_at_bottom_corner_of_work_area() {
        // 2560x1440 with a 60px bottom dock band: work area is [0, 0, 2560, 1380]
        let work = [0, 0, 2560, 1380];
        // LTR at 96 DPI (12px margin)
        assert_eq!(super::run_dialog_position(work, 413, 213, 96, false), (12, 1380 - 213 - 12));
        // RTL at 96 DPI: bottom-right corner
        assert_eq!(super::run_dialog_position(work, 413, 213, 96, true), (2560 - 413 - 12, 1380 - 213 - 12));
        // 150% DPI (18px margin)
        assert_eq!(super::run_dialog_position(work, 600, 300, 144, false), (18, 1380 - 300 - 18));
        // A dialog larger than a tiny work area still clamps to the work area origin
        assert_eq!(super::run_dialog_position([10, 20, 300, 200], 500, 300, 96, false), (10, 20));
    }
}

#[cfg(test)]
mod wt_argument_tests {
    use super::{command_line, wt_arguments_for, wt_custom_args, wt_folder_misplaced};

    /// A text cut as Windows cuts a program's command line, which is how both Windows Terminal and Settings read it.
    fn argv(text: &str) -> Vec<String> {
        use windows::Win32::Foundation::{HLOCAL, LocalFree};
        use windows::Win32::UI::Shell::CommandLineToArgvW;
        let wide: Vec<u16> = format!("wt {text}").encode_utf16().chain([0]).collect();
        let mut count = 0;
        unsafe {
            let list = CommandLineToArgvW(windows::core::PCWSTR(wide.as_ptr()), &mut count);
            assert!(!list.is_null());
            let args = std::slice::from_raw_parts(list, count as usize).iter().skip(1).map(|p| p.to_string().unwrap()).collect();
            let _ = LocalFree(Some(HLOCAL(list.cast())));
            args
        }
    }

    /// What Windows Terminal makes of a command line: `BuildCommands` and `Commandline::AddArg` of its 1.25, written independently
    /// of `wt_commands`.
    fn terminal_reads(line: &str) -> Vec<Vec<String>> {
        let mut commands = vec![Vec::new()];
        for arg in argv(line) {
            let mut word = String::new();
            let mut before = None;
            let mut cut = false;
            for c in arg.chars() {
                if c == ';' && before != Some('\\') {
                    if !word.is_empty() {
                        commands.last_mut().unwrap().push(std::mem::take(&mut word).replace(r"\;", ";"));
                    }
                    commands.push(Vec::new());
                    cut = true;
                } else {
                    word.push(c);
                }
                before = Some(c);
            }
            if !word.is_empty() || !cut {
                commands.last_mut().unwrap().push(word.replace(r"\;", ";"));
            }
        }
        commands
    }

    fn opened(text: &str, dir: &str) -> Vec<Vec<String>> {
        terminal_reads(&command_line(&wt_custom_args(&argv(text), dir, &|| false)))
    }

    #[test]
    fn every_tab_and_pane_gets_the_folder_as_it_is_named() {
        let folders = [r"C:\work", r"C:\", r"C:\two words", r"C:\two words\", r"C:\a;b", r"C:\;b", r"C:\end;", r"C:\R&D (x86) [1]", r"C:\Iğdır 日本", r"\\server\share\", r"C:\{folder}"];
        let texts = [
            r#"-d {folder} ; split-pane -p "Git Bash" -d {folder}"#,
            r#"-d {folder}; split-pane -p "Git Bash" -d {folder}"#,
            r#"-d {folder};split-pane -p "Git Bash" -d {folder}"#,
            r#"-d {folder} ;split-pane -p "Git Bash" -d {folder}"#,
            r#"-d "{folder}" ; split-pane -p "Git Bash" -d "{folder}""#,
        ];
        for dir in folders {
            for text in texts {
                assert_eq!(opened(text, dir), [vec!["-d", dir], vec!["split-pane", "-p", "Git Bash", "-d", dir]], "{text} in {dir}");
            }
        }
    }

    #[test]
    fn the_folder_follows_windows_terminals_own_options() {
        assert_eq!(opened("-w 0 nt --title x -d {folder} pwsh -NoLogo", r"C:\w"), [["-w", "0", "nt", "--title", "x", "-d", r"C:\w", "pwsh", "-NoLogo"]]);
        assert_eq!(opened("-M ; sp -V -s .3 --startingDirectory {folder}", r"C:\w"), [vec!["-M"], vec!["sp", "-V", "-s", ".3", "--startingDirectory", r"C:\w"]]);
        assert_eq!(opened(r"-d {folder}\src", r"C:\w"), [["-d", r"C:\w\src"]]);
        assert_eq!(opened(r#"--title "a\;b" -d {folder}"#, r"C:\w"), [["--title", "a;b", "-d", r"C:\w"]], "an escaped separator stays a semicolon");
        assert_eq!(opened(r#"--title "" -d {folder}"#, r"C:\w"), [["--title", "", "-d", r"C:\w"]], "an empty value keeps its place");
    }

    /// Only the starting folder of a tab or pane is the folder.
    #[test]
    fn a_folders_name_never_gets_into_a_programs_command_line() {
        let refused = [
            "{folder}",
            "tool --open {folder}",
            "-d {folder} tool --open {folder}",
            "nt tool sub -d {folder}",
            "-M tool -d {folder}",
            "-- tool -d {folder}",
            "--unknown -d {folder}",
            "--title {folder}",
            "--startingDirectory={folder}",
            r"-d C:\x\{folder}",
            "-d {folder} ; sp tool {folder}",
        ];
        for text in refused {
            assert!(wt_folder_misplaced(&argv(text)), "{text}");
            let line = wt_custom_args(&argv(text), r"C:\the folder", &|| false);
            assert!(line.iter().enumerate().all(|(i, a)| !a.contains("the folder") || (i == 1 && line[0] == "-d")), "{text}: {line:?}");
        }
        for text in ["", "-M", "-d {folder}", r"-d {folder}\src ; sp -d {folder}"] {
            assert!(!wt_folder_misplaced(&argv(text)), "{text}");
        }
    }

    /// Issue 1091, for each tab and pane by itself.
    #[test]
    fn windows_powershells_panes_are_told_a_folder_with_square_brackets() {
        let dir = r"C:\it's [a;b]";
        let ps = super::powershell().to_string_lossy().into_owned();
        let go = r"Set-Location -LiteralPath 'C:\it''s [a;b]'";
        let told = |text: &str, default_ps: bool| -> Vec<bool> {
            let read = terminal_reads(&command_line(&wt_custom_args(&argv(text), dir, &|| default_ps)));
            read.iter().map(|command| command.ends_with(&[ps.clone(), "-NoExit".into(), "-Command".into(), go.into()])).collect()
        };
        assert_eq!(told(r#"-d {folder}; sp -p "Git Bash" -d {folder}; sp -d {folder}"#, true), [true, false, true]);
        assert_eq!(told(r#"-d {folder}; sp -p "Windows PowerShell" -d {folder}"#, false), [false, true]);
        assert_eq!(told("-d {folder} cmd ; sp -D -d {folder} ; nt --appendCommandLine -d {folder} ; nt", true), [false, false, false, false]);
        // a folder it reads right is left to the profile
        assert_eq!(opened("-d {folder}", r"C:\work"), [["-d", r"C:\work"]]);
        assert_eq!(wt_custom_args(&argv("-d {folder}"), r"C:\work", &|| panic!("asked for nothing")), ["-d", r"C:\work"]);
    }

    #[test]
    fn a_profile_becomes_the_text_to_start_from() {
        assert_eq!(wt_arguments_for(""), "-d {folder}");
        assert_eq!(wt_arguments_for("Git Bash"), r#"-p "Git Bash" -d {folder}"#);
        for name in ["Git Bash", "odd;name", r#"My "odd" one"#, r"ends in\", r"ends in \"] {
            let text = wt_arguments_for(name);
            assert!(!wt_folder_misplaced(&argv(&text)), "{text}");
            assert_eq!(opened(&text, r"C:\w"), [["-p", name, "-d", r"C:\w"]], "{text}");
        }
    }

    /// The elevated start hands over one text: every argument of up to five of the characters that matter comes back as it was.
    #[test]
    fn a_command_line_reads_back_as_the_same_arguments() {
        let mut words = vec![String::new()];
        let mut last = words.clone();
        for _ in 0..5 {
            last = last.iter().flat_map(|w| ['a', ' ', '\t', '\\', '"', ';'].map(|c| format!("{w}{c}"))).collect();
            words.extend(last.iter().cloned());
        }
        for word in words {
            let args = ["first".to_string(), word, "last".to_string()];
            assert_eq!(argv(&command_line(&args)), args, "{args:?}");
        }
    }
}

#[cfg(test)]
mod terminal_tests {
    use super::terminal_dir_args;

    #[test]
    fn terminals_that_keep_their_own_start_folder_are_told_the_folder() {
        assert_eq!(terminal_dir_args("cmder.exe", r"C:\work", false), ["/START", r"C:\work"]);
        assert_eq!(terminal_dir_args("conemu64.exe", r"C:\work", false), ["-Dir", r"C:\work"]);
        assert_eq!(terminal_dir_args("wt.exe", r"C:\work", false), ["-d", r"C:\work"]);
        assert_eq!(terminal_dir_args("rexapp.exe", r"C:\work", false), [r"C:\work"]);
        assert!(terminal_dir_args("cmd.exe", r"C:\work", false).is_empty());
    }

    /// Issue 4635: inalterm set by hand as the terminal opened Windows Terminal as administrator.
    #[test]
    fn the_administrator_row_starts_the_terminal_chosen_in_settings() {
        let dir = std::path::Path::new(r"C:\work dir");
        assert_eq!(
            super::chosen_admin_terminal(r"C:\Tools\inalterm.exe", dir),
            Some((r"C:\Tools\inalterm.exe".into(), r#"--cwd "C:\work dir""#.into()))
        );
        assert_eq!(super::chosen_admin_terminal("cmd.exe", dir).map(|(_, a)| a), Some(r#"/K cd /d "C:\work dir""#.into()));
        assert!(super::chosen_admin_terminal("", dir).is_none());
        assert!(super::chosen_admin_terminal("wt.exe", dir).is_none());
    }

    /// Issue 1091: Windows PowerShell 5.1 comes up in its own folder when it is only started in `C:\dl\[TEST]`.
    #[test]
    fn windows_powershell_is_told_a_folder_with_square_brackets_itself() {
        let go = r"Set-Location -LiteralPath 'C:\dl\[TEST]'";
        assert_eq!(terminal_dir_args("powershell.exe", r"C:\dl\[TEST]", false), ["-NoExit", "-Command", go]);
        // any other folder: started there and nothing more, as before
        assert_eq!(terminal_dir_args("powershell.exe", r"C:\dl\a`b", false), ["-NoExit"]);
        assert_eq!(terminal_dir_args("pwsh.exe", r"C:\dl\[TEST]", false), ["-NoExit"]);
        // Windows Terminal: only where its tab is Windows PowerShell
        let ps = super::powershell().to_string_lossy().into_owned();
        assert_eq!(terminal_dir_args("wt.exe", r"C:\dl\[TEST]", true), ["-d", r"C:\dl\[TEST]", ps.as_str(), "-NoExit", "-Command", go]);
        assert_eq!(terminal_dir_args("wt.exe", r"C:\dl\[TEST]", false), ["-d", r"C:\dl\[TEST]"]);
        assert_eq!(terminal_dir_args("wt.exe", r"C:\work", true), ["-d", r"C:\work"]);
        // its separator is escaped in the command as in the folder, and a quote is doubled for PowerShell
        let args = terminal_dir_args("wt.exe", r"C:\it's [a;b]", true);
        assert_eq!(args[1], r"C:\it's [a\;b]");
        assert_eq!(args[5], r"Set-Location -LiteralPath 'C:\it''s [a\;b]'");
        // the elevated line
        assert_eq!(
            super::terminal_args(std::path::Path::new(r"C:\dl\[TEST]"), "", true),
            format!(r#"-d "C:\dl\[TEST]" "{ps}" -NoExit -Command "{go}""#)
        );
        assert_eq!(super::terminal_args(std::path::Path::new(r"C:\work"), "", true), r#"-d "C:\work""#);
    }

    #[test]
    fn the_default_profile_is_read_out_of_windows_terminals_settings() {
        let text = "{\n    \"$help\": \"x\",\n    \"defaultProfile\": \"{61C54BBD-c2c6-5271-96e7-009a87ff44bf}\",\n    \"profiles\": {}\n}";
        assert!(super::wt_default_profile(text).is_some_and(|d| d.eq_ignore_ascii_case(super::WT_WINDOWS_POWERSHELL)));
        assert_eq!(super::wt_default_profile("{ \"defaultProfile\" : \"Ubuntu\" }"), Some("Ubuntu"));
        assert_eq!(super::wt_default_profile("{ \"profiles\": {} }"), None);
        assert_eq!(super::wt_default_profile("{ \"defaultProfile\": 3 }"), None);
    }
}

#[cfg(test)]
mod recent_tests {
    /// Live: one shortcut is written to this PC's recent items and taken out again. Windows leaves out files in the temporary
    /// folder, so the file stands beside the test program.
    #[test]
    #[ignore = "writes one entry to this PC's recent items and removes it again"]
    fn a_noted_file_is_one_of_windows_recent_items() {
        let dir = std::env::current_exe().unwrap().parent().unwrap().join("rf-recent-probe");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("rf-recent-probe-341.txt");
        std::fs::write(&file, "probe").unwrap();
        let link = crate::dock::startrecent::recent_dir().unwrap().join("rf-recent-probe-341.txt.lnk");
        let _ = std::fs::remove_file(&link);
        super::note_recent(&file);
        let t = std::time::Instant::now();
        while !link.exists() && t.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let there = link.exists();
        let _ = std::fs::remove_file(&link);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(there, "no shortcut in the recent items after {:?}", t.elapsed());
    }
}
