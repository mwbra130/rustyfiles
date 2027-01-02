//! Finds the shell extension that keeps a right-click menu waiting, and leaves that one out.
//!
//! WHY (issue 6238): Windows asks every installed menu extension one after another inside ONE call (`GetUIObjectOf` and
//! `QueryContextMenu`). When one of them never answers, the call never returns: the commands of all the others were missing too, the
//! classic menu did not open at all, and the log only said that the menu thread was busy. The reporter found theirs by switching
//! extensions off one at a time (Adobe Acrobat's `ContextMenuShim64.dll`).
//!
//! So a menu that is still being built after [`SLOW`] has its extensions asked one by one, each in a process of its own ([`ARG`]).
//! WHY not on a thread here, as in 1.3.5 (Discord, 2026-12-28): the menu is still being built meanwhile, so an extension was in use
//! twice at once, and its DLL may be made for one thread only. Two checks in a user's log, and both times rustyfiles was gone within
//! three seconds, with an access violation in ntdll. What an extension does to a process of its own touches nothing here. The one that
//! does not answer within [`ANSWER`] is named in the log and left out of the menus from then on, until it answers after all or
//! rustyfiles is started again (nothing is kept on disk: a slow disk once must not hide a program's commands for good). Leaving one
//! out takes no setting of Windows and touches no other program: a thread of ours that builds menus registers a class object of its
//! own for that extension (`CoRegisterClassObject`), COM gives the shell that one, it makes nothing, and the shell goes on with the
//! next extension.
//!
//! Windows 11's packaged commands (`crate::pkgverbs`) are asked by us, one after another and before the classic menu, so there the one
//! that hangs is known at once: it is left out after [`SLOW`], and back in when it answers after all. (The same reporter's second one
//! hid the commands for pictures only.)
//!
//! Windows' own extensions are not asked, and nothing is left out when Windows' own does not answer either: then it is not one
//! extension that hangs.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use windows::Win32::Foundation::CLASS_E_CLASSNOTAVAILABLE;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoRegisterClassObject, CoRevokeClassObject, IClassFactory, IClassFactory_Impl, REGCLS_MULTIPLEUSE};
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::UI::Shell::{CMF_NORMAL, IContextMenu, IExplorerCommand, IExplorerCommandState, IShellExtInit};
use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu};
use windows::core::{BOOL, GUID, IUnknown, Interface, Ref, implement};

use crate::ctxmenu::ShellTarget;

/// A menu still being built after this long has its extensions asked one by one.
const SLOW: Duration = Duration::from_secs(2);
/// An extension asked alone that has not answered after this long is left out.
const ANSWER: Duration = Duration::from_secs(4);
/// The process that asks one is ended after this long (until then a late answer still counts).
#[cfg_attr(test, allow(dead_code))]
const GIVE_UP: Duration = Duration::from_secs(60);
/// The extensions are not asked again sooner than this after the last time.
const AGAIN: Duration = Duration::from_secs(60);
/// "Copy as path", Windows' own: asked first, to tell one hanging extension from a shell that answers nobody.
const WINDOWS_OWN: GUID = GUID::from_u128(0xf3d06e7c_1e45_4a26_847e_f9fcdee59be0);

/// One menu extension, as the registry has it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Extension {
    clsid: GUID,
    /// What it is registered as ("Adobe.Acrobat.ContextMenu"), for the log.
    name: String,
    dll: String,
}

/// The extensions left out of the menus now.
static LEFT_OUT: Mutex<Vec<GUID>> = Mutex::new(Vec::new());

thread_local! {
    /// The class objects this thread registered in place of the ones left out: (extension, COM's cookie).
    static STAND_INS: std::cell::RefCell<Vec<(GUID, u32)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Stands in for an extension that is left out: it makes no object.
#[implement(IClassFactory)]
struct Nothing;

impl IClassFactory_Impl for Nothing_Impl {
    fn CreateInstance(&self, _outer: Ref<'_, IUnknown>, _iid: *const GUID, object: *mut *mut core::ffi::c_void) -> windows::core::Result<()> {
        #[cfg(test)]
        tests::hang_if_asked();
        if !object.is_null() {
            unsafe { *object = std::ptr::null_mut() };
        }
        Err(CLASS_E_CLASSNOTAVAILABLE.into())
    }

    fn LockServer(&self, _lock: BOOL) -> windows::core::Result<()> {
        Ok(())
    }
}

fn stand_in(clsid: &GUID) -> windows::core::Result<u32> {
    let factory: IClassFactory = Nothing.into();
    unsafe { CoRegisterClassObject(clsid, &factory, CLSCTX_INPROC_SERVER, REGCLS_MULTIPLEUSE) }
}

/// Brings this thread's stand-ins in line with [`LEFT_OUT`]. A class object counts on the thread that registered it only, so every
/// thread that builds a menu does this first.
fn leave_out() {
    let wanted = LEFT_OUT.lock().clone();
    STAND_INS.with(|s| {
        let mut s = s.borrow_mut();
        s.retain(|(clsid, cookie)| {
            let keep = wanted.contains(clsid);
            if !keep {
                let _ = unsafe { CoRevokeClassObject(*cookie) };
            }
            keep
        });
        for clsid in wanted {
            if !s.iter().any(|(c, _)| *c == clsid) {
                match stand_in(&clsid) {
                    Ok(cookie) => s.push((clsid, cookie)),
                    Err(e) => log::warn!("menus: {{{clsid:?}}} cannot be left out: {e}"),
                }
            }
        }
    });
}

/// What is being waited for.
enum What {
    /// Windows, for a whole classic menu.
    Menu(ShellTarget),
    /// One packaged command: its class and the package it is from.
    Command(GUID, String),
}

enum Say {
    Begin(u64, What),
    End(u64),
}

/// A menu being built or a command being asked; dropped when the answer is there.
pub struct Watch(u64);

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = watcher().send(Say::End(self.0));
    }
}

/// Call on the thread that builds the menu, right before Windows is asked for it.
pub fn watch(target: &ShellTarget) -> Watch {
    leave_out();
    begin(What::Menu(target.clone()))
}

/// Call right before the packaged command `clsid` of `package` is asked for what it shows.
pub fn watch_command(clsid: &GUID, package: &str) -> Watch {
    begin(What::Command(*clsid, package.to_string()))
}

/// Whether the command or extension `clsid` did not answer and is left out of the menus.
pub fn is_left_out(clsid: &GUID) -> bool {
    LEFT_OUT.lock().contains(clsid)
}

fn begin(what: What) -> Watch {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let _ = watcher().send(Say::Begin(id, what));
    Watch(id)
}

/// The one thread that times the menus.
fn watcher() -> Sender<Say> {
    static WATCHER: OnceLock<Sender<Say>> = OnceLock::new();
    WATCHER
        .get_or_init(|| {
            let (tx, rx) = channel::<Say>();
            let started = std::thread::Builder::new().name("rf-menu-watch".into()).spawn(move || {
                let mut open: Vec<(u64, Instant, What)> = Vec::new();
                // the packaged commands left out while they are still being asked
                let mut silent: Vec<(u64, GUID, String)> = Vec::new();
                let mut last: Option<Instant> = None;
                loop {
                    let next = match open.first() {
                        Some((_, since, _)) => rx.recv_timeout(SLOW.saturating_sub(since.elapsed())),
                        None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                    };
                    match next {
                        Ok(Say::Begin(id, what)) => open.push((id, Instant::now(), what)),
                        Ok(Say::End(id)) => {
                            open.retain(|(i, ..)| *i != id);
                            if let Some(k) = silent.iter().position(|(i, ..)| *i == id) {
                                let (_, clsid, package) = silent.remove(k);
                                LEFT_OUT.lock().retain(|c| *c != clsid);
                                log::warn!("menus: the packaged command of {package} answered after all and is back in the menus");
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => match open.remove(0) {
                            (id, _, What::Command(clsid, package)) => {
                                log::warn!("menus: the packaged command {{{clsid:?}}} of {package} does not answer and is left out of the menus until rustyfiles is started again");
                                let mut out = LEFT_OUT.lock();
                                if !out.contains(&clsid) {
                                    out.push(clsid);
                                }
                                silent.push((id, clsid, package));
                            }
                            (_, _, What::Menu(target)) => {
                                if last.is_none_or(|t| t.elapsed() >= AGAIN) {
                                    look_for_the_one(&target);
                                    last = Some(Instant::now());
                                }
                            }
                        },
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
            });
            if let Err(e) = started {
                log::warn!("menus: no thread to time them: {e}");
            }
            tx
        })
        .clone()
}

/// Asks the extensions of `target`'s menu one by one and leaves out those that do not answer.
fn look_for_the_one(target: &ShellTarget) {
    let left_out = LEFT_OUT.lock().clone();
    let asked: Vec<Extension> = extensions(target).into_iter().filter(|x| !left_out.contains(&x.clsid)).collect();
    if asked.is_empty() {
        return;
    }
    log::warn!("menus: Windows has been building a menu for over {} s; asking its {} extensions one by one", SLOW.as_secs(), asked.len());
    let target = target.clone();
    let hung = silent(&asked, ANSWER, move |clsid| ask_apart(clsid, &target));
    if hung.is_empty() {
        log::warn!("menus: every extension answered when asked alone");
    }
}

/// The argument of the process that asks one extension: `rustyfiles.exe --menu-ask <class id> <items|one|background|desktop> <path>…`.
pub const ARG: &str = "--menu-ask";

/// The most items named to that process (a command line has an end; an extension that hangs does so for a few as well).
const MOST_ITEMS: usize = 16;

/// Asks one extension in a process of its own and waits for it. False when it gave no answer until [`GIVE_UP`].
#[cfg(not(test))]
fn ask_apart(clsid: &GUID, target: &ShellTarget) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // (only the file manager's exe knows the argument; without a process to ask in, nothing is found out and nothing left out)
    let Some(exe) = std::env::current_exe().ok().filter(|e| e.file_name().is_some_and(|n| n.eq_ignore_ascii_case("rustyfiles.exe"))) else { return true };
    let (kind, paths) = named_target(target);
    let child = std::process::Command::new(exe)
        .arg(ARG)
        .arg(format!("{{{clsid:?}}}"))
        .arg(kind)
        .args(paths)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    match child {
        Ok(child) => answered(child, clsid, GIVE_UP),
        Err(e) => {
            log::warn!("menus: no process to ask {{{clsid:?}}} in: {e}");
            true
        }
    }
}

/// (the tests play a hanging extension on a thread: a test program has no process to ask in)
#[cfg(test)]
fn ask_apart(clsid: &GUID, target: &ShellTarget) -> bool {
    ask(clsid, target);
    true
}

/// Waits for the process that asks `clsid`. One that crashed is an answer: it does not hang, and the log names it.
fn answered(mut child: std::process::Child, clsid: &GUID, limit: Duration) -> bool {
    let until = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    log::warn!("menus: asking {{{clsid:?}}} alone ended its process ({status})");
                }
                return true;
            }
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(15)),
            Ok(None) => {
                let _ = child.kill();
                return false;
            }
            Err(_) => return true,
        }
    }
}

/// `target` as the arguments of [`ARG`].
fn named_target(target: &ShellTarget) -> (&'static str, Vec<PathBuf>) {
    match target {
        ShellTarget::Items(items) => ("items", items.iter().take(MOST_ITEMS).cloned().collect()),
        ShellTarget::One(item) => ("one", vec![item.clone()]),
        ShellTarget::Background(dir) => ("background", vec![dir.clone()]),
        ShellTarget::Desktop(dir) => ("desktop", vec![dir.clone()]),
    }
}

/// The class id and the target from the arguments after [`ARG`].
fn asked_for(mut args: impl Iterator<Item = std::ffi::OsString>) -> Option<(GUID, ShellTarget)> {
    let clsid = class_id(args.next()?.to_str()?)?;
    let kind = args.next()?;
    let mut paths: Vec<PathBuf> = args.map(PathBuf::from).collect();
    if paths.is_empty() {
        return None;
    }
    let target = match kind.to_str()? {
        "items" => ShellTarget::Items(paths.into()),
        "one" => ShellTarget::One(paths.swap_remove(0)),
        "background" => ShellTarget::Background(paths.swap_remove(0)),
        "desktop" => ShellTarget::Desktop(paths.swap_remove(0)),
        _ => return None,
    };
    Some((clsid, target))
}

/// The process of [`ARG`]: asks the one extension and ends.
pub fn helper_main() -> ! {
    use windows::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SetErrorMode};
    use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
    // (a crash in here is expected of a broken extension: no window of Windows' about it)
    unsafe { SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX) };
    let known = asked_for(std::env::args_os().skip(2));
    if let Some((clsid, target)) = &known {
        ask(clsid, target);
    }
    // not `exit`: the extension's DLL may wait for its own threads as it is unloaded, which would look like no answer
    let _ = unsafe { TerminateProcess(GetCurrentProcess(), if known.is_some() { 0 } else { 2 }) };
    std::process::abort()
}

/// Those of `asked` that do not answer within `limit`. Each is left out from that moment, and back in if it answers later (`ask`
/// says whether there was an answer).
fn silent(asked: &[Extension], limit: Duration, ask: impl Fn(&GUID) -> bool + Send + Sync + 'static) -> Vec<Extension> {
    let ask = Arc::new(ask);
    let answers = |clsid: GUID, late: Arc<AtomicBool>, name: String| {
        let (tx, rx) = channel();
        let ask = ask.clone();
        let started = std::thread::Builder::new().name("rf-menu-ask".into()).spawn(move || {
            let answer = ask(&clsid);
            let _ = tx.send(());
            if answer && late.load(Ordering::SeqCst) {
                LEFT_OUT.lock().retain(|c| *c != clsid);
                log::warn!("menus: {name} answered after all and is back in the menus");
            }
        });
        // (no thread to ask on: not the extension's fault)
        started.is_err() || rx.recv_timeout(limit).is_ok()
    };
    if !answers(WINDOWS_OWN, Arc::default(), String::new()) {
        log::warn!("menus: Windows' own extension does not answer either; none is left out");
        return Vec::new();
    }
    let mut hung = Vec::new();
    for x in asked {
        let late = Arc::new(AtomicBool::new(false));
        if answers(x.clsid, late.clone(), x.name.clone()) {
            continue;
        }
        log::warn!("menus: {} ({}, {{{:?}}}) does not answer and is left out of the menus until rustyfiles is started again", x.name, x.dll, x.clsid);
        LEFT_OUT.lock().push(x.clsid);
        late.store(true, Ordering::SeqCst);
        hung.push(x.clone());
    }
    hung
}

/// Does with one extension what the shell does for a menu: makes it, tells it the items, asks for its commands.
fn ask(clsid: &GUID, target: &ShellTarget) {
    unsafe {
        if OleInitialize(None).is_err() {
            return;
        }
        #[cfg(test)]
        tests::stand_in_that_hangs();
        let run = || -> anyhow::Result<()> {
            let made: IUnknown = CoCreateInstance(clsid, None, CLSCTX_INPROC_SERVER)?;
            // (a verb's own handler, not a menu extension: asked whether the verb shows)
            if made.cast::<IContextMenu>().is_err() {
                let array = match target {
                    ShellTarget::Items(items) => crate::pkgverbs::item_array(items)?,
                    ShellTarget::One(item) => crate::pkgverbs::item_array(std::slice::from_ref(item))?,
                    ShellTarget::Background(dir) | ShellTarget::Desktop(dir) => crate::pkgverbs::item_array(std::slice::from_ref(dir))?,
                };
                if let Ok(c) = made.cast::<IExplorerCommand>() {
                    let _ = c.GetState(&array, true);
                } else if let Ok(c) = made.cast::<IExplorerCommandState>() {
                    let _ = c.GetState(&array, true);
                }
                return Ok(());
            }
            if let Ok(init) = made.cast::<IShellExtInit>() {
                match target {
                    ShellTarget::Items(items) => init.Initialize(None, &crate::ctxmenu::data_object_for(items)?, None)?,
                    ShellTarget::One(item) => init.Initialize(None, &crate::ctxmenu::data_object_for(std::slice::from_ref(item))?, None)?,
                    ShellTarget::Background(dir) => init.Initialize(Some(crate::ctxmenu::parse(dir)?.0), None, None)?,
                    ShellTarget::Desktop(_) => init.Initialize(Some(crate::ctxmenu::desktop_root()?.0), None, None)?,
                }
            }
            let menu: IContextMenu = made.cast()?;
            let hmenu = CreatePopupMenu()?;
            let _ = menu.QueryContextMenu(hmenu, 0, 1, 0x7FFF, CMF_NORMAL);
            let _ = DestroyMenu(hmenu);
            Ok(())
        };
        if let Err(e) = run() {
            log::debug!("menus: asking {{{clsid:?}}}: {e:#}");
        }
        // (as after every menu: a handler unloaded under its own objects ends the process, issue 605)
        crate::extpin::pin_loaded();
        OleUninitialize();
    }
}

/// The registry keys under which Windows looks for the menu extensions of `target`.
fn classes(target: &ShellTarget) -> Vec<String> {
    let item = match target {
        ShellTarget::Background(_) => return vec![r"Directory\Background".into()],
        ShellTarget::Desktop(_) => return vec![r"Directory\Background".into(), "DesktopBackground".into()],
        ShellTarget::Items(items) => items.first().cloned().unwrap_or_default(),
        ShellTarget::One(item) => item.clone(),
    };
    let mut keys: Vec<String> = vec!["AllFilesystemObjects".into()];
    if item.parent().is_none() {
        keys.extend(["Drive".into(), "Folder".into()]);
    } else if item.is_dir() {
        keys.extend(["Directory".into(), "Folder".into()]);
    } else {
        keys.push("*".into());
        if let Some(ext) = item.extension().map(|e| format!(".{}", e.to_string_lossy())) {
            let root = windows_registry::CLASSES_ROOT;
            if let Ok(key) = root.open(&ext) {
                keys.extend(key.get_string("").ok().filter(|p| !p.is_empty()));
                keys.extend(key.get_string("PerceivedType").ok().map(|t| format!(r"SystemFileAssociations\{t}")));
            }
            keys.push(format!(r"SystemFileAssociations\{ext}"));
            keys.push(ext);
        }
    }
    keys
}

/// A class id as the registry writes it: "{F3D06E7C-…}".
fn class_id(s: &str) -> Option<GUID> {
    GUID::try_from(s.trim().strip_prefix('{')?.strip_suffix('}')?).ok()
}

/// The classes a menu key names: (name, class id) of its extensions, then of its verbs that ask a class whether they show.
fn named_in(class: &str) -> Vec<(String, GUID)> {
    let root = windows_registry::CLASSES_ROOT;
    let mut out = Vec::new();
    if let Ok(handlers) = root.open(format!(r"{class}\shellex\ContextMenuHandlers")) {
        for name in handlers.keys().into_iter().flatten() {
            // the id is the key's value, or the key's own name
            let value = handlers.open(&name).and_then(|k| k.get_string("")).unwrap_or_default();
            if let Some(clsid) = class_id(&value).or_else(|| class_id(&name)) {
                out.push((name, clsid));
            }
        }
    }
    if let Ok(verbs) = root.open(format!(r"{class}\shell")) {
        for name in verbs.keys().into_iter().flatten() {
            let Ok(verb) = verbs.open(&name) else { continue };
            for value in ["ExplorerCommandHandler", "CommandStateHandler"] {
                if let Some(clsid) = verb.get_string(value).ok().and_then(|v| class_id(&v)) {
                    out.push((name.clone(), clsid));
                }
            }
        }
    }
    out
}

/// The menu extensions of `target` that are not Windows' own.
fn extensions(target: &ShellTarget) -> Vec<Extension> {
    let root = windows_registry::CLASSES_ROOT;
    let windows = std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| r"C:\Windows".into());
    let mut out: Vec<Extension> = Vec::new();
    for class in classes(target) {
        for (name, clsid) in named_in(&class) {
            if out.iter().any(|x| x.clsid == clsid) {
                continue;
            }
            let id = format!("{{{clsid:?}}}");
            let Ok(dll) = root.open(format!(r"CLSID\{id}\InprocServer32")).and_then(|k| k.get_string("")) else { continue };
            let dll = crate::localized::expand_env(dll.trim().trim_matches('"'));
            if is_windows_own(Path::new(&dll), &windows) {
                continue;
            }
            // a key that is named by its id says nothing: the class's own name
            let name = if class_id(&name).is_some() {
                root.open(format!(r"CLSID\{id}")).and_then(|k| k.get_string("")).ok().filter(|n| !n.trim().is_empty()).unwrap_or(name)
            } else {
                name
            };
            out.push(Extension { clsid, name: name.trim().to_string(), dll });
        }
    }
    out
}

/// Whether the extension's file is one of Windows' own: in the Windows folder, or named without one.
fn is_windows_own(dll: &Path, windows: &Path) -> bool {
    let lower = |p: &Path| p.to_string_lossy().trim_end_matches('\\').to_lowercase();
    dll.parent().is_none_or(|p| p.as_os_str().is_empty()) || lower(dll).starts_with(&format!("{}\\", lower(windows)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The extension that plays the hanging one in the live test.
    static HANGS: Mutex<Option<GUID>> = Mutex::new(None);
    thread_local! {
        static PLAYS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// Registers, on this thread, a class object for [`HANGS`] that never answers in time.
    pub(super) fn stand_in_that_hangs() {
        let Some(clsid) = *HANGS.lock() else { return };
        if !LEFT_OUT.lock().contains(&clsid) {
            PLAYS.set(true);
            stand_in(&clsid).unwrap();
        }
    }

    pub(super) fn hang_if_asked() {
        if PLAYS.get() {
            std::thread::sleep(Duration::from_secs(25));
        }
    }

    fn named(n: u128) -> Extension {
        Extension { clsid: GUID::from_u128(n), name: format!("x{n}"), dll: String::new() }
    }

    #[test]
    fn the_one_that_does_not_answer_is_left_out_until_it_does() {
        let (slow, quick) = (named(0x6238_0001), named(0x6238_0002));
        let id = slow.clsid;
        let hung = silent(&[quick.clone(), slow.clone()], Duration::from_millis(300), move |c| {
            if *c == id {
                std::thread::sleep(Duration::from_millis(900));
            }
            true
        });
        assert_eq!(hung, [slow.clone()]);
        assert!(LEFT_OUT.lock().contains(&slow.clsid) && !LEFT_OUT.lock().contains(&quick.clsid));
        std::thread::sleep(Duration::from_millis(1200));
        assert!(!LEFT_OUT.lock().contains(&slow.clsid), "it answered late: back in");
    }

    #[test]
    fn nothing_is_left_out_when_windows_own_does_not_answer() {
        let one = named(0x6238_0003);
        let hung = silent(std::slice::from_ref(&one), Duration::from_millis(100), |_| {
            std::thread::sleep(Duration::from_millis(400));
            true
        });
        assert!(hung.is_empty() && !LEFT_OUT.lock().contains(&one.clsid));
    }

    #[test]
    fn a_packaged_command_is_left_out_while_it_does_not_answer() {
        let slow = GUID::from_u128(0x6238_0010);
        let quick = GUID::from_u128(0x6238_0011);
        drop(watch_command(&quick, "Quick"));
        let asked = watch_command(&slow, "Slow");
        assert!(!is_left_out(&slow), "not at once");
        std::thread::sleep(SLOW + Duration::from_millis(500));
        assert!(is_left_out(&slow) && !is_left_out(&quick));
        drop(asked);
        std::thread::sleep(Duration::from_millis(300));
        assert!(!is_left_out(&slow), "it answered late: back in");
    }

    #[test]
    fn one_whose_process_was_given_up_stays_left_out() {
        let one = named(0x6238_0004);
        let id = one.clsid;
        let hung = silent(std::slice::from_ref(&one), Duration::from_millis(200), move |c| {
            if *c == id {
                std::thread::sleep(Duration::from_millis(500));
            }
            *c != id
        });
        assert_eq!(hung, [one.clone()]);
        std::thread::sleep(Duration::from_millis(600));
        assert!(LEFT_OUT.lock().contains(&one.clsid));
        LEFT_OUT.lock().retain(|c| *c != one.clsid);
    }

    #[test]
    fn a_process_that_ends_or_crashes_answered_and_one_that_stands_is_ended() {
        let id = GUID::from_u128(0x6238_0005);
        let run = |args: &[&str]| std::process::Command::new("cmd.exe").args(args).stdout(std::process::Stdio::null()).stdin(std::process::Stdio::null()).spawn().unwrap();
        assert!(answered(run(&["/c", "exit 0"]), &id, Duration::from_secs(20)));
        assert!(answered(run(&["/c", "exit -1073741819"]), &id, Duration::from_secs(20)));
        let t = Instant::now();
        assert!(!answered(run(&["/c", "ping -n 20 127.0.0.1"]), &id, Duration::from_millis(300)));
        assert!(t.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_target_comes_back_from_the_arguments() {
        let id = GUID::from_u128(0x09a47860_11b0_4da5_afa5_26d86198a780);
        let many: Vec<PathBuf> = (0..40).map(|i| format!(r"C:\ğ ü\{i}.rar").into()).collect();
        for target in [ShellTarget::Items(many.into()), ShellTarget::One(r"C:\".into()), ShellTarget::Background(r"D:\a b".into()), ShellTarget::Desktop(r"C:\d".into())] {
            let (kind, paths) = named_target(&target);
            assert!(!paths.is_empty() && paths.len() <= MOST_ITEMS);
            let args = [format!("{{{id:?}}}").into(), kind.into()].into_iter().chain(paths.iter().map(|p| p.clone().into_os_string()));
            let (clsid, back) = asked_for(args).unwrap();
            assert_eq!((clsid, named_target(&back)), (id, (kind, paths)));
        }
        assert!(asked_for(["{no}".into(), "one".into(), r"C:\".into()].into_iter()).is_none());
        assert!(asked_for([format!("{{{id:?}}}").into(), "one".into()].into_iter()).is_none());
    }

    #[test]
    fn class_ids_and_windows_own_files() {
        assert_eq!(class_id("{A6595CD1-BF77-430A-A452-18696685F7C7}"), Some(GUID::from_u128(0xa6595cd1_bf77_430a_a452_18696685f7c7)));
        assert_eq!(class_id("Open With"), None);
        assert_eq!(class_id("{A6595CD1}"), None);
        let win = Path::new(r"C:\Windows");
        assert!(is_windows_own(Path::new(r"c:\WINDOWS\system32\shell32.dll"), win));
        assert!(is_windows_own(Path::new("shell32.dll"), win));
        assert!(!is_windows_own(Path::new(r"C:\Windows Tools\menu.dll"), win));
        assert!(!is_windows_own(Path::new(r"C:\Program Files\Adobe\ContextMenuShim64.dll"), win));
    }

    /// Live: an extension of this PC (Microsoft Defender's, whose file is not in the Windows folder) is made to hang. The first menu
    /// stands; a few seconds later the next one comes without that extension's row and with the others.
    #[test]
    #[ignore = "asks this PC's shell extensions for menus, about 15 s"]
    fn live_a_hanging_extension_does_not_take_the_others_with_it() {
        let target = || ShellTarget::One(r"C:\Windows\Media".into());
        let labels = |hang: bool, wait: u64| {
            let (tx, rx) = channel();
            crate::sta::run_menu(move |owner| {
                if hang {
                    stand_in_that_hangs();
                }
                let built = crate::ctxmenu::build(owner, &target(), false);
                PLAYS.set(false);
                let (id, items) = built.unwrap();
                crate::ctxmenu::release(id);
                let _ = tx.send(items.into_iter().filter(|i| !i.separator).map(|i| i.label).collect::<Vec<_>>());
            });
            rx.recv_timeout(Duration::from_secs(wait))
        };
        let _ = labels(false, 20).expect("a menu");
        let all = labels(false, 20).expect("a menu");
        let found = extensions(&target());
        eprintln!("{found:#?}\n{all:?}");
        let defender = GUID::from_u128(0x09a47860_11b0_4da5_afa5_26d86198a780);
        assert!(found.iter().any(|x| x.clsid == defender), "this PC has Defender's extension");
        *HANGS.lock() = Some(defender);
        assert!(labels(true, 3).is_err(), "the menu with the hanging one stands");
        let t = Instant::now();
        while !LEFT_OUT.lock().contains(&defender) {
            assert!(t.elapsed() < Duration::from_secs(15), "found");
            std::thread::sleep(Duration::from_millis(100));
        }
        eprintln!("found after {:?}", t.elapsed());
        let t = Instant::now();
        let some = labels(false, 5).expect("the next menu comes");
        eprintln!("the next menu after {:?}: {some:?}", t.elapsed());
        let gone: Vec<_> = all.iter().filter(|l| !some.contains(l)).collect();
        assert_eq!(gone.len(), 1, "one row less: {gone:?}");
        assert_eq!(*LEFT_OUT.lock(), [defender], "only that one");
    }
}
