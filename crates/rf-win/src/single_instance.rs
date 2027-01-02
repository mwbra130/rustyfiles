//! Single-instance plumbing: the first process owns a named mutex and serves a named pipe;
//! later launches forward their arguments (paths) through the pipe and exit.

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, ERROR_PIPE_BUSY, GENERIC_WRITE, GetLastError, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_INBOUND, ReadFile, WriteFile,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES,
    PIPE_WAIT, WaitNamedPipeW,
};
use windows::Win32::System::Threading::{CreateMutexW, INFINITE, OpenMutexW, ReleaseMutex, SYNCHRONIZATION_SYNCHRONIZE, WaitForSingleObject};
use windows::core::PCWSTR;

use crate::wide::wide;

/// Groups whose names carry the session number as well. The mutex is in the `Local\` namespace, which is per session already, but a
/// named PIPE lives in one namespace for the whole machine: two sessions of one user name (the console and a remote one, fast user
/// switching) would find each other's pipe, and a second `--dock` or `--shell` in session 2 would greet (and a `stop` would end) the
/// first one in session 1. The shell host is the one group that must be right here, because it can be somebody's whole desktop; the
/// others keep their names so that a copy of rustyfiles from before this change is still found by a newer one.
///
/// The FIRST interactive session (0 and 1: the console of a single-user PC) keeps the name it always had, with no session in it, for
/// the same reason: after an update the old main app that is still running sends `stop`, `reload` and `ping` to the name it knows, and
/// a dock that listens under a new one would be deaf to it (and a second dock would be started beside it). Two sessions can still not
/// meet, because every other session carries its number.
const SESSION_SCOPED: &[&str] = &["rustyfiles-dock"];

/// The sessions that keep the old, session-less names of the scoped groups.
const LEGACY_SESSIONS: u32 = 1;

/// The Windows session this process lives in (0 for the services session, 1 for the console on a single-user PC). 0 when it cannot be read.
pub fn session_id() -> u32 {
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows::Win32::System::Threading::GetCurrentProcessId;
    let mut id = 0u32;
    if unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut id) }.is_ok() { id } else { 0 }
}

/// (kilit adı, boru adı) bir uygulama için: rustyfiles ve DirectLook ayrı örnek gruplarıdır.
pub(crate) fn names_for(app: &str) -> (String, String) {
    names_in_session(app, session_id())
}

/// [`names_for`] for a given session (the tests need to ask for another one).
fn names_in_session(app: &str, session: u32) -> (String, String) {
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "user".into());
    // A separate settings folder (tests, portable copies) is a separate instance group:
    // its second launch must not land in the user's everyday window. A portable copy has its own folder without the variable
    // (discussion 1208: started while the installed rustyfiles ran, it opened in the installed one's window).
    let dir = std::env::var_os("RUSTYFILES_CONFIG_DIR").or_else(|| crate::portable::data_dir().map(|d| d.into_os_string()));
    let suffix = match dir {
        Some(dir) => {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            dir.to_string_lossy().to_lowercase().hash(&mut h);
            format!("-{:08x}", h.finish() as u32)
        }
        None => String::new(),
    };
    let session = if SESSION_SCOPED.contains(&app) && session > LEGACY_SESSIONS { format!("-s{session}") } else { String::new() };
    (format!("Local\\{app}-{user}{suffix}{session}"), format!(r"\\.\pipe\{app}-{user}{suffix}{session}"))
}

pub enum Role {
    /// We are the first instance. Keep the guard alive for the process lifetime.
    Primary(InstanceGuard),
    /// Another instance is running and received our message.
    Forwarded,
}

pub struct InstanceGuard {
    pub(crate) handle: HANDLE,
    /// True when this process created the mutex itself (sole primary); false when it fell back
    /// beside an unreachable, elevated, or unresponsive primary instance.
    pub(crate) owned: bool,
}
impl InstanceGuard {
    pub(crate) fn owned(handle: HANDLE) -> Self {
        Self { handle, owned: true }
    }

    pub(crate) fn fallback(handle: HANDLE) -> Self {
        Self { handle, owned: false }
    }

    /// Whether this process actually owns the primary single-instance slot.
    pub fn is_owner(&self) -> bool {
        self.owned
    }
}
unsafe impl Send for InstanceGuard {}
impl Drop for InstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

/// A sign that another program of the bundle can see and wait on: "`what` is there now". A named mutex that the thread which made it
/// owns for as long as it keeps this guard, so the other side learns that it is gone on a release and on the owner's death alike (a
/// quit, a crash, a kill), without asking again and again. Made and dropped on the same thread (a mutex belongs to a thread).
pub struct Presence(HANDLE);
impl Drop for Presence {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

fn presence_name(what: &str) -> Vec<u16> {
    wide(&format!("{}-here", names_for(what).0))
}

/// Says "`what` is there" until the guard is dropped. `None` when the sign could not be made ours.
pub fn announce(what: &str) -> Option<Presence> {
    let w = presence_name(what);
    unsafe {
        let h = CreateMutexW(None, true, PCWSTR(w.as_ptr())).ok()?;
        // (it was there already: a waiter of the last one holds it for a moment before letting go; ours once that is done)
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let got = WaitForSingleObject(h, 1000);
            if got != WAIT_OBJECT_0 && got != WAIT_ABANDONED {
                let _ = CloseHandle(h);
                return None;
            }
        }
        Some(Presence(h))
    }
}

/// Is `what` announced (see [`announce`]) at this moment?
pub fn is_announced(what: &str) -> bool {
    let w = presence_name(what);
    unsafe {
        match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(w.as_ptr())) {
            Ok(h) => {
                let _ = CloseHandle(h);
                true
            }
            Err(_) => false,
        }
    }
}

/// The instance of `app` runs with higher rights than this process (it was started as administrator, this one was not): its mutex
/// is there but this process may not open it, and its pipe refuses this process as well. Such a launch used to run as a second first
/// instance and leave its main process and DirectLook behind (issue 1732).
///
/// The mutex alone did not tell it on a reporter's PC (issue 1732, 1.2.0): the elevated tree came from the logon task, and a normal
/// launch beside it still became a second instance, with no "refused" from the mutex. [`elevated_copy_runs`] looks at the processes.
pub fn runs_elevated_elsewhere(app: &str) -> bool {
    let (mutex_name, _) = names_for(app);
    let w = wide(&mutex_name);
    let refused = unsafe {
        match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(w.as_ptr())) {
            Ok(h) => {
                let _ = CloseHandle(h);
                false
            }
            Err(e) => e.code() == windows::Win32::Foundation::ERROR_ACCESS_DENIED.to_hresult(),
        }
    };
    refused
}

/// Another `rustyfiles.exe` of this very program, in this session, runs elevated while this process does not. A scan of the process
/// list: asked only when the hand-over found nobody to talk to.
pub fn elevated_copy_runs() -> bool {
    !elevation_of(None).unwrap_or(false) && same_program_runs_elevated()
}

/// Whether the window in front belongs to a process the keyboard hook of this one gets no keys from: elevated while this process is
/// not, or one whose token this process may not read (a protected process). No window in front (the secure desktop) is not counted.
pub fn front_out_of_reach() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    static ME_ELEVATED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ME_ELEVATED.get_or_init(|| elevation_of(None).unwrap_or(false)) {
        return false;
    }
    // SAFETY: plain queries of the window in front.
    let (hwnd, pid) = unsafe {
        let front = GetForegroundWindow();
        if front.0.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(front, Some(&mut pid));
        (front.0 as isize, pid)
    };
    if pid == 0 || pid == std::process::id() {
        return false;
    }
    // Asked every heartbeat beat, and a process's elevation cannot change: the answer for the same window and process is
    // kept, so the process and its token are opened once per foreground change, not four times a second. The pair is the
    // key, as in the winkey remote cache; a stronger key would mean opening the process, which is the cost being saved.
    static FRONT: std::sync::Mutex<Option<(isize, u32, bool)>> = std::sync::Mutex::new(None);
    match FRONT.lock() {
        Ok(mut cache) => front_answer(&mut cache, hwnd, pid, || elevation_of(Some(pid)).unwrap_or(true)),
        Err(_) => elevation_of(Some(pid)).unwrap_or(true),
    }
}

/// The kept answer for `(hwnd, pid)`, asking only when the window in front changed. Pure.
fn front_answer(cache: &mut Option<(isize, u32, bool)>, hwnd: isize, pid: u32, ask: impl FnOnce() -> bool) -> bool {
    if let Some((known_hwnd, known_pid, answer)) = *cache {
        if known_hwnd == hwnd && known_pid == pid {
            return answer;
        }
    }
    let answer = ask();
    *cache = Some((hwnd, pid, answer));
    answer
}

/// Whether the process `pid` (this one for `None`) runs elevated: `None` when its token cannot be read.
fn elevation_of(pid: Option<u32>) -> Option<bool> {
    use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};
    // SAFETY: plain queries; every handle opened here is closed here.
    unsafe {
        let process = match pid {
            None => GetCurrentProcess(),
            Some(p) => OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, p).ok()?,
        };
        let mut token = HANDLE::default();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token).is_ok();
        if pid.is_some() {
            let _ = CloseHandle(process);
        }
        if !opened {
            return None;
        }
        let mut e = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(token, TokenElevation, Some(&mut e as *mut _ as *mut _), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut len);
        let _ = CloseHandle(token);
        ok.ok().map(|_| e.TokenIsElevated != 0)
    }
}

/// Whether the process serving the pipe `h` runs as this account. Pipe names are one namespace for the whole PC, so another account
/// signed in at the same time could take one of these names first and receive what is sent to it: the folders and arguments of a
/// start, the Dock's search answers (a private security report, 2026-12-15). The server's token names its account. An elevated
/// rustyfiles' token may not be readable from a normal process (see [`same_program_runs_elevated`]); then the server must run a
/// program file from this program's own folder, in this session. What cannot be told is no.
pub(crate) fn server_is_this_user(h: HANDLE) -> bool {
    use windows::Win32::System::Pipes::GetNamedPipeServerProcessId;
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows::Win32::System::Threading::{
        GetCurrentProcessId, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    use windows::Win32::Security::TOKEN_QUERY;
    // SAFETY: plain queries; every handle opened here is closed here
    unsafe {
        let mut pid = 0u32;
        if GetNamedPipeServerProcessId(h, &mut pid).is_err() || pid == 0 {
            return false;
        }
        if pid == GetCurrentProcessId() {
            return true;
        }
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut token = HANDLE::default();
        let theirs = if OpenProcessToken(process, TOKEN_QUERY, &mut token).is_ok() {
            let sid = crate::dock::startuser::sid_of_token(token);
            let _ = CloseHandle(token);
            sid
        } else {
            None
        };
        let answer = match (theirs, crate::dock::startuser::current_sid()) {
            (Some(theirs), Some(mine)) => theirs.eq_ignore_ascii_case(&mine),
            (None, Some(_)) => {
                let mut buf = [0u16; 1024];
                let mut len = buf.len() as u32;
                let image = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len)
                    .is_ok()
                    .then(|| std::path::PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])));
                let mut s = u32::MAX;
                let same_session = ProcessIdToSessionId(pid, &mut s).is_ok() && s == session_id();
                let folder = |p: &std::path::Path| p.parent().map(|d| d.to_string_lossy().to_lowercase());
                let same_folder = match (image, std::env::current_exe().ok()) {
                    (Some(theirs), Some(mine)) => folder(&theirs).is_some() && folder(&theirs) == folder(&mine),
                    _ => false,
                };
                same_session && same_folder
            }
            _ => false,
        };
        let _ = CloseHandle(process);
        if !answer {
            log::warn!("pipe: the process {pid} serving a rustyfiles pipe is not this account's; nothing was sent to it");
        }
        answer
    }
}

/// Another process of this very program file, in this session, that runs elevated (or whose token this process may not read).
fn same_program_runs_elevated() -> bool {
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows::Win32::System::Threading::{GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    let Ok(me) = std::env::current_exe() else { return false };
    let Some(my_name) = me.file_name().map(|n| n.to_string_lossy().to_lowercase()) else { return false };
    let image_of = |pid: u32| -> Option<std::path::PathBuf> {
        // SAFETY: the handle is closed before returning
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
            let _ = CloseHandle(h);
            ok.then(|| std::path::PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
        }
    };
    // SAFETY: a snapshot of the process list, closed at the end
    unsafe {
        let mine = GetCurrentProcessId();
        let mut session = 0u32;
        let _ = ProcessIdToSessionId(mine, &mut session);
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return false };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = false;
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more && !found {
            let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            let pid = e.th32ProcessID;
            if pid != mine && String::from_utf16_lossy(&e.szExeFile[..n]).to_lowercase() == my_name {
                let mut s = u32::MAX;
                let same_session = ProcessIdToSessionId(pid, &mut s).is_ok() && s == session;
                let same_file = image_of(pid).is_some_and(|p| p.to_string_lossy().eq_ignore_ascii_case(&me.to_string_lossy()));
                found = same_session && same_file && elevation_of(Some(pid)).unwrap_or(true);
            }
            more = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        found
    }
}

/// A plain Windows message box with an OK button: for the few words said before any window of the app exists.
pub fn notice(title: &str, text: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_OK, MessageBoxW};
    let (t, x) = (wide(title), wide(text));
    unsafe {
        let _ = MessageBoxW(None, PCWSTR(x.as_ptr()), PCWSTR(t.as_ptr()), MB_OK | MB_ICONINFORMATION);
    }
}

/// Blocks until the announcement of `what` is taken back or its owner is gone. `false` at once when nothing is announced.
pub fn wait_until_gone(what: &str) -> bool {
    let w = presence_name(what);
    unsafe {
        let Ok(h) = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(w.as_ptr())) else { return false };
        let got = WaitForSingleObject(h, INFINITE);
        if got == WAIT_OBJECT_0 || got == WAIT_ABANDONED {
            let _ = ReleaseMutex(h);
        }
        let _ = CloseHandle(h);
        true
    }
}

/// Blocks until the process `pid` has ended. `false` at once when it cannot be opened (already gone, or not ours to wait for).
pub fn wait_for_process(pid: u32) -> bool {
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else { return false };
        let _ = WaitForSingleObject(h, INFINITE);
        let _ = CloseHandle(h);
        true
    }
}

/// Decides the role. `message` is sent to the primary when one exists ("" = just focus a new window/tab).
pub fn acquire(message: &str) -> Role {
    acquire_app(&instance_name(), message)
}

/// "rustyfiles", or "rustyfiles-NAME" with `RUSTYFILES_INSTANCE=NAME`: a copy that is a single
/// instance of its own (the speed test's "already running" copy) and never forwards to, or
/// receives from, the user's.
pub fn instance_name() -> String {
    match std::env::var("RUSTYFILES_INSTANCE") {
        Ok(n) if !n.is_empty() => format!("rustyfiles-{n}"),
        _ => "rustyfiles".to_string(),
    }
}

/// [`acquire`] for another application of the bundle (e.g. "directlook").
pub fn acquire_app(app: &str, message: &str) -> Role {
    let (mutex_name, pipe_name) = names_for(app);
    let w = wide(&mutex_name);
    let handle = unsafe { CreateMutexW(None, false, PCWSTR(w.as_ptr())) };
    let exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    match handle {
        Ok(h) if !exists => Role::Primary(InstanceGuard::owned(h)),
        Ok(h) => {
            // Primary may still be starting its pipe: retry briefly.
            for _ in 0..40 {
                if send(&pipe_name, message) {
                    unsafe {
                        let _ = CloseHandle(h);
                    }
                    return Role::Forwarded;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            // Primary unresponsive (hung or exiting): run on our own.
            Role::Primary(InstanceGuard::fallback(h))
        }
        Err(_) => Role::Primary(InstanceGuard::fallback(HANDLE::default())),
    }
}

/// Sends `message` to the running instance of `app` (false if none answers). Never waits long: a pipe that does not exist is
/// answered at once, and one whose every instance is taken at this moment is waited for, at most [`BUSY_TRIES`] times
/// [`BUSY_WAIT_MS`].
pub fn send_to(app: &str, message: &str) -> bool {
    send(&names_for(app).1, message)
}

/// How long one wait for a free instance of a busy pipe may take, and how many such waits a send makes.
const BUSY_WAIT_MS: u32 = 200;
const BUSY_TRIES: u32 = 5;

fn send(pipe: &str, message: &str) -> bool {
    let w = wide(pipe);
    unsafe {
        // A BUSY PIPE IS NOT AN ABSENT ONE. The server accepts a client on the one instance that listens and makes the next
        // instance after that, so a message that follows another at once finds every instance taken (`ERROR_PIPE_BUSY`). That
        // used to be read as "nobody there" and the message was dropped: the main app asks the dock "ping" and then tells it
        // "stop", and the stop was the one that got lost (issue 18: the Dock switch went off and the dock stayed; measured with
        // the test below, 199 of 200 such pairs lost a message). The pipe's own wait is for exactly this.
        let mut tries = 0;
        let h = loop {
            match CreateFileW(PCWSTR(w.as_ptr()), GENERIC_WRITE.0, FILE_SHARE_NONE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None) {
                Ok(h) => break h,
                Err(e) if e.code() == ERROR_PIPE_BUSY.to_hresult() && tries < BUSY_TRIES => {
                    tries += 1;
                    // (returns as soon as an instance listens; an error when none came in the time, and then the next try says so)
                    let _ = WaitNamedPipeW(PCWSTR(w.as_ptr()), BUSY_WAIT_MS);
                }
                Err(_) => return false,
            }
        };
        if !server_is_this_user(h) {
            let _ = CloseHandle(h);
            return false;
        }
        let mut bytes = message.as_bytes().to_vec();
        bytes.push(b'\n');
        let ok = WriteFile(h, Some(&bytes), None, None).is_ok();
        let _ = CloseHandle(h);
        ok
    }
}

/// Serves the pipe on a background thread; each received line is passed to `on_message`.
pub fn serve(on_message: impl Fn(String) + Send + Sync + 'static) {
    // the pipe of the group the mutex was taken in (`acquire` uses `instance_name`): with RUSTYFILES_INSTANCE set, a copy used to
    // take the mutex of its own group and serve the pipe of the user's everyday one
    serve_app(&instance_name(), on_message)
}

/// [`serve`] for another application of the bundle.
pub fn serve_app(app: &str, on_message: impl Fn(String) + Send + Sync + 'static) {
    let on_message = std::sync::Arc::new(on_message);
    let (_, pipe_name) = names_for(app);
    std::thread::Builder::new()
        .name("rf-instance-pipe".into())
        .spawn(move || {
            let w = wide(&pipe_name);
            let make = |first: bool| unsafe {
                let access = if first { PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE } else { PIPE_ACCESS_INBOUND };
                CreateNamedPipeW(
                    PCWSTR(w.as_ptr()),
                    access,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_UNLIMITED_INSTANCES,
                    0,
                    64 * 1024,
                    0,
                    None,
                )
            };
            let mut listening = make(true);
            // (the first instance is refused while a pipe of this name still exists: a copy that just ended, on a restart or an
            // update, can hold its pipe for a moment after its mutex is free. Waiting it out keeps this copy reachable; giving up
            // at once would leave it with no pipe for the rest of its life, so every later start would open a new copy.)
            for _ in 0..30 {
                if !listening.is_invalid() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
                listening = make(true);
            }
            loop {
                let pipe = listening;
                if pipe.is_invalid() {
                    log::warn!("single instance pipe failed");
                    return;
                }
                unsafe {
                    let _ = ConnectNamedPipe(pipe, None);
                }
                // The NEXT instance is made before this client is served: while this one is read and closed there is always a pipe
                // of this name (busy for a moment, which a sender waits out; never gone, which a sender takes for "nobody there").
                listening = make(false);
                // Read each client on its own thread so a stalled client can't block the next one.
                let raw = pipe.0 as isize;
                let cb = on_message.clone();
                std::thread::spawn(move || unsafe {
                    let pipe = HANDLE(raw as *mut _);
                    let mut buf = vec![0u8; 16 * 1024];
                    let mut total = Vec::new();
                    loop {
                        let mut n = 0u32;
                        if ReadFile(pipe, Some(&mut buf), Some(&mut n), None).is_err() || n == 0 {
                            break;
                        }
                        total.extend_from_slice(&buf[..n as usize]);
                        if total.len() > 64 * 1024 {
                            break;
                        }
                    }
                    let _ = DisconnectNamedPipe(pipe);
                    let _ = CloseHandle(pipe);
                    for line in String::from_utf8_lossy(&total).lines() {
                        cb(line.to_string());
                    }
                });
            }
        })
        .ok();
}

#[cfg(test)]
mod app_tests {
    use super::*;

    #[test]
    fn apps_have_separate_names() {
        let (m1, p1) = names_for("rustyfiles");
        let (m2, p2) = names_for("directlook");
        assert_ne!(m1, m2);
        assert_ne!(p1, p2);
        assert!(p2.contains("directlook"));
    }

    #[test]
    fn the_shell_host_group_is_told_apart_by_session_and_the_others_are_not() {
        let (m1, p1) = names_in_session("rustyfiles-dock", 1);
        let (m2, p2) = names_in_session("rustyfiles-dock", 2);
        let (m3, p3) = names_in_session("rustyfiles-dock", 3);
        assert_ne!(p1, p2, "a pipe is machine-wide: it must carry the session");
        assert_ne!(p2, p3);
        assert_ne!(m1, m2);
        assert_ne!(m2, m3);
        assert!(m1.starts_with("Local\\"), "the mutex stays in the per-session namespace");
        // the console session keeps the name an older copy computes, so that an old main app still reaches a newer dock
        assert_eq!(names_in_session("rustyfiles-dock", 0), (m1.clone(), p1.clone()));
        assert!(!p1.contains("-s1"), "{p1}");
        // the same session, the same name: a second --dock or --shell finds the first
        assert_eq!(names_in_session("rustyfiles-dock", 1), (m1, p1));
        // the main app and DirectLook keep the names older copies know
        assert_eq!(names_in_session("rustyfiles", 1), names_in_session("rustyfiles", 2));
        assert_eq!(names_in_session("directlook", 1), names_in_session("directlook", 5));
        assert!(session_id() < 1_000_000);
    }

    #[test]
    fn send_reaches_a_serving_app_and_fails_without_one() {
        let app = format!("rf-test-{}", std::process::id());
        assert!(!send_to(&app, "yok"));
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        serve_app(&app, move |m| {
            let _ = tx.lock().unwrap().send(m);
        });
        let t = std::time::Instant::now();
        while !send_to(&app, "merhaba") {
            assert!(t.elapsed().as_secs() < 3, "pipe never came up");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(3)).unwrap(), "merhaba");
    }

    /// Issue 18: the main app asks the dock "are you there?" and, when it is, tells it "stop" right after. The server takes one
    /// client and only then makes the pipe for the next, so the second message found every pipe busy and was dropped: the switch
    /// went off and the dock stayed. Every message of a quick run must arrive.
    #[test]
    fn messages_sent_one_right_after_the_other_all_arrive() {
        let app = format!("rf-test-burst-{}", std::process::id());
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        serve_app(&app, move |m| {
            let _ = tx.lock().unwrap().send(m);
        });
        let t = std::time::Instant::now();
        while !send_to(&app, "up") {
            assert!(t.elapsed().as_secs() < 3, "pipe never came up");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        let mut refused = 0;
        for i in 0..200 {
            // (a ping and a stop, as `sync_process` sends them)
            if !send_to(&app, "ping") || !send_to(&app, &format!("stop {i}")) {
                refused += 1;
            }
        }
        assert_eq!(refused, 0, "a message that follows another at once must not be lost");
        let mut got = 0;
        while let Ok(m) = rx.recv_timeout(std::time::Duration::from_secs(2)) {
            got += usize::from(m.starts_with("stop "));
            if got == 200 {
                break;
            }
        }
        assert_eq!(got, 200);
    }

    #[test]
    fn a_presence_is_seen_and_its_end_is_waited_for() {
        let what = format!("rf-test-here-{}", std::process::id());
        assert!(!is_announced(&what));
        assert!(!wait_until_gone(&what), "nothing announced: no wait");
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let (up, is_up) = std::sync::mpsc::channel::<()>();
        // (a mutex belongs to its thread: the owner is a thread of its own, as the app's main thread is)
        let owner = {
            let what = what.clone();
            std::thread::spawn(move || {
                let here = announce(&what).expect("announced");
                up.send(()).unwrap();
                wait.recv().unwrap();
                drop(here);
            })
        };
        is_up.recv().unwrap();
        assert!(is_announced(&what));
        let waiter = {
            let what = what.clone();
            std::thread::spawn(move || {
                let t = std::time::Instant::now();
                assert!(wait_until_gone(&what));
                t.elapsed()
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert!(!waiter.is_finished(), "it waits while the owner keeps the sign");
        go.send(()).unwrap();
        owner.join().unwrap();
        assert!(waiter.join().unwrap() >= std::time::Duration::from_millis(100));
        assert!(!is_announced(&what));
        // an owner that dies without taking the sign back is an end too
        let dies = {
            let what = what.clone();
            std::thread::spawn(move || std::mem::forget(announce(&what).expect("announced again")))
        };
        dies.join().unwrap();
        assert!(wait_until_gone(&what));
    }

    #[test]
    fn the_front_answer_is_asked_once_per_window_and_process() {
        use std::cell::Cell;
        let mut cache = None;
        let asks = Cell::new(0);
        assert!(front_answer(&mut cache, 10, 100, || { asks.set(asks.get() + 1); true }));
        assert!(front_answer(&mut cache, 10, 100, || { asks.set(asks.get() + 1); false }), "the same window and process: the kept answer");
        assert_eq!(asks.get(), 1);
        assert!(!front_answer(&mut cache, 11, 100, || { asks.set(asks.get() + 1); false }), "another window is asked afresh");
        assert!(front_answer(&mut cache, 11, 101, || { asks.set(asks.get() + 1); true }), "another process is asked afresh");
        assert_eq!(asks.get(), 3);
    }
}
