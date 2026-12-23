//! Drag files out of rustyfiles (to Explorer, the desktop, other apps — or back into
//! rustyfiles itself) with the standard shell data object and drag image.

use std::path::{Path, PathBuf};

use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, TRUE};
use windows::core::BOOL;
use windows::Win32::System::Com::{CoTaskMemFree, IDataObject};
use windows::Win32::System::Ole::{DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClassNameW, GetSystemMetrics, GetWindowThreadProcessId, IsWindowVisible, SM_SWAPBUTTON, SW_HIDE, ShowWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{ILFindLastID, SHCreateDataObject, SHDoDragDrop, SHParseDisplayName};
use windows::core::PCWSTR;

use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::fileops::Transfer;

pub(crate) struct Pidl(pub(crate) *mut ITEMIDLIST);
impl Drop for Pidl {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CoTaskMemFree(Some(self.0 as *const _)) }
        }
    }
}

pub(crate) fn parse(path: &Path) -> anyhow::Result<Pidl> {
    let w = crate::wide::shell_name(path);
    let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
    unsafe { SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut pidl, 0, None)? };
    Ok(Pidl(pidl))
}

/// Shell data object for `items` (from one folder or across several).
///
/// When all items share one parent folder, the folder is bound once and each item is parsed by its name inside it. Parsing each full
/// path from the desktop down (`SHParseDisplayName`) took 1.5 ms an item: 30 s for 20,000 files (issue 674: 38,000 pictures froze the
/// window for seconds and the drag never began, the button was let go before it was ready). Where an item can't be parsed by its name
/// (a shell namespace that only knows full paths), its full path is parsed as before.
///
/// When items come from different folders (such as Recent items on Home or search results), each unique parent folder is bound once
/// and each item is parsed by its name inside it and combined with `ILCombine` (falling back to full-path `SHParseDisplayName` only
/// when needed). The resulting absolute PIDLs are passed to `SHCreateShellItemArrayFromIDLists` and bound to `BHID_DataObject` so
/// none of them are silently dropped.
pub fn data_object(items: &[PathBuf]) -> anyhow::Result<IDataObject> {
    use windows::Win32::UI::Shell::{BHID_DataObject, ILCombine, IShellFolder, IShellItemArray, SHCreateShellItemArrayFromIDLists, SHGetDesktopFolder};
    anyhow::ensure!(!items.is_empty(), "no items");
    let parent = items[0].parent().ok_or_else(|| anyhow::anyhow!("no parent"))?;
    if items.iter().any(|p| p.parent() != Some(parent)) {
        let desktop = unsafe { SHGetDesktopFolder().ok() };
        let mut parents: std::collections::HashMap<&Path, (Pidl, Option<IShellFolder>)> = std::collections::HashMap::new();
        let mut kept: Vec<Pidl> = Vec::with_capacity(items.len());
        for p in items {
            let pidl = if let (Some(dir), Some(name)) = (p.parent(), p.file_name()) {
                let (parent_pidl, sf) = match parents.entry(dir) {
                    std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        let parent_pidl = parse(dir)?;
                        let sf = desktop.as_ref().and_then(|d| unsafe { d.BindToObject(parent_pidl.0, None) }.ok());
                        e.insert((parent_pidl, sf))
                    }
                };
                if let Some(child) = sf.as_ref().and_then(|s| parse_child_pidl(s, name)) {
                    let combined = unsafe { ILCombine(Some(parent_pidl.0), Some(child.0)) };
                    if !combined.is_null() { Pidl(combined) } else { parse(p)? }
                } else {
                    parse(p)?
                }
            } else {
                parse(p)?
            };
            kept.push(pidl);
        }
        let pidls: Vec<*const ITEMIDLIST> = kept.iter().map(|p| p.0 as *const _).collect();
        let array: IShellItemArray = unsafe { SHCreateShellItemArrayFromIDLists(&pidls)? };
        return Ok(unsafe { array.BindToHandler(None, &BHID_DataObject)? });
    }
    let folder = parse(parent)?;
    let shell_folder: Option<IShellFolder> = unsafe { SHGetDesktopFolder().and_then(|d| d.BindToObject(folder.0, None)).ok() };
    // (each kept whole: relative ones are the child itself, full ones give their last part)
    let mut kept: Vec<(Pidl, bool)> = Vec::with_capacity(items.len());
    for p in items {
        let by_name = shell_folder.as_ref().zip(p.file_name()).and_then(|(sf, name)| parse_child_pidl(sf, name));
        kept.push(match by_name {
            Some(c) => (c, true),
            None => (parse(p)?, false),
        });
    }
    let children: Vec<*const ITEMIDLIST> = kept.iter().map(|(p, relative)| if *relative { p.0 as *const _ } else { unsafe { ILFindLastID(p.0) as *const _ } }).collect();
    Ok(unsafe { SHCreateDataObject(Some(folder.0), Some(&children), None)? })
}

fn parse_child_pidl(sf: &windows::Win32::UI::Shell::IShellFolder, name: &std::ffi::OsStr) -> Option<Pidl> {
    let w: Vec<u16> = name.to_string_lossy().encode_utf16().chain(Some(0)).collect();
    let mut child: *mut ITEMIDLIST = std::ptr::null_mut();
    unsafe { sf.ParseDisplayName(HWND::default(), None, PCWSTR(w.as_ptr()), None, &mut child, std::ptr::null_mut()) }.ok()?;
    (!child.is_null()).then_some(Pidl(child))
}

/// Runs a modal OLE drag on the calling thread (must be the drag thread, see `sta::run_drag`).
/// `ui_thread` is the id of the thread that owns the window where the drag started; its input
/// state is attached so this thread can take mouse capture while the button is still down.
pub fn drag_out(owner: HWND, ui_thread: u32, items: &[PathBuf]) -> anyhow::Result<DROPEFFECT> {
    drag_out_allowing(owner, ui_thread, items, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK)
}

/// [`drag_out`] for files that must not be MOVED by the target: a copy or a link only (the Start panel's recommended files and the
/// copies of its apps' shortcuts). The target still decides between the two by its own rules.
pub fn drag_out_copy_only(owner: HWND, ui_thread: u32, items: &[PathBuf]) -> anyhow::Result<DROPEFFECT> {
    // The allowed-effects mask binds the OLE targets of other programs, but our own windows take a drop as a plain list of paths and ask
    // `default_transfer`, which moves on the same drive. So the paths are also remembered here, and `default_transfer` copies them.
    mark_copy_only(items, DRAG_LIMIT);
    let r = drag_out_allowing(owner, ui_thread, items, DROPEFFECT_COPY | DROPEFFECT_LINK);
    // (the drop is handled a moment after the loop ends: the paths stay marked for that, then they are let go)
    mark_copy_only(items, AFTER_DRAG);
    r
}

/// Capture the physical button so a later press on the other button cannot start a delayed drag.
pub fn held_drag_button() -> Option<u16> {
    [VK_LBUTTON.0, VK_RBUTTON.0].into_iter().find(|&key| drag_button_down(key))
}

pub fn drag_button_down(key: u16) -> bool {
    (unsafe { GetAsyncKeyState(key as i32) } as u16 & 0x8000) != 0
}

/// A shortcut to a temporary download would break when the copy expires.
pub fn drag_downloads(owner: HWND, ui_thread: u32, items: &[PathBuf], button: u16) -> anyhow::Result<DROPEFFECT> {
    let data = data_object(items)?;
    if !drag_button_down(button) { return Ok(DROPEFFECT(0)); }
    mark_copy_only(items, DRAG_LIMIT);
    let result = drag_data(owner, ui_thread, data, DROPEFFECT_COPY);
    mark_copy_only(items, AFTER_DRAG);
    result
}

/// Runs a modal OLE drag immediately while `ready` extracts the files on a background thread.
///
/// WHY (issue 2365): archive drags used to extract first and only then start `SHDoDragDrop`.
/// If extraction took longer than the user held the mouse button, `drag_data` saw the button
/// was already up and aborted — so the drag never started. Starting `SHDoDragDrop` right away
/// with a deferred `CF_HDROP` `IDataObject` begins the drag while the button is still down, and
/// `GetData(CF_HDROP)` waits for the background extraction only when the drop target asks for
/// the paths.
pub fn drag_out_deferred(
    owner: HWND,
    ui_thread: u32,
    ready: std::thread::JoinHandle<anyhow::Result<Vec<PathBuf>>>,
) -> anyhow::Result<DROPEFFECT> {
    let resolved = std::sync::Arc::new(std::sync::OnceLock::new());
    let data = deferred_data_object(ready, resolved.clone());
    let r = drag_data(owner, ui_thread, data, DROPEFFECT_COPY | DROPEFFECT_LINK);
    if let Some(Ok(paths)) = resolved.get() {
        mark_copy_only(paths, AFTER_DRAG);
    }
    r
}

fn deferred_data_object(
    ready: std::thread::JoinHandle<anyhow::Result<Vec<PathBuf>>>,
    resolved: std::sync::Arc<std::sync::OnceLock<Result<Vec<PathBuf>, String>>>,
) -> IDataObject {
    let preferred_fmt = unsafe {
        windows::Win32::System::DataExchange::RegisterClipboardFormatW(windows::core::w!("Preferred DropEffect")) as u16
    };
    DeferredDrop {
        ready: Mutex::new(Some(ready)),
        resolved,
        preferred_fmt,
    }
    .into()
}

#[windows::core::implement(windows::Win32::System::Com::IDataObject)]
struct DeferredDrop {
    ready: Mutex<Option<std::thread::JoinHandle<anyhow::Result<Vec<PathBuf>>>>>,
    resolved: std::sync::Arc<std::sync::OnceLock<Result<Vec<PathBuf>, String>>>,
    preferred_fmt: u16,
}

impl DeferredDrop {
    fn paths(&self) -> Result<&[PathBuf], &str> {
        let res = self.resolved.get_or_init(|| {
            let Some(handle) = self.ready.lock().ok().and_then(|mut g| g.take()) else {
                return Err("drag: extraction handle already taken".to_string());
            };
            match handle.join() {
                Ok(Ok(paths)) => {
                    mark_copy_only(&paths, DRAG_LIMIT);
                    Ok(paths)
                }
                Ok(Err(e)) => {
                    log::warn!("drag: could not extract from the archive: {e:#}");
                    Err(e.to_string())
                }
                Err(_) => {
                    log::warn!("drag: archive extraction thread panicked");
                    Err("extraction panicked".to_string())
                }
            }
        });
        match res {
            Ok(paths) => Ok(paths.as_slice()),
            Err(e) => Err(e.as_str()),
        }
    }
}

fn hglobal_medium(bytes: &[u8]) -> windows::core::Result<windows::Win32::System::Com::STGMEDIUM> {
    use std::mem::ManuallyDrop;
    use windows::Win32::System::Com::{STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL};
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
        let p = GlobalLock(h) as *mut u8;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(h);
        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: h },
            pUnkForRelease: ManuallyDrop::new(None),
        })
    }
}

fn hdrop_bytes(paths: &[PathBuf]) -> Vec<u8> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::Shell::DROPFILES;
    let header = DROPFILES {
        pFiles: std::mem::size_of::<DROPFILES>() as u32,
        pt: POINT::default(),
        fNC: false.into(),
        fWide: true.into(),
    };
    let mut bytes = Vec::new();
    bytes.extend_from_slice(unsafe {
        std::slice::from_raw_parts(&header as *const _ as *const u8, std::mem::size_of::<DROPFILES>())
    });
    for p in paths {
        for c in crate::wide::wide(p) {
            bytes.extend_from_slice(&c.to_le_bytes());
        }
    }
    bytes.extend_from_slice(&[0, 0]);
    bytes
}

#[allow(non_snake_case)]
impl windows::Win32::System::Com::IDataObject_Impl for DeferredDrop_Impl {
    fn GetData(&self, f: *const windows::Win32::System::Com::FORMATETC) -> windows::core::Result<windows::Win32::System::Com::STGMEDIUM> {
        use windows::Win32::Foundation::{DV_E_FORMATETC, E_FAIL};
        use windows::Win32::System::Com::TYMED_HGLOBAL;
        use windows::Win32::System::Ole::CF_HDROP;
        let f = unsafe { &*f };
        if f.tymed & (TYMED_HGLOBAL.0 as u32) == 0 {
            return Err(DV_E_FORMATETC.into());
        }
        if f.cfFormat == self.preferred_fmt {
            return hglobal_medium(&DROPEFFECT_COPY.0.to_le_bytes());
        }
        if f.cfFormat == CF_HDROP.0 {
            let paths = self.paths().map_err(|_| windows::core::Error::from(E_FAIL))?;
            return hglobal_medium(&hdrop_bytes(paths));
        }
        Err(DV_E_FORMATETC.into())
    }
    fn GetDataHere(&self, _: *const windows::Win32::System::Com::FORMATETC, _: *mut windows::Win32::System::Com::STGMEDIUM) -> windows::core::Result<()> {
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }
    fn QueryGetData(&self, f: *const windows::Win32::System::Com::FORMATETC) -> windows::core::HRESULT {
        use windows::Win32::Foundation::{DV_E_FORMATETC, S_OK};
        use windows::Win32::System::Com::TYMED_HGLOBAL;
        use windows::Win32::System::Ole::CF_HDROP;
        let f = unsafe { &*f };
        if f.tymed & (TYMED_HGLOBAL.0 as u32) != 0 && (f.cfFormat == CF_HDROP.0 || f.cfFormat == self.preferred_fmt) {
            S_OK
        } else {
            DV_E_FORMATETC
        }
    }
    fn GetCanonicalFormatEtc(&self, _: *const windows::Win32::System::Com::FORMATETC, _: *mut windows::Win32::System::Com::FORMATETC) -> windows::core::HRESULT {
        windows::Win32::Foundation::E_NOTIMPL
    }
    fn SetData(&self, _: *const windows::Win32::System::Com::FORMATETC, _: *const windows::Win32::System::Com::STGMEDIUM, _: BOOL) -> windows::core::Result<()> {
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }
    /// Lists what `GetData` serves (issue 2365): a program that lists a drag's formats before it takes a drop (browsers, mail, Office)
    /// saw none and refused it. The paths are not asked for here: listing must not wait for the extraction.
    fn EnumFormatEtc(&self, direction: u32) -> windows::core::Result<windows::Win32::System::Com::IEnumFORMATETC> {
        use windows::Win32::System::Com::{DATADIR_GET, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
        use windows::Win32::System::Ole::CF_HDROP;
        if direction != DATADIR_GET.0 as u32 {
            return Err(windows::Win32::Foundation::E_NOTIMPL.into());
        }
        let fmt = |cf: u16| FORMATETC { cfFormat: cf, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
        unsafe { windows::Win32::UI::Shell::SHCreateStdEnumFmtEtc(&[fmt(CF_HDROP.0), fmt(self.preferred_fmt)]) }
    }
    fn DAdvise(&self, _: *const windows::Win32::System::Com::FORMATETC, _: u32, _: windows::core::Ref<windows::Win32::System::Com::IAdviseSink>) -> windows::core::Result<u32> {
        Err(windows::Win32::Foundation::OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn DUnadvise(&self, _: u32) -> windows::core::Result<()> {
        Err(windows::Win32::Foundation::OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn EnumDAdvise(&self) -> windows::core::Result<windows::Win32::System::Com::IEnumSTATDATA> {
        Err(windows::Win32::Foundation::OLE_E_ADVISENOTSUPPORTED.into())
    }
}

/// How long a copy-only drag may last before its paths stop being marked (a drag that never returns must not mark them for good).
const DRAG_LIMIT: Duration = Duration::from_secs(600);
/// How long the paths stay marked after the drag's loop has ended.
const AFTER_DRAG: Duration = Duration::from_secs(5);

/// Paths of drags that must never be moved, each with the time its mark ends.
static COPY_ONLY: Mutex<Vec<(String, Instant)>> = Mutex::new(Vec::new());

fn key(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
}

/// Marks `items` as the subject of a copy-only drag for `for_how_long` (replacing an earlier mark of the same path).
pub fn mark_copy_only(items: &[PathBuf], for_how_long: Duration) {
    let now = Instant::now();
    let Ok(mut marks) = COPY_ONLY.lock() else { return };
    marks.retain(|(_, until)| *until > now);
    for p in items {
        let k = key(p);
        marks.retain(|(m, _)| *m != k);
        marks.push((k, now + for_how_long));
    }
}

/// Whether every one of `sources` belongs to a copy-only drag that is going on or has just ended at `now`.
fn copy_only_at(sources: &[PathBuf], now: Instant) -> bool {
    let Ok(marks) = COPY_ONLY.lock() else { return false };
    !sources.is_empty() && sources.iter().all(|s| marks.iter().any(|(m, until)| *until > now && *m == key(s)))
}

fn drag_out_allowing(owner: HWND, ui_thread: u32, items: &[PathBuf], allowed: DROPEFFECT) -> anyhow::Result<DROPEFFECT> {
    drag_data(owner, ui_thread, data_object(items)?, allowed)
}

/// The drag loop of [`drag_out`] for a data object made elsewhere (the Recycle Bin's own, `recycle::drag_out`).
pub(crate) fn drag_data(owner: HWND, ui_thread: u32, data: IDataObject, allowed: DROPEFFECT) -> anyhow::Result<DROPEFFECT> {
    let waited = asked_ms_ago();
    unsafe {
        // The button may already be up (very short drags) — don't start a drag then.
        let down = |vk: i32| (GetAsyncKeyState(vk) as u16 & 0x8000) != 0;
        if !down(VK_LBUTTON.0 as i32) && !down(VK_RBUTTON.0 as i32) {
            log::warn!("drag: not begun, the button was up again {} after the drag was asked for", ms(waited));
            return Ok(DROPEFFECT(0));
        }
        if waited.is_some_and(|w| w >= 200) {
            log::warn!("drag: begins {} after it was asked for", ms(waited));
        }
        let me = GetCurrentThreadId();
        let attached = ui_thread != 0 && AttachThreadInput(me, ui_thread, true).as_bool();
        buttons_into_key_state();
        let serial = DRAGS.fetch_add(1, Ordering::SeqCst) + 1;
        DRAGGING.store(true, Ordering::SeqCst);
        let began = Instant::now();
        let r = SHDoDragDrop(Some(owner), &data, None, allowed);
        // (a drag that Windows ends at once never showed: it took the button for up, or could not take the mouse)
        let took = began.elapsed().as_millis();
        if took < 60 {
            log::warn!("drag: Windows ended it after {took} ms ({r:?}); the thread's input was {}", if attached { "joined to the window's" } else { "NOT joined to the window's" });
        }
        if let Ok(effect) = &r {
            front_to_drop_target(*effect);
        }
        if attached {
            let _ = AttachThreadInput(me, ui_thread, false);
        }
        // The drag counts as running until the input queues part again. A menu opened before that parting is closed by it (issue 2714).
        DRAGGING.store(false, Ordering::SeqCst);
        put_away_drag_images(serial);
        Ok(r?)
    }
}

/// Writes the mouse buttons and Ctrl, Shift and Alt, as they are held right now, into this thread's key state.
///
/// WHY. Windows' drag loop, and the shell's drag source that tells it when to drop, read the buttons from the key state of the
/// calling thread's input queue (`GetKeyState`), not from the buttons themselves. Our drags run on a thread of their own, joined to
/// the window's input just before (`AttachThreadInput`), and Windows' documentation says of that call: "key state, which can be
/// ascertained by calls to the GetKeyState or GetKeyboardState function, is reset after a call to AttachThreadInput". A loop that
/// finds no button down drops at once, where the drag began, which looks like a drag that never started (issue 1067: "roughly 1
/// out of every 5 attempts"). So what is really held is written back after the join. Tried with a real mouse on 2026-12-04: the
/// log line below came at the start of each of 26 drags (the left button read "up" while it was held), and none of those drags
/// was lost or ended at once.
/// Whether the line about a wrong key state was written in this run already.
static SAID_KEY_STATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn buttons_into_key_state() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardState, SetKeyboardState, VK_CONTROL, VK_MENU, VK_SHIFT};
    let mut state = [0u8; 256];
    unsafe {
        if GetKeyboardState(&mut state).is_err() {
            return;
        }
        let swapped = GetSystemMetrics(SM_SWAPBUTTON) != 0;
        for vk in [VK_LBUTTON.0, VK_RBUTTON.0, VK_CONTROL.0, VK_SHIFT.0, VK_MENU.0] {
            let held = (GetAsyncKeyState(physical_button(vk, swapped) as i32) as u16 & 0x8000) != 0;
            let was = state[vk as usize] & 0x80 != 0;
            // (said once a run: on the first PC it was tried on with a real mouse, 2026-12-04, the left button read "up" at the
            // start of every one of 26 drags, so this is the rule after the join, not an accident worth a line each time)
            if held != was && !SAID_KEY_STATE.swap(true, Ordering::Relaxed) {
                log::warn!("drag: the key state of the drag's thread had key {vk:#04x} {} while it is {} (written back; said once a run)", if was { "down" } else { "up" }, if held { "down" } else { "up" });
            }
            state[vk as usize] = (state[vk as usize] & !0x80) | if held { 0x80 } else { 0 };
        }
        let _ = SetKeyboardState(&state);
    }
}

/// The physical button to ask `GetAsyncKeyState` about for the key `vk` of the key state (issue 1159).
///
/// WHY. `GetAsyncKeyState` reads the physical buttons, the key state holds the logical ones. With the buttons swapped in Windows'
/// mouse settings the primary (logical left) button is the physical right one; reading the physical left one for it wrote "up"
/// for the button that was held, and the drag dropped where it began.
fn physical_button(vk: u16, swapped: bool) -> u16 {
    match vk {
        _ if !swapped => vk,
        v if v == VK_LBUTTON.0 => VK_RBUTTON.0,
        v if v == VK_RBUTTON.0 => VK_LBUTTON.0,
        _ => vk,
    }
}

/// When the window last asked for a drag (`drag_asked`), for the log of a drag that did not begin.
static ASKED: Mutex<Option<Instant>> = Mutex::new(None);

/// Called on the window's thread at the moment a press has become a drag, before the drag is handed to the drag thread.
///
/// WHY (issue 1067: "starting a drag intermittently fails, roughly 1 out of every 5 attempts", still there after three changes that
/// were each made by reasoning: a thread of its own for drags, pointer messages kept while a task runs, the first move followed
/// outside the list). Nothing said where a drag was lost. Now each way it can be lost between here and Windows' own drag loop
/// writes one line to the log: the drag thread still busy with the drag before, the button up again when its turn came, a late
/// start, a drag Windows ended at once.
pub fn drag_asked() {
    if DRAGGING.load(Ordering::SeqCst) {
        log::warn!("drag: asked for while the drag before it has not ended: it waits for that one");
    }
    *ASKED.lock().unwrap_or_else(|p| p.into_inner()) = Some(Instant::now());
}

fn asked_ms_ago() -> Option<u128> {
    ASKED.lock().unwrap_or_else(|p| p.into_inner()).take().map(|t| t.elapsed().as_millis())
}

fn ms(waited: Option<u128>) -> String {
    waited.map_or_else(|| "an unknown time".to_string(), |w| format!("{w} ms"))
}

/// The drags started so far (each one's number lets a late clean-up see that a newer drag has begun meanwhile).
static DRAGS: AtomicU32 = AtomicU32::new(0);
/// A drag of ours is running now (its picture belongs on the screen).
static DRAGGING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a drag of ours is running now (a drop on our own window then comes from us).
pub fn our_drag_running() -> bool {
    DRAGGING.load(Ordering::SeqCst)
}

/// Hides a drag picture left on the screen when no drag of ours runs: the app calls it on a click in its windows and when one comes to
/// the front. Issue 80: switching windows with Alt+Tab in the middle of a drag (into a browser) could leave the picture after every
/// clean-up at the drag's end, until rustyfiles was restarted; now the next click or the next time rustyfiles is in front puts it away.
pub fn sweep_drag_images() {
    if !DRAGGING.load(Ordering::SeqCst) {
        let n = hide_drag_images();
        if n > 0 {
            log::info!("dnd: hid {n} drag picture(s) left on the screen after a drag");
        }
    }
}

/// The picture that follows the pointer in a drag is a window of the shell's (class `SysDragImage`), made in the process that started
/// the drag; the drop target under the pointer is the one that hides it when the drag leaves it or ends. When a target never does
/// (a drag cancelled with Esc over some programs), the picture stays on the screen: here it stayed until rustyfiles was closed, since the
/// thread that owns it lives as long as the program (a Discord report, 2026-11-22: a folder's picture "floats in and is irremovable").
/// So once our drag has ended, any such window of this process still on the screen is hidden: now, and again a moment later (the shell
/// may still be finishing its own animation), unless another drag has begun by then.
fn put_away_drag_images(serial: u32) {
    hide_drag_images();
    // (again a moment later, and later still: after a switch of windows mid-drag the shell may show the picture again once the drop
    // has been handled, issue 80)
    std::thread::spawn(move || {
        for wait in [600u64, 1400, 3000] {
            std::thread::sleep(Duration::from_millis(wait));
            if DRAGS.load(Ordering::SeqCst) != serial || DRAGGING.load(Ordering::SeqCst) {
                return;
            }
            let n = hide_drag_images();
            if n > 0 {
                log::info!("dnd: hid {n} drag picture(s) still on the screen {wait} ms into the clean-up");
            }
        }
    });
}

static SAID_FRONT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a finished drag hands the foreground to the window it was dropped on. Pure.
///
/// Only for a drop that was taken (`effect` not none) on another program's window. The desktop and the taskbar are left alone:
/// dropping a file on them is not a move into them, and Explorer does not bring them forward either.
fn hands_foreground(effect: u32, target_pid: u32, me: u32, class: &str) -> bool {
    const SHELL: [&str; 4] = ["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"];
    effect != 0 && target_pid != 0 && target_pid != me && !SHELL.iter().any(|c| c.eq_ignore_ascii_case(class))
}

/// Brings the window under the pointer forward after a drop on another program.
///
/// WHY. A program that takes a drop usually brings itself forward in its drop handler (`SetForegroundWindow`), but Windows lets only
/// the process that got the last input do that, and the release that ended the drag went to us: the drag loop holds the mouse. So
/// the call was refused and the focus stayed in rustyfiles after dropping a file into a player, a browser or an editor. We are the
/// foreground process while the drag ends, so we may hand the foreground on ourselves. Runs before the drag thread leaves the
/// window's input, while that is still so.
fn front_to_drop_target(effect: DROPEFFECT) {
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetCursorPos, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, IsIconic, SetForegroundWindow, WS_EX_TRANSPARENT,
    };
    struct Hit {
        at: POINT,
        found: HWND,
    }
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        unsafe {
            let hit = &mut *(lp.0 as *mut Hit);
            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() || crate::tasklist::cloaked(hwnd) {
                return TRUE;
            }
            // (the drag picture and other click-through windows are not what the drop landed on)
            if GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT.0 != 0 {
                return TRUE;
            }
            let mut r = RECT::default();
            if GetWindowRect(hwnd, &mut r).is_err() || hit.at.x < r.left || hit.at.x >= r.right || hit.at.y < r.top || hit.at.y >= r.bottom {
                return TRUE;
            }
            if class_of(hwnd) == "SysDragImage" {
                return TRUE;
            }
            hit.found = hwnd;
            BOOL(0)
        }
    }
    unsafe {
        let mut at = POINT::default();
        if GetCursorPos(&mut at).is_err() {
            return;
        }
        // (top-level windows from the front to the back: the first one under the pointer is the one dropped on)
        let mut hit = Hit { at, found: HWND::default() };
        let _ = EnumWindows(Some(each), LPARAM(&mut hit as *mut Hit as isize));
        if hit.found.is_invalid() {
            return;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hit.found, Some(&mut pid));
        if !hands_foreground(effect.0, pid, GetCurrentProcessId(), &class_of(hit.found)) {
            return;
        }
        let fg = GetForegroundWindow();
        let mut fg_pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut fg_pid));
        if fg_pid == pid {
            return; // it came forward by itself
        }
        let ok = SetForegroundWindow(hit.found).as_bool();
        // (said once a run: it shows whether the drop target really stays behind on this PC, and whether handing it on works)
        if !SAID_FRONT.swap(true, Ordering::Relaxed) {
            log::warn!("drag: the window dropped on did not come forward by itself; brought forward: {ok} (said once a run)");
        }
    }
}

fn class_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

/// Hides the visible drag pictures (`SysDragImage` windows) of this process; returns how many it hid.
pub fn hide_drag_images() -> usize {
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        unsafe {
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == GetCurrentProcessId() && IsWindowVisible(hwnd).as_bool() {
                let mut buf = [0u16; 32];
                let n = GetClassNameW(hwnd, &mut buf) as usize;
                if String::from_utf16_lossy(&buf[..n]) == "SysDragImage" {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    *(lp.0 as *mut usize) += 1;
                }
            }
        }
        TRUE
    }
    let mut hidden = 0usize;
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut hidden as *mut usize as isize));
    }
    hidden
}

/// Explorer's default for a plain drag: same volume → move, otherwise copy.
/// Ctrl forces copy, Shift forces move.
/// What a drag without Ctrl or Shift does (Settings › Files and folders; issue 466: "Choose if a mouse file drag does a move or a copy").
/// 0: as Windows does (a move on the same drive, else a copy), 1: always a move, 2: always a copy. Ctrl and Shift still decide.
static PLAIN_DRAG: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Sets [`PLAIN_DRAG`] (from the settings).
pub fn set_plain_drag(kind: u8) {
    PLAIN_DRAG.store(kind.min(2), std::sync::atomic::Ordering::Relaxed);
}

pub fn default_transfer(sources: &[PathBuf], dest_dir: &Path, ctrl: bool, shift: bool) -> Transfer {
    transfer_with(sources, dest_dir, ctrl, shift, PLAIN_DRAG.load(std::sync::atomic::Ordering::Relaxed))
}

/// [`default_transfer`] with the plain-drag setting given (`plain`, see [`PLAIN_DRAG`]).
fn transfer_with(sources: &[PathBuf], dest_dir: &Path, ctrl: bool, shift: bool, plain: u8) -> Transfer {
    // (a drag that was started copy-only, the Start panel's recommended files, is copied by our own windows as well: not even Shift moves it)
    if copy_only_at(sources, Instant::now()) {
        return Transfer::Copy;
    }
    if ctrl {
        return Transfer::Copy;
    }
    if shift {
        return Transfer::Move;
    }
    match plain {
        1 => return Transfer::Move,
        2 => return Transfer::Copy,
        _ => {}
    }
    let vol = |p: &Path| p.components().next().map(|c| c.as_os_str().to_string_lossy().to_lowercase());
    match sources.first() {
        Some(s) if vol(s) == vol(dest_dir) => Transfer::Move,
        _ => Transfer::Copy,
    }
}

/// True when dropping `sources` into `dest_dir` makes no sense (onto itself or its own child, or a move into the folder they are in).
pub fn is_invalid_drop(sources: &[PathBuf], dest_dir: &Path) -> bool {
    is_invalid_drop_as(sources, dest_dir, Transfer::Move)
}

/// [`is_invalid_drop`] for a drop that is known to be a `kind`: a COPY into the folder the items are in makes "x - Copy" beside them,
/// as in Explorer (issue 219: Ctrl and a drop in the same folder did nothing).
pub fn is_invalid_drop_as(sources: &[PathBuf], dest_dir: &Path, kind: Transfer) -> bool {
    sources.iter().any(|s| dest_dir == s || dest_dir.starts_with(s))
        || (kind == Transfer::Move && sources.iter().all(|s| s.parent() == Some(dest_dir)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_taken_drop_on_another_program_brings_it_forward() {
        assert!(hands_foreground(DROPEFFECT_COPY.0, 42, 7, "Chrome_WidgetWin_1"));
        assert!(!hands_foreground(0, 42, 7, "Chrome_WidgetWin_1"), "refused or cancelled drop");
        assert!(!hands_foreground(DROPEFFECT_MOVE.0, 7, 7, "GPUI::Window"), "our own window");
        assert!(!hands_foreground(DROPEFFECT_COPY.0, 0, 7, "X"), "unknown process");
        for shell in ["Progman", "WorkerW", "Shell_TrayWnd", "shell_secondarytraywnd"] {
            assert!(!hands_foreground(DROPEFFECT_COPY.0, 42, 7, shell), "{shell}");
        }
    }

    #[test]
    fn transfer_rules() {
        let src = vec![PathBuf::from(r"C:\a\x.txt")];
        assert_eq!(default_transfer(&src, Path::new(r"C:\b"), false, false), Transfer::Move);
        assert_eq!(default_transfer(&src, Path::new(r"D:\b"), false, false), Transfer::Copy);
        assert_eq!(default_transfer(&src, Path::new(r"D:\b"), false, true), Transfer::Move);
        assert_eq!(default_transfer(&src, Path::new(r"C:\b"), true, false), Transfer::Copy);
        // the setting for a plain drag (issue 466); Ctrl and Shift still win
        assert_eq!(transfer_with(&src, Path::new(r"C:"), false, false, 2), Transfer::Copy);
        assert_eq!(transfer_with(&src, Path::new(r"C:"), false, true, 2), Transfer::Move);
        assert_eq!(transfer_with(&src, Path::new(r"D:"), false, false, 1), Transfer::Move);
        assert_eq!(transfer_with(&src, Path::new(r"D:"), true, false, 1), Transfer::Copy);
        assert_eq!(transfer_with(&src, Path::new(r"D:"), false, false, 0), Transfer::Copy);
        assert!(is_invalid_drop(&src, Path::new(r"C:\a")));
        assert!(is_invalid_drop(&[PathBuf::from(r"C:\a")], Path::new(r"C:\a\sub")));
        assert!(!is_invalid_drop(&src, Path::new(r"C:\b")));
        // a copy into the items' own folder is a duplicate; a folder still cannot go into itself or its own child
        assert!(!is_invalid_drop_as(&src, Path::new(r"C:\a"), Transfer::Copy));
        assert!(is_invalid_drop_as(&[PathBuf::from(r"C:\a")], Path::new(r"C:\a"), Transfer::Copy));
        assert!(is_invalid_drop_as(&[PathBuf::from(r"C:\a")], Path::new(r"C:\a\sub"), Transfer::Copy));
    }


    #[test]
    fn with_the_buttons_swapped_the_held_primary_button_is_read_from_the_right_one() {
        let (l, r, ctrl) = (VK_LBUTTON.0, VK_RBUTTON.0, windows::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL.0);
        assert_eq!(physical_button(l, false), l);
        assert_eq!(physical_button(r, false), r);
        // (issue 1159: before, the physical left button stood for the logical left one even with the buttons swapped)
        assert_eq!(physical_button(l, true), r);
        assert_eq!(physical_button(r, true), l);
        assert_eq!(physical_button(ctrl, true), ctrl, "keys are not swapped");
    }

    #[test]
    fn a_file_dragged_copy_only_is_copied_by_our_own_windows_even_on_the_same_drive() {
        let mine = PathBuf::from("C:/rf-copy-only-test/mine.txt");
        let other = PathBuf::from("C:/rf-copy-only-test/other.txt");
        let one = |p: &PathBuf, shift: bool| default_transfer(std::slice::from_ref(p), Path::new("C:/rf-copy-only-dest"), false, shift);
        // (before the fix a same-volume drop was a Move whatever the drag allowed)
        assert_eq!(one(&mine, false), Transfer::Move);
        mark_copy_only(std::slice::from_ref(&mine), Duration::from_secs(60));
        assert_eq!(one(&mine, false), Transfer::Copy);
        assert_eq!(one(&mine, true), Transfer::Copy, "Shift does not move it");
        assert_eq!(default_transfer(&[PathBuf::from("c:/RF-COPY-ONLY-TEST/MINE.TXT")], Path::new("C:/rf-copy-only-dest"), false, false), Transfer::Copy, "case does not matter");
        // another file, or a list that is not all marked, keeps the ordinary rule
        assert_eq!(one(&other, false), Transfer::Move);
        assert_eq!(default_transfer(&[mine.clone(), other], Path::new("C:/rf-copy-only-dest"), false, false), Transfer::Move);
        // the mark ends
        assert!(copy_only_at(std::slice::from_ref(&mine), Instant::now()));
        assert!(!copy_only_at(std::slice::from_ref(&mine), Instant::now() + Duration::from_secs(61)));
        mark_copy_only(std::slice::from_ref(&mine), Duration::ZERO);
        assert_eq!(one(&mine, false), Transfer::Move);
    }

    #[test]
    fn a_drag_picture_left_on_the_screen_is_hidden_and_other_windows_are_not() {
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::*;
        use windows::core::{PCWSTR, w};
        unsafe extern "system" fn proc_(h: HWND, m: u32, wp: windows::Win32::Foundation::WPARAM, lp: LPARAM) -> windows::Win32::Foundation::LRESULT {
            unsafe { DefWindowProcW(h, m, wp, lp) }
        }
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap();
            let make = |class: PCWSTR| {
                let wc = WNDCLASSW { lpfnWndProc: Some(proc_), hInstance: hinst.into(), lpszClassName: class, ..Default::default() };
                RegisterClassW(&wc);
                // (1 px, far off every screen, never activated)
                let h = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, class, w!(""), WS_POPUP, -32000, -32000, 1, 1, None, None, Some(hinst.into()), None).unwrap();
                let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                h
            };
            let picture = make(w!("SysDragImage"));
            let other = make(w!("rustyfiles.NotADragImage"));
            assert!(IsWindowVisible(picture).as_bool());
            assert!(hide_drag_images() >= 1);
            assert!(!IsWindowVisible(picture).as_bool(), "the drag picture is hidden");
            assert!(IsWindowVisible(other).as_bool(), "another window is left alone");
            assert_eq!(hide_drag_images(), 0, "nothing more to hide");
            let _ = DestroyWindow(picture);
            let _ = DestroyWindow(other);
        }
    }

    #[test]
    fn builds_data_object() {
        let d = std::env::temp_dir().join(format!("rf-dnd-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.txt"), b"x").unwrap();
        crate::shell::ensure_com();
        assert!(data_object(&[d.join("a.txt")]).is_ok());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn builds_cross_folder_data_object() {
        let root = std::env::temp_dir().join(format!("rf-dnd-cross-{}", std::process::id()));
        let d1 = root.join("sub1");
        let d2 = root.join("sub2");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&d1).unwrap();
        std::fs::create_dir_all(&d2).unwrap();
        let f1 = d1.join("first.txt");
        let f2 = d2.join("second.txt");
        let f3 = d1.join("third.txt");
        std::fs::write(&f1, b"1").unwrap();
        std::fs::write(&f2, b"2").unwrap();
        std::fs::write(&f3, b"3").unwrap();

        let (f1_c, f2_c, f3_c) = (f1.clone(), f2.clone(), f3.clone());
        let got = std::thread::spawn(move || {
            use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
            use windows::Win32::System::Ole::{CF_HDROP, ReleaseStgMedium};
            use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            assert!(hr.is_ok(), "CoInitializeEx failed: {hr:?}");
            let res = (|| -> anyhow::Result<Vec<PathBuf>> {
                let obj = data_object(&[f1_c, f2_c, f3_c])?;
                let fmt = FORMATETC {
                    cfFormat: CF_HDROP.0,
                    ptd: std::ptr::null_mut(),
                    dwAspect: DVASPECT_CONTENT.0,
                    lindex: -1,
                    tymed: TYMED_HGLOBAL.0 as u32,
                };
                let mut medium = unsafe { obj.GetData(&fmt)? };
                let hdrop = HDROP(unsafe { medium.u.hGlobal }.0);
                let count = unsafe { DragQueryFileW(hdrop, u32::MAX, None) };
                let mut paths = Vec::with_capacity(count as usize);
                for i in 0..count {
                    let need = unsafe { DragQueryFileW(hdrop, i, None) } as usize;
                    let mut buf = vec![0u16; need + 1];
                    let len = unsafe { DragQueryFileW(hdrop, i, Some(&mut buf)) } as usize;
                    paths.push(PathBuf::from(String::from_utf16_lossy(&buf[..len])));
                }
                unsafe { ReleaseStgMedium(&mut medium) };
                Ok(paths)
            })();
            unsafe { CoUninitialize() };
            res
        })
        .join()
        .unwrap();

        let paths = got.expect("cross-folder data_object GetData(CF_HDROP)");
        // Canonicalize before removing the temp folder because std::env::temp_dir() may use
        // an 8.3 short name (e.g. RUNNER~1) while DragQueryFileW returns the long name.
        let norm = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let got_norm: Vec<PathBuf> = paths.iter().map(|p| norm(p)).collect();
        let f1_norm = norm(&f1);
        let f2_norm = norm(&f2);
        let f3_norm = norm(&f3);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(got_norm.len(), 3, "expected 3 files in CF_HDROP, got {paths:?}");
        assert!(got_norm.contains(&f1_norm), "missing {f1_norm:?} in {got_norm:?}");
        assert!(got_norm.contains(&f2_norm), "missing {f2_norm:?} in {got_norm:?}");
        assert!(got_norm.contains(&f3_norm), "missing {f3_norm:?} in {got_norm:?}");
    }

    #[test]
    fn deferred_data_object_answers_query_before_extraction_and_resolves_on_get_data() {
        use std::sync::mpsc;
        use windows::Win32::Foundation::S_OK;
        use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
        use windows::Win32::System::Ole::{CF_HDROP, ReleaseStgMedium};
        use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

        let (tx, rx) = mpsc::channel::<()>();
        let want = vec![PathBuf::from(r"C:\temp\from-zip\hello.txt")];
        let want_clone = want.clone();
        let handle = std::thread::spawn(move || {
            let _ = rx.recv();
            Ok(want_clone)
        });
        let resolved = std::sync::Arc::new(std::sync::OnceLock::new());
        let obj = deferred_data_object(handle, resolved.clone());

        let fmt = FORMATETC {
            cfFormat: CF_HDROP.0,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        // QueryGetData succeeds immediately even while extraction is still blocked.
        assert_eq!(unsafe { obj.QueryGetData(&fmt) }, S_OK);
        assert!(resolved.get().is_none(), "QueryGetData must not block on extraction");

        // The formats are listed at once too (issue 2365: a target that lists them saw none): the file list and the drop effect.
        let en = unsafe { obj.EnumFormatEtc(windows::Win32::System::Com::DATADIR_GET.0 as u32) }.expect("formats are listed");
        let mut listed = [FORMATETC::default(); 4];
        let mut got = 0u32;
        let _ = unsafe { en.Next(&mut listed, Some(&mut got)) };
        assert_eq!(got, 2);
        assert_eq!(listed[0].cfFormat, CF_HDROP.0);
        assert!(resolved.get().is_none(), "EnumFormatEtc must not block on extraction");

        // Unblock extraction and read CF_HDROP via GetData.
        tx.send(()).unwrap();
        let mut medium = unsafe { obj.GetData(&fmt) }.unwrap();
        let hdrop = HDROP(unsafe { medium.u.hGlobal }.0);
        let count = unsafe { DragQueryFileW(hdrop, u32::MAX, None) };
        assert_eq!(count, 1);
        let mut buf = vec![0u16; 260];
        let len = unsafe { DragQueryFileW(hdrop, 0, Some(&mut buf)) } as usize;
        assert_eq!(PathBuf::from(String::from_utf16_lossy(&buf[..len])), want[0]);
        unsafe { ReleaseStgMedium(&mut medium) };
        assert!(copy_only_at(&want, Instant::now()), "extracted paths are marked copy-only");
    }
}
