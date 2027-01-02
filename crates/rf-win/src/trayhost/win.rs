//! The real Windows side of the tray host. NOT RUN by any test or probe: starting it creates a window of class `Shell_TrayWnd`, sends
//! messages to Explorer's tray window and broadcasts `TaskbarCreated`. The only tests in this file read pictures through GDI from
//! icons they make themselves (no window, no message, nothing of the shell).
//!
//! What lives here, each behind a trait of `traits.rs` / `relay.rs`:
//! * [`Win32Finder`], [`Win32Sender`]: look up and send to Explorer's tray window (`SendMessageTimeout` with `SMTO_ABORTIFHUNG`);
//! * [`Win32Window`]: our `Shell_TrayWnd` (hidden unless asked) with its `TrayNotifyWnd` child; kept the first one a program finds with
//!   `SetWindowPos(HWND_TOPMOST)` on OUR window only (Explorer's is never moved, hidden or restyled); its rectangle, its child's
//!   rectangle and its window properties (`TaskbandHWND`: programs read it from the first `Shell_TrayWnd` to find the taskbar's
//!   button window) are copied from Explorer's, except that `TaskbandHWND` names our own taskband window while the dock's badges are
//!   on (`crate::dock::badges`);
//! * the taskband window: a message-only window that reads the badges programs put on their taskbar buttons and passes every message
//!   on to Explorer's taskbar buttons (`band_proc`);
//! * [`Win32Broadcast`]: `SendNotifyMessage(HWND_BROADCAST, TaskbarCreated)`, and the same to each message-only window;
//! * [`Win32Owners`]: `IsWindow`, `GetWindowThreadProcessId`, `AllowSetForegroundWindow`, `SendNotifyMessage` to an icon's owner;
//! * [`Win32Pixels`]: `GetIconInfo` + `GetDIBits`, with the arithmetic in `pixels.rs`;
//! * the host thread: window class, message loop, the window procedure.
//!
//! No COM is used anywhere in the tray host, so nothing here goes through `rf_win::sta`.
//!
//! THE WINDOW PROCEDURE. It can be entered again while it waits for Explorer (another program's `WM_COPYDATA` is delivered to a thread
//! inside `SendMessageTimeout`), so it keeps no `RefCell` borrowed across a call that can wait: the `Core` is behind an `Rc` that is
//! cloned out of its cell for the call, and the lifecycle's cell is borrowed only for the short window operations. A panic must not
//! cross the `extern "system"` boundary (that aborts the process): the whole procedure runs inside `catch_unwind`. That works in the
//! test and development profiles only; the release profile sets `panic = "abort"`, where `catch_unwind` is inert and a panic ends the
//! process (the window goes with it). What protects the messages there is the order in `core.rs` (Explorer has a message before any
//! code of ours that could panic runs).

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use crossbeam_channel::Receiver;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW, HBITMAP, HGDIOBJ, ReleaseDC};
use windows::Win32::System::DataExchange::{COPYDATASTRUCT, GlobalGetAtomNameW};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
use windows::Win32::UI::Shell::SHFreeShared;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EnumPropsExW, FindWindowExW, GWL_EXSTYLE, GWL_STYLE,
    FindWindowW, GetClassNameW, GetMessageW, GetPropW, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, HICON, HWND_BROADCAST, HWND_MESSAGE, HWND_TOPMOST, ICONINFO,
    IDC_ARROW, IsWindow, KillTimer, LWA_ALPHA, LoadCursorW, MSG, PM_REMOVE, PeekMessageW, PostMessageW, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW, RemovePropW,
    SET_WINDOW_POS_FLAGS, SMTO_ABORTIFHUNG, STYLESTRUCT, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SendMessageTimeoutW,
    SendNotifyMessageW, SetLayeredWindowAttributes, SetPropW, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, UnregisterClassW, WINDOWPOS, WM_CLOSE,
    WM_COPYDATA, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ENDSESSION, WM_QUERYENDSESSION, WM_SETTINGCHANGE, WM_STYLECHANGING, WM_TIMER, WM_WINDOWPOSCHANGING, WNDCLASSEXW,
    WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
    GetIconInfo, InSendMessage,
};
use windows::core::{BOOL, PCWSTR, PWSTR, w};

use super::core::{Core, CoreConfig};
use super::host::TrayHostConfig;
use super::handshake::Handshake;
use super::lifecycle::{EXPLORER_WAIT_MAX_POLLS, ExplorerWait, Lifecycle, TICK_MS, announcement_crashes, props_to_remove, should_mirror_prop, should_wait_for_explorer, wait_for_explorer};
use super::model::IconBitmap;
use super::pixels;
use super::relay::{MsgSender, RelayCore, TrayFinder};
use super::shared::{Shared, bump};
use super::traits::{Broadcast, IconPixels, OwnerSend, Raw, SystemClock, TrayWindow};
use crate::tray_wire::forward::{Method, Outcome, SelfIdentity, WM_TRAY_LOAD_IN_PROC, WindowInfo, method_for, shared_atom_owner_pid};
use crate::tray_wire::TRAY_CLASS;

/// How long a message passed on may wait for Explorer. The same 4 s as shell32's own wait for the taskbar: a shorter limit would fail
/// calls that would have succeeded, and Explorer would still process the message afterwards (a program that tries again adds twice).
pub const FORWARD_TIMEOUT_MS: u32 = 4000;

const TIMER_TICK: usize = 1;

fn hwnd_of(h: isize) -> HWND {
    HWND(h as *mut c_void)
}

// ---------------------------------------------------------------- finding and sending to Explorer's tray window

fn exe_file_name(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n);
        let _ = CloseHandle(h);
        r.ok()?;
        String::from_utf16_lossy(&buf[..n as usize]).rsplit(['\\', '/']).next().map(str::to_string)
    }
}

fn class_of(h: HWND) -> Option<String> {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    (n > 0).then(|| String::from_utf16_lossy(&buf[..n as usize]))
}

/// Upper bound on top-level `Shell_TrayWnd` windows scanned in a single lookup (guards against Z-order churn).
const MAX_TRAY_WINDOWS: usize = 64;

pub struct Win32Finder;

impl TrayFinder for Win32Finder {
    fn tray_windows(&self) -> Vec<WindowInfo> {
        // Walk top-level `Shell_TrayWnd` windows directly in the window manager instead of `EnumWindows` over every desktop window.
        // The class is still read back with `GetClassNameW` so behavior stays identical to the full scan.
        let mut out: Vec<WindowInfo> = Vec::new();
        let mut seen = [0isize; MAX_TRAY_WINDOWS];
        let mut seen_len = 0usize;
        let mut after = HWND::default();
        for _ in 0..MAX_TRAY_WINDOWS {
            let Ok(h) = (unsafe { FindWindowExW(None, Some(after), w!("Shell_TrayWnd"), PCWSTR::null()) }) else {
                break;
            };
            if h.0.is_null() {
                break;
            }
            after = h;
            let raw = h.0 as isize;
            if seen[..seen_len].contains(&raw) {
                break;
            }
            seen[seen_len] = raw;
            seen_len += 1;
            if let Some(class) = class_of(h)
                && class == TRAY_CLASS
            {
                let mut pid = 0u32;
                unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
                out.push(WindowInfo { hwnd: raw, class, pid, exe: exe_file_name(pid) });
            }
        }
        out
    }

    fn is_tray_window(&self, hwnd: isize) -> bool {
        let h = hwnd_of(hwnd);
        unsafe { IsWindow(Some(h)).as_bool() }.then(|| class_of(h)).flatten().is_some_and(|c| c == TRAY_CLASS)
    }
}

/// The first `Shell_TrayWnd` in z-order, without asking who owns it: the very call programs make (`FindWindow` by class, which stops
/// at the first match inside the window manager instead of walking every top-level window and copying its class name; the tick asks
/// every 250 ms).
pub(crate) fn first_tray_hwnd() -> Option<isize> {
    let h = unsafe { FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) }.ok()?;
    Some(h.0 as isize)
}

pub struct Win32Sender {
    pub timeout_ms: u32,
}

impl MsgSender for Win32Sender {
    fn send(&self, target: isize, raw: Raw) -> Outcome {
        let h = hwnd_of(target);
        unsafe {
            if !IsWindow(Some(h)).as_bool() {
                return Outcome::TargetGone;
            }
            let mut result = 0usize;
            let r = SendMessageTimeoutW(h, raw.msg, WPARAM(raw.wparam), LPARAM(raw.lparam), SMTO_ABORTIFHUNG, self.timeout_ms, Some(&mut result));
            if r.0 != 0 {
                Outcome::Delivered(result as isize)
            } else if IsWindow(Some(h)).as_bool() {
                Outcome::TimedOut
            } else {
                Outcome::TargetGone
            }
        }
    }

    fn send_without_waiting(&self, target: isize, raw: Raw) -> Outcome {
        let h = hwnd_of(target);
        unsafe {
            if !IsWindow(Some(h)).as_bool() {
                return Outcome::TargetGone;
            }
            // A time limit of 0: the message is queued with its data copied and nothing is waited for; no answer is read.
            let _ = SendMessageTimeoutW(h, raw.msg, WPARAM(raw.wparam), LPARAM(raw.lparam), SMTO_ABORTIFHUNG, 0, None);
            if IsWindow(Some(h)).as_bool() {
                Outcome::Posted
            } else {
                Outcome::TargetGone
            }
        }
    }

    fn is_from(&self, target: isize, raw: Raw) -> bool {
        // (shell32 puts the icon's window into wParam; only icon requests are looked at, a toolbar request needs Explorer's answer)
        if raw.msg != WM_COPYDATA || raw.wparam == 0 || raw.lparam == 0 {
            return false;
        }
        // SAFETY: the pointer is the sender's COPYDATASTRUCT, copied by the system and valid while our window procedure runs.
        let kind = unsafe { (*(raw.lparam as *const COPYDATASTRUCT)).dwData };
        if kind != crate::tray_wire::DW_NOTIFY_ICON {
            return false;
        }
        let thread = |h: isize| unsafe { GetWindowThreadProcessId(hwnd_of(h), None) };
        let sender = thread(raw.wparam as isize);
        sender != 0 && sender == thread(target)
    }

    fn post(&self, target: isize, raw: Raw) -> bool {
        unsafe { PostMessageW(Some(hwnd_of(target)), raw.msg, WPARAM(raw.wparam), LPARAM(raw.lparam)) }.is_ok()
    }
}

// ---------------------------------------------------------------- the owner of an icon

pub struct Win32Owners;

impl OwnerSend for Win32Owners {
    fn is_window(&self, hwnd: isize) -> bool {
        unsafe { IsWindow(Some(hwnd_of(hwnd))).as_bool() }
    }

    fn owner_pid(&self, hwnd: isize) -> Option<u32> {
        let mut pid = 0u32;
        let tid = unsafe { GetWindowThreadProcessId(hwnd_of(hwnd), Some(&mut pid)) };
        (tid != 0 && pid != 0).then_some(pid)
    }

    fn owner_exe(&self, pid: u32) -> Option<String> {
        exe_file_name(pid)
    }

    fn allow_foreground(&self, pid: u32) {
        let _ = unsafe { AllowSetForegroundWindow(pid) };
    }

    fn send_notify(&self, hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> bool {
        match unsafe { SendNotifyMessageW(hwnd_of(hwnd), msg, WPARAM(wparam), LPARAM(lparam)) } {
            Ok(()) => true,
            Err(e) => {
                // Said once, with Windows' reason and no name: a report of "the icon does nothing" then has a line to go by (access
                // denied is a program that runs as administrator and does not let the message in). Once, because the pointer
                // moving over such an icon sends a message at every move.
                static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    log::warn!("tray host: a message for an icon's program could not be sent (said once in a run): {e}");
                }
                false
            }
        }
    }
}

// ---------------------------------------------------------------- the broadcast

#[derive(Clone, Copy)]
pub struct Win32Broadcast {
    pub taskbar_created: u32,
}

impl Broadcast for Win32Broadcast {
    fn taskbar_created(&mut self) {
        if self.taskbar_created != 0 {
            unsafe {
                let _ = SendNotifyMessageW(HWND_BROADCAST, self.taskbar_created, WPARAM(0), LPARAM(0));
            }
            let told = tell_message_only_windows(self.taskbar_created);
            log::info!("tray host: TaskbarCreated also sent to {told} message-only windows");
            crate::dock::toolbar::tell_all_buttons_are_there();
        }
    }
}

/// Whether `TaskbarCreated` must not be sent to window `h` by its handle, because its program crashes on it (issue 8034).
pub(crate) fn must_not_hear_announcement(h: HWND) -> bool {
    class_of(h).is_some_and(|c| announcement_crashes(&c))
}

/// Sends `msg` to every message-only window of another process. A broadcast reaches top-level windows only, and some programs keep
/// their tray icon on a message-only window (NVIDIA's display container does, `NotificationIconWindowClass`): they never heard the
/// announcement and never added their icon to the host (issue 768, 2 of 11 icons in the dock). A window that did not register the
/// message ignores it, as it ignores the broadcast; the ones that crash on it are left out ([`must_not_hear_announcement`]). Returns
/// how many were sent to.
fn tell_message_only_windows(msg: u32) -> usize {
    let own = std::process::id();
    let mut told = 0;
    let mut after = HWND::default();
    // (bounded: a system has some hundreds; the list cannot loop, but a cap keeps a changing list from running long)
    for _ in 0..4096 {
        let Ok(h) = (unsafe { FindWindowExW(Some(HWND_MESSAGE), Some(after), PCWSTR::null(), PCWSTR::null()) }) else { break };
        if h.0.is_null() {
            break;
        }
        after = h;
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        if pid != 0 && pid != own && !must_not_hear_announcement(h) && unsafe { SendNotifyMessageW(h, msg, WPARAM(0), LPARAM(0)) }.is_ok() {
            told += 1;
        }
    }
    told
}

// ---------------------------------------------------------------- pixels

pub struct Win32Pixels;

fn bitmap_size(h: HBITMAP) -> Option<(u32, u32)> {
    let mut bm = BITMAP::default();
    let n = unsafe { GetObjectW(HGDIOBJ(h.0), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _)) };
    (n != 0 && bm.bmWidth > 0 && bm.bmHeight > 0).then_some((bm.bmWidth as u32, bm.bmHeight as u32))
}

/// The pixels of a bitmap as 32-bit BGRA rows, top-down.
fn dib32(bmp: HBITMAP, w: u32, rows: u32) -> Option<Vec<u8>> {
    let mut data = vec![0u8; (w as usize).checked_mul(rows as usize)?.checked_mul(4)?];
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(rows as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        let dc = GetDC(None);
        let lines = GetDIBits(dc, bmp, 0, rows, Some(data.as_mut_ptr() as *mut _), &mut bmi, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        (lines as u32 == rows).then_some(data)
    }
}

fn read_icon(hicon: isize) -> Option<IconBitmap> {
    let icon = HICON(hicon as *mut c_void);
    let mut ii = ICONINFO::default();
    unsafe { GetIconInfo(icon, &mut ii) }.ok()?;
    let result = (|| {
        if !ii.hbmColor.is_invalid() {
            let (w, h) = bitmap_size(ii.hbmColor)?;
            if w > pixels::MAX_SOURCE_PX || h > pixels::MAX_SOURCE_PX {
                return None;
            }
            let color = dib32(ii.hbmColor, w, h)?;
            let mask = if ii.hbmMask.is_invalid() { None } else { dib32(ii.hbmMask, w, h) };
            let bgra = pixels::from_color_and_mask(&color, mask.as_deref(), w, h)?;
            pixels::to_icon_bitmap(bgra, w, h)
        } else {
            // a monochrome icon: one bitmap, twice as tall as the picture
            let (w, rows) = bitmap_size(ii.hbmMask)?;
            let h = rows / 2;
            if h == 0 || w > pixels::MAX_SOURCE_PX || h > pixels::MAX_SOURCE_PX {
                return None;
            }
            let mask = dib32(ii.hbmMask, w, h * 2)?;
            let bgra = pixels::from_monochrome(&mask, w, h)?;
            pixels::to_icon_bitmap(bgra, w, h)
        }
    })();
    unsafe {
        if !ii.hbmColor.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(ii.hbmColor.0));
        }
        if !ii.hbmMask.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(ii.hbmMask.0));
        }
    }
    result
}

impl IconPixels for Win32Pixels {
    fn read(&self, hicon: isize) -> Option<IconBitmap> {
        if hicon == 0 {
            return None;
        }
        read_icon(hicon)
    }
}

// ---------------------------------------------------------------- our window

/// The string-named properties of Explorer's tray window (name with its NUL, and the handle-sized value). Which of them are copied
/// onto ours is `lifecycle::should_mirror_prop`.
fn explorer_props(explorer: HWND) -> Vec<(Vec<u16>, isize)> {
    unsafe extern "system" fn cb(_: HWND, name: PCWSTR, data: HANDLE, user: usize) -> BOOL {
        // (a property named by an atom has the atom in the low word of the pointer: skip those)
        if (name.0 as usize) <= 0xFFFF || name.0.is_null() {
            return BOOL(1);
        }
        let out = unsafe { &mut *(user as *mut Vec<(Vec<u16>, isize)>) };
        let mut v = Vec::new();
        let mut p = name.0;
        unsafe {
            while *p != 0 && v.len() < 256 {
                v.push(*p);
                p = p.add(1);
            }
        }
        v.push(0);
        out.push((v, data.0 as isize));
        BOOL(1)
    }
    let mut out: Vec<(Vec<u16>, isize)> = Vec::new();
    unsafe {
        EnumPropsExW(explorer, Some(cb), LPARAM(&mut out as *mut _ as isize));
    }
    out
}

/// What a read-only look at a tray window shows (for the windowless probe): no message is sent to it.
#[derive(Clone, Debug, Default)]
pub struct TrayWindowFacts {
    pub rect: [i32; 4],
    pub ex_style: u32,
    pub visible: bool,
    pub child_rect: Option<[i32; 4]>,
    /// Names of its string-named window properties (`TaskbandHWND`, ...), not their values.
    pub props: Vec<String>,
}

/// `GetWindowRect`, `GetWindowLongPtr`, `IsWindowVisible`, `FindWindowEx` and `EnumPropsEx` on a window: queries that read the window
/// manager's own data and send nothing to the window or its program.
pub fn read_only_facts(hwnd: isize) -> TrayWindowFacts {
    use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
    let h = hwnd_of(hwnd);
    let mut f = TrayWindowFacts::default();
    unsafe {
        let mut r = RECT::default();
        if GetWindowRect(h, &mut r).is_ok() {
            f.rect = [r.left, r.top, r.right, r.bottom];
        }
        f.ex_style = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
        f.visible = IsWindowVisible(h).as_bool();
        if let Ok(c) = FindWindowExW(Some(h), None, w!("TrayNotifyWnd"), PCWSTR::null()) {
            let mut cr = RECT::default();
            if GetWindowRect(c, &mut cr).is_ok() {
                f.child_rect = Some([cr.left, cr.top, cr.right, cr.bottom]);
            }
        }
    }
    f.props = explorer_props(h).into_iter().map(|(name, _)| String::from_utf16_lossy(&name[..name.len().saturating_sub(1)])).collect();
    f
}

/// The id `RegisterWindowMessage("TaskbarCreated")` gives in this session (0 if it cannot be had). Registering a name that exists only
/// looks it up.
pub fn taskbar_created_id() -> u32 {
    unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) }
}

pub struct Win32Window {
    hwnd: Option<HWND>,
    child: Option<HWND>,
    /// The taskband window (see `band_proc`); made with the main window, destroyed with it.
    band: Option<HWND>,
    visible: bool,
    /// Names of the properties set on our window (removed before it is destroyed).
    props: Vec<Vec<u16>>,
    class_registered: bool,
}

impl Win32Window {
    pub fn new(visible: bool) -> Win32Window {
        Win32Window { hwnd: None, child: None, band: None, visible, props: Vec::new(), class_registered: false }
    }

    /// Removes the properties, forgets the handle, destroys the window. Called by the window procedure for `WM_CLOSE` (so the handle
    /// is forgotten there and a later `destroy` finds nothing to destroy a second time on a dead, possibly reused, handle) and by
    /// `destroy`. Safe when there is no window.
    pub fn destroy_window(&mut self) {
        unsafe {
            if let Some(h) = self.hwnd.take() {
                // Drain any queued `SHEnableServiceObject` (`WM_USER + 238`) messages before `DestroyWindow` discards them,
                // so their `SHAllocShared` global atoms and section handles do not leak past process exit.
                let mut qmsg = MSG::default();
                while PeekMessageW(&mut qmsg, Some(h), WM_TRAY_LOAD_IN_PROC, WM_TRAY_LOAD_IN_PROC, PM_REMOVE).as_bool() {
                    reclaim_own_shared_handle(qmsg.lParam.0);
                }
                // (a property set on a window is removed before the window goes, or its name's atom stays behind)
                for name in self.props.drain(..) {
                    let _ = RemovePropW(h, PCWSTR(name.as_ptr()));
                }
                // the child goes with its parent
                self.child = None;
                let _ = DestroyWindow(h);
            }
            if let Some(b) = self.band.take() {
                let _ = DestroyWindow(b);
                EXPLORER_BAND.with(|e| e.set(0));
                // (nothing takes a badge away any more)
                crate::dock::badges::clear();
                crate::dock::toolbar::clear();
            }
        }
    }
}

impl TrayWindow for Win32Window {
    fn create(&mut self) -> Result<(), String> {
        if self.hwnd.is_some() {
            return Ok(());
        }
        unsafe {
            let hinst = GetModuleHandleW(None).map_err(|e| format!("module handle: {e}"))?;
            let arrow = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
            let class = w!("Shell_TrayWnd");
            let wc = WNDCLASSEXW { cbSize: size_of::<WNDCLASSEXW>() as u32, style: CS_DBLCLKS, lpfnWndProc: Some(wndproc), hInstance: hinst.into(), hCursor: arrow, lpszClassName: class, ..Default::default() };
            if RegisterClassExW(&wc) == 0 && windows::Win32::Foundation::GetLastError() != windows::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS {
                return Err(format!("RegisterClassExW: {}", windows::core::Error::from_thread()));
            }
            let child_class = w!("TrayNotifyWnd");
            let cc = WNDCLASSEXW { cbSize: size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(child_proc), hInstance: hinst.into(), hCursor: arrow, lpszClassName: child_class, ..Default::default() };
            let _ = RegisterClassExW(&cc);
            self.class_registered = true;
            // 1x1, hidden and click-through; `mirror` gives it Explorer's rectangle
            let hwnd = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT, class, w!(""), WS_POPUP | WS_CLIPCHILDREN | WS_CLIPSIBLINGS, 0, 0, 1, 1, None, None, Some(hinst.into()), None)
                .map_err(|e| format!("CreateWindowExW: {e}"))?;
            self.hwnd = Some(hwnd);
            self.child = CreateWindowExW(Default::default(), child_class, w!(""), WS_CHILD, 0, 0, 1, 1, Some(hwnd), None, Some(hinst.into()), None).ok();
            let bc = WNDCLASSEXW { cbSize: size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(band_proc), hInstance: hinst.into(), lpszClassName: BAND_CLASS_W, ..Default::default() };
            let _ = RegisterClassExW(&bc);
            // (no band window, no badges: the taskband stays Explorer's)
            self.band = CreateWindowExW(Default::default(), BAND_CLASS_W, w!(""), Default::default(), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(hinst.into()), None)
                .map_err(|e| log::warn!("tray host: no taskband window, so no badges: {e}"))
                .ok();
            if self.visible {
                // click-through and almost invisible: the taskbar underneath keeps working
                let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0) as isize);
                let _ = SetLayeredWindowAttributes(hwnd, Default::default(), 1, LWA_ALPHA);
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
        }
        Ok(())
    }

    fn destroy(&mut self) {
        self.destroy_window();
        unsafe {
            if self.class_registered {
                self.class_registered = false;
                if let Ok(hinst) = GetModuleHandleW(None) {
                    let _ = UnregisterClassW(CHILD_CLASS_W, Some(hinst.into()));
                    let _ = UnregisterClassW(BAND_CLASS_W, Some(hinst.into()));
                    let _ = UnregisterClassW(w!("Shell_TrayWnd"), Some(hinst.into()));
                }
            }
        }
    }

    fn is_first(&mut self) -> bool {
        self.hwnd.is_some_and(|h| first_tray_hwnd() == Some(h.0 as isize))
    }

    fn raise(&mut self) {
        if crate::dock::island::topmost_suppressed() {
            return;
        }
        if let Some(h) = self.hwnd {
            // OUR window only; Explorer's is never touched
            unsafe {
                let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    }

    fn mirror(&mut self, explorer_tray: Option<isize>) {
        let Some(me) = self.hwnd else { return };
        let Some(t) = explorer_tray else {
            // No Explorer (rustyfiles as the Windows shell): there is no taskbar to copy the facts from, and the one programs need
            // most was never set at all: `TaskbandHWND`, the window their taskbar calls go to. So no badge ever reached the dock
            // in shell mode (reported on the rustyfiles Discord for Discord and Teams; measured on Windows 11 26300 as the shell
            // with the setting on: our `Shell_TrayWnd` had no such property). Our own taskband window is named whether or not the
            // dock wants the badges: with nothing named, a program's `ITaskbarList` could not start at all, and HiBit Uninstaller
            // showed "Could not initialize taskbar" (E_NOTIMPL) on every scan (issue 5741). The window reads a badge only while
            // the setting is on.
            EXPLORER_BAND.with(|e| e.set(0));
            // Our window stands where the Dock's reserved band is, hidden: a program that reads the taskbar's place from the window
            // (`GetWindowRect` of `Shell_TrayWnd`) finds the band, as the answers to `SHAppBarMessage` give it (issue 4468). Called
            // again when the work area changes (WM_SETTINGCHANGE), so it follows the Dock.
            if let Some((_, r)) = super::appbar_server::AppBarServer::band(&Win32AppBar) {
                unsafe {
                    let _ = SetWindowPos(me, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE | SWP_NOZORDER);
                }
            }
            let mut name = TASKBAND_W.to_vec();
            name.push(0);
            let value = self.band.map_or(0, |b| b.0 as isize);
            unsafe {
                let now = GetPropW(me, PCWSTR(name.as_ptr())).0 as isize;
                if value == 0 {
                    if now != 0 {
                        let _ = RemovePropW(me, PCWSTR(name.as_ptr()));
                        self.props.retain(|p| *p != name);
                    }
                } else if now != value && SetPropW(me, PCWSTR(name.as_ptr()), Some(HANDLE(value as *mut c_void))).is_ok() && !self.props.contains(&name) {
                    self.props.push(name);
                }
            }
            return;
        };
        let ex = hwnd_of(t);
        unsafe {
            let mut r = RECT::default();
            if GetWindowRect(ex, &mut r).is_ok() {
                let _ = SetWindowPos(me, None, r.left, r.top, (r.right - r.left).max(1), (r.bottom - r.top).max(1), SWP_NOZORDER | SWP_NOACTIVATE);
                if let (Some(child), Ok(ec)) = (self.child, FindWindowExW(Some(ex), None, w!("TrayNotifyWnd"), PCWSTR::null())) {
                    let mut cr = RECT::default();
                    if GetWindowRect(ec, &mut cr).is_ok() {
                        let _ = SetWindowPos(child, None, cr.left - r.left, cr.top - r.top, (cr.right - cr.left).max(1), (cr.bottom - cr.top).max(1), SWP_NOZORDER | SWP_NOACTIVATE);
                    }
                }
            }
            let theirs = explorer_props(ex);
            let their_names: Vec<Vec<u16>> = theirs.iter().map(|(n, _)| n.clone()).collect();
            for gone in props_to_remove(&self.props, &their_names) {
                // (a fact Explorer withdrew)
                let _ = RemovePropW(me, PCWSTR(gone.as_ptr()));
                self.props.retain(|p| *p != gone);
            }
            for (name, value) in theirs {
                // (only the properties that state a fact about the taskbar; the OLE, accessibility and edge-docking ones belong to
                // Explorer's own window and mean nothing on ours)
                if !should_mirror_prop(&String::from_utf16_lossy(&name[..name.len().saturating_sub(1)])) {
                    continue;
                }
                // (programs send their taskbar buttons' badges and progress to the window this names: ours while the dock wants the
                // badges, which passes everything on to Explorer's; Explorer's own otherwise)
                let value = if name[..name.len().saturating_sub(1)] == *TASKBAND_W {
                    EXPLORER_BAND.with(|e| e.set(value));
                    crate::dock::badges::taskband(crate::dock::badges::enabled() || crate::dock::toolbar::enabled(), self.band.map_or(0, |b| b.0 as isize), value)
                } else {
                    value
                };
                // (read back first: only a property that differs is written)
                let now = GetPropW(me, PCWSTR(name.as_ptr()));
                if now.0 as isize != value && SetPropW(me, PCWSTR(name.as_ptr()), Some(HANDLE(value as *mut c_void))).is_ok() && !self.props.contains(&name) {
                    self.props.push(name);
                }
            }
        }
    }

    fn hwnd(&self) -> Option<isize> {
        self.hwnd.map(|h| h.0 as isize)
    }
}

const CHILD_CLASS_W: PCWSTR = w!("TrayNotifyWnd");
const BAND_CLASS_W: PCWSTR = w!("RustyfilesTaskband");
/// "TaskbandHWND" in UTF-16, without its NUL.
const TASKBAND_W: &[u16] = &[84, 97, 115, 107, 98, 97, 110, 100, 72, 87, 78, 68];

thread_local! {
    /// Explorer's taskbar buttons' window, as Explorer's `Shell_TrayWnd` last named it (0: none).
    static EXPLORER_BAND: Cell<isize> = const { Cell::new(0) };
}

/// Whether `value`, as a program sent it, can name a block of shared memory of ours. On Windows 11 it is an atom whose name holds the
/// process it is for (`atom_owner`); an older Windows sends the handle itself, duplicated into our process, and only the atom was
/// taken (Spotify's buttons never came on Windows 10, 1.3.6-beta.4; not measured there). Pure.
fn names_our_block(value: isize, atom_owner: Option<u32>, pid: u32) -> bool {
    match atom_owner {
        Some(owner) => owner == pid,
        None => value > 0 && value <= i32::MAX as isize && value % 4 == 0,
    }
}

// A cross-process toolbar is a shared shell block belonging to our tray host (`names_our_block`).
// Copy at most seven records from the mapped page before the call returns. Only the sending app
// frees this block. What can't be read is written in the log: a program shows no sign of it.
fn thumbnail_buttons(msg: u32, wp: WPARAM, lp: LPARAM) {
    use crate::dock::toolbar;
    use windows::Win32::System::Memory::{VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_MAPPED, PAGE_READONLY, PAGE_READWRITE};
    use windows::Win32::UI::Shell::{SHLockShared, SHUnlockShared};
    if !toolbar::enabled() || !matches!(msg, toolbar::ADD | toolbar::UPDATE) {
        return;
    }
    let pid = std::process::id();
    let atom_owner = if (0xc000..=0xffff).contains(&lp.0) {
        let mut name = [0u16; 64];
        let len = unsafe { GlobalGetAtomNameW(lp.0 as u16, &mut name) } as usize;
        (len == 32).then(|| shared_atom_owner_pid(&String::from_utf16_lossy(&name[..len]))).flatten()
    } else {
        None
    };
    let unread = |why: &str| log::info!("taskband: the preview buttons of window {:#x} were not read, {why} ({:#x})", wp.0, lp.0);
    if !names_our_block(lp.0, atom_owner, pid) { return unread("not a block of ours"); }
    let mut bytes = [0u8; toolbar::CAPACITY];
    unsafe {
        let p = SHLockShared(HANDLE(lp.0 as _), pid);
        if p.is_null() { return unread("the block can't be opened"); }
        let mut info = MEMORY_BASIC_INFORMATION::default();
        let ok = VirtualQuery(Some(p), &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) != 0
            && info.Type == MEM_MAPPED && matches!(info.Protect, PAGE_READONLY | PAGE_READWRITE)
            && (p as usize).saturating_sub(info.BaseAddress as usize).saturating_add(bytes.len()) <= info.RegionSize;
        if ok { std::ptr::copy_nonoverlapping(p.cast::<u8>(), bytes.as_mut_ptr(), bytes.len()); }
        let _ = SHUnlockShared(p);
        if !ok { return unread("the block has another shape"); }
    }
    toolbar::receive(wp.0 as isize, msg == toolbar::ADD, &bytes, read_icon);
}

/// How long a taskband call waits for Explorer's answer: not at all inside another wait of this thread.
fn band_timeout(nested: bool) -> u32 {
    if nested { 0 } else { FORWARD_TIMEOUT_MS }
}

/// The taskband window's procedure. Programs that found our `Shell_TrayWnd` while it named this window send it their
/// `ITaskbarList` calls (`crate::dock::badges` has the numbers). Every one of them goes on to Explorer's taskbar buttons, the
/// way it came (sent or posted), whatever the setting says now: a program that found this window keeps using it. Then a badge is
/// read for the dock while its icon is still valid (the sender waits for our answer). `WM_COPYDATA` is passed on too, in case a
/// Windows version sends a call with data that way.
unsafe extern "system" fn band_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg < 0x0400 && msg != WM_COPYDATA {
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    let _ = catch_unwind(|| thumbnail_buttons(msg, wp, lp));
    let explorer = EXPLORER_BAND.with(Cell::get);
    let mut answer = 0usize;
    if explorer != 0 {
        unsafe {
            if InSendMessage().as_bool() || msg == WM_COPYDATA {
                // (a call that came in while this thread waits for Explorer is passed on without waiting, as the relay does: each wait
                // inside a wait took more of this thread's stack, and a program that keeps calling while Explorer is slow, or that
                // Explorer calls back for, could use all of it up. Found while looking at issue 9419, a stack overflow of the Dock)
                let wait = super::relay::WaitScope::enter();
                let _ = SendMessageTimeoutW(hwnd_of(explorer), msg, wp, lp, SMTO_ABORTIFHUNG, band_timeout(wait.nested), Some(&mut answer));
            } else {
                let _ = PostMessageW(Some(hwnd_of(explorer)), msg, wp, lp);
            }
        }
    }
    if msg == crate::dock::badges::MSG_OVERLAY && crate::dock::badges::enabled() {
        let _ = catch_unwind(|| {
            let picture = if lp.0 == 0 { None } else { read_icon(lp.0) };
            crate::dock::badges::overlay(wp.0 as isize, picture, |h| unsafe { IsWindow(Some(hwnd_of(h))).as_bool() });
        });
    }
    LRESULT(answer as isize)
}

// ---------------------------------------------------------------- the window procedure

thread_local! {
    static CORE: RefCell<Option<Rc<Core>>> = const { RefCell::new(None) };
    static LIFE: RefCell<Option<Lifecycle<Win32Window, Win32Broadcast>>> = const { RefCell::new(None) };
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
    /// Whether this tray host window is permitted to become visible (`RUSTYFILES_TRAY_VISIBLE`).
    static ALLOW_VISIBLE: Cell<bool> = const { Cell::new(false) };
}

/// Strips `SWP_SHOWWINDOW` from `WM_WINDOWPOSCHANGING` flags while the tray host is configured to stay hidden,
/// preventing external `ShowWindow` / `SetWindowPos` calls on `Shell_TrayWnd` from exposing our hidden window (issue #4872).
fn window_pos_changing_flags(flags: u32, allow_visible: bool) -> u32 {
    if allow_visible { flags } else { flags & !SWP_SHOWWINDOW.0 }
}

/// Strips `WS_VISIBLE` from `WM_STYLECHANGING` (`GWL_STYLE`) while the tray host is configured to stay hidden (issue #4872).
fn style_changing_bits(style_new: u32, allow_visible: bool) -> u32 {
    if allow_visible { style_new } else { style_new & !WS_VISIBLE.0 }
}

fn core_rc() -> Option<Rc<Core>> {
    CORE.with(|c| c.try_borrow().ok().and_then(|g| g.clone()))
}

unsafe extern "system" fn child_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match catch_unwind(AssertUnwindSafe(|| wndproc_inner(hwnd, msg, wp, lp))) {
        Ok(r) => r,
        Err(_) => {
            log::error!("tray host: the window procedure panicked (message {msg:#x}); the message is dropped");
            match msg {
                WM_COPYDATA => LRESULT(0),
                _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
            }
        }
    }
}

fn wndproc_inner(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let tc = TASKBAR_CREATED.with(Cell::get);
    match msg {
        WM_WINDOWPOSCHANGING => {
            let pos = lp.0 as *mut WINDOWPOS;
            if !pos.is_null() {
                // SAFETY: Windows passes a valid `WINDOWPOS` pointer for `WM_WINDOWPOSCHANGING`.
                let pos = unsafe { &mut *pos };
                pos.flags = SET_WINDOW_POS_FLAGS(window_pos_changing_flags(pos.flags.0, ALLOW_VISIBLE.with(Cell::get)));
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_STYLECHANGING if (wp.0 as i32) == GWL_STYLE.0 => {
            let st = lp.0 as *mut STYLESTRUCT;
            if !st.is_null() {
                // SAFETY: Windows passes a valid `STYLESTRUCT` pointer for `WM_STYLECHANGING`.
                let st = unsafe { &mut *st };
                st.styleNew = style_changing_bits(st.styleNew, ALLOW_VISIBLE.with(Cell::get));
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_COPYDATA => {
            let Some(core) = core_rc() else { return LRESULT(0) };
            // the COPYDATASTRUCT and its data are valid until this returns
            let cds = lp.0 as *const COPYDATASTRUCT;
            if cds.is_null() {
                return LRESULT(0);
            }
            let (dw_data, cb, ptr) = unsafe { ((*cds).dwData, (*cds).cbData as usize, (*cds).lpData as *const u8) };
            let bytes: &[u8] = if cb == 0 || ptr.is_null() { &[] } else { unsafe { std::slice::from_raw_parts(ptr, cb) } };
            let answer = core.on_copydata(dw_data, bytes, Raw { msg, wparam: wp.0, lparam: lp.0 });
            // Explorer had the request and raised its own window meanwhile: ours goes back in front BEFORE the sender gets its
            // answer, or its next call finds Explorer's window first (see `Lifecycle::keep_first`). The tick alone came too late.
            let raised = LIFE.with(|l| l.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(|life| life.keep_first()))).unwrap_or(false);
            if raised {
                bump(&core.shared.counters.raised);
            }
            LRESULT(answer)
        }
        WM_TIMER if wp.0 == TIMER_TICK => {
            tick();
            LRESULT(0)
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE => {
            let explorer = core_rc().and_then(|c| c.explorer_tray());
            LIFE.with(|l| {
                if let Ok(mut g) = l.try_borrow_mut()
                    && let Some(life) = g.as_mut()
                {
                    life.window_mut().mirror(explorer);
                }
            });
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_QUERYENDSESSION => LRESULT(1),
        WM_ENDSESSION => {
            if wp.0 != 0 {
                destroy_own(hwnd);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            destroy_own(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_TICK);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        m if tc != 0 && m == tc => {
            // Explorer made its taskbar: the model stays (programs add their icons again and it merges them)
            if let Some(core) = core_rc() {
                core.on_taskbar_created();
                let explorer = core.explorer_tray();
                LIFE.with(|l| {
                    if let Ok(mut g) = l.try_borrow_mut()
                        && let Some(life) = g.as_mut()
                    {
                        life.on_taskbar_created(explorer);
                    }
                });
            }
            LRESULT(0)
        }
        _ => match method_for(msg, tc) {
            Method::Local => {
                note_local(msg);
                unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
            }
            m => {
                let ans = match core_rc() {
                    Some(core) => core.on_other(Raw { msg, wparam: wp.0, lparam: lp.0 }, m),
                    None => 0,
                };
                if msg == WM_TRAY_LOAD_IN_PROC {
                    reclaim_own_shared_handle(lp.0);
                }
                LRESULT(ans)
            }
        },
    }
}

/// Frees an `SHAllocShared` cross-process handle carried by `WM_TRAY_LOAD_IN_PROC` (`WM_USER + 238`) if it still belongs to our
/// process after handling/relay. `shell32!SHEnableServiceObject` allocates a 20-byte `{ CLSID, flags }` block in the `Shell_TrayWnd`
/// owner's process via `SHAllocShared` (creating a `MARC` global atom + duplicated section handle) and posts it to `Shell_TrayWnd`,
/// transferring ownership to the receiver. When Explorer's `Shell_TrayWnd` is absent (shell mode), hung, or fails to open our
/// process, Explorer never frees that handle, leaking the section handle and permanently exhausting the 16,384-slot Windows Global
/// Atom Table. Checking the `MARC` magic and our own PID guarantees we never touch unrelated atoms or handles Explorer already freed.
fn reclaim_own_shared_handle(lparam: isize) -> bool {
    let raw = lparam as usize;
    if !(0xC000..=0xFFFF).contains(&raw) {
        return false;
    }
    let mut buf = [0u16; 64];
    let len = unsafe { GlobalGetAtomNameW(raw as u16, &mut buf) } as usize;
    if len == 0 || len >= buf.len() {
        return false;
    }
    let Ok(name) = String::from_utf16(&buf[..len]) else {
        return false;
    };
    let own_pid = std::process::id();
    if shared_atom_owner_pid(&name) != Some(own_pid) {
        return false;
    }
    unsafe { SHFreeShared(HANDLE(raw as *mut c_void), own_pid).is_ok() }
}

/// Destroys our window through the lifecycle's window object, so that the object forgets the handle (see `destroy_window`). Falls
/// back to destroying the handle itself if the lifecycle's cell is borrowed or empty.
fn destroy_own(hwnd: HWND) {
    let done = LIFE.with(|l| match l.try_borrow_mut() {
        Ok(mut g) => match g.as_mut() {
            Some(life) => {
                life.window_mut().destroy_window();
                true
            }
            None => false,
        },
        Err(_) => false,
    });
    if !done {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

/// A message that was NOT passed on to Explorer's window (`forward::method_for` says `Local`) is counted when it can have come from
/// somebody else: a registered message (0xC000 and up; broadcasts such as `TaskbarCreated` are handled before this) or one sent by
/// another thread. Our own window's housekeeping messages (creation, size, position) come from our thread and are not counted. The
/// numbers say whether anything addresses the first `Shell_TrayWnd` with messages the host does not pass on (see the document).
fn note_local(msg: u32) {
    let Some(core) = core_rc() else { return };
    let c = &core.shared.counters;
    if msg >= 0xC000 {
        bump(&c.local_registered);
    } else if unsafe { InSendMessage() }.as_bool() {
        bump(&c.local_sent_by_others);
    }
}

fn tick() {
    let Some(core) = core_rc() else { return };
    core.shared.beat();
    core.end_unshown_balloons();
    // Only probe Explorer's tray window on ticks that will actually mirror it (`MIRROR_EVERY`), outside the lifecycle's cell.
    let need_explorer = LIFE.with(|l| l.try_borrow().ok().and_then(|g| g.as_ref().map(|life| life.next_tick_mirrors())).unwrap_or(false));
    let explorer = if need_explorer { core.explorer_tray() } else { None };
    let work = LIFE.with(|l| l.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(|life| life.tick(explorer))));
    if let Some(work) = work
        && work.raised
    {
        // (how often the keeper has to put ours back in front: if Explorer fights for the first place this number grows)
        bump(&core.shared.counters.raised);
    }
    if let Some(work) = work
        && work.sweep
    {
        let n = core.sweep();
        if n > 0 {
            log::debug!("tray host: {n} icon(s) dropped, their windows are gone");
        }
    }
}

// ---------------------------------------------------------------- the host thread

/// One host per process.
static RUNNING: AtomicBool = AtomicBool::new(false);

/// Starts the host thread and waits (at most 5 s) for it to say that its window exists. Returns the thread and a channel that gets a
/// message when the thread has ended. If the host is too slow, the starter gives up through `hs` and the host closes the window it
/// makes late (see `handshake`): a start that reported an error leaves no window behind.
pub(crate) fn spawn(cfg: &TrayHostConfig, shared: Arc<Shared>, hs: Arc<Handshake>) -> Result<(JoinHandle<()>, Receiver<()>), String> {
    if RUNNING.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        return Err("a tray host is already running in this process".into());
    }
    let (ready_tx, ready_rx) = crossbeam_channel::bounded::<Result<(), String>>(1);
    let (done_tx, done_rx) = crossbeam_channel::bounded::<()>(1);
    let cfg = cfg.clone();
    let hs_thread = hs.clone();
    let spawned = std::thread::Builder::new().name("rf-tray-host".into()).spawn(move || {
        let r = catch_unwind(AssertUnwindSafe(|| host_thread(&cfg, shared, &hs_thread, &ready_tx)));
        if r.is_err() {
            let _ = ready_tx.send(Err("the tray host thread panicked".into()));
        }
        // (thread-local destructors run after this: the lifecycle drops there, which destroys the window and broadcasts)
        hs_thread.cleared();
        RUNNING.store(false, Ordering::SeqCst);
        let _ = done_tx.send(());
    });
    let handle = match spawned {
        Ok(h) => h,
        Err(e) => {
            RUNNING.store(false, Ordering::SeqCst);
            return Err(format!("cannot start the tray host thread: {e}"));
        }
    };
    match ready_rx.recv_timeout(std::time::Duration::from_secs(5)) {
        Ok(Ok(())) => Ok((handle, done_rx)),
        Ok(Err(e)) => Err(e),
        Err(_) => {
            // the host is slow, not dead: whatever window it makes or has made is closed, by us if it exists, by the host if not yet
            request_close(hs.give_up());
            Err("the tray host did not start in time".into())
        }
    }
}

/// Asks the host's window to close (from any thread). The thread then destroys the window, ends its loop, and broadcasts.
pub(crate) fn request_close(hwnd: isize) {
    if hwnd != 0 {
        unsafe {
            let _ = PostMessageW(Some(hwnd_of(hwnd)), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

fn host_thread(cfg: &TrayHostConfig, shared: Arc<Shared>, hs: &Handshake, ready: &crossbeam_channel::Sender<Result<(), String>>) {
    unsafe {
        // physical pixels: the rectangles copied from Explorer's windows must match what programs compute from them
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    if hs.gave_up() {
        // (the starter stopped waiting before we began: no window is made)
        return;
    }
    let tc = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    TASKBAR_CREATED.with(|c| c.set(tc));
    ALLOW_VISIBLE.with(|v| v.set(cfg.visible));
    let exe = std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_else(|| "rustyfiles.exe".into());
    let relay = RelayCore::new(Win32Finder, Win32Sender { timeout_ms: FORWARD_TIMEOUT_MS }, SelfIdentity { hwnd: 0, pid: std::process::id(), exe });
    let core_cfg = CoreConfig {
        log_only: cfg.log_only,
        rect_packing: if cfg.log_only { None } else { cfg.rect_packing },
        answer_first_add_as_explorer: std::env::var("RUSTYFILES_TRAY_ANSWER_AS_EXPLORER").is_ok_and(|v| v.trim() == "1"),
    };
    let core = Rc::new(Core::new(shared, core_cfg, Box::new(relay), Box::new(Win32Pixels), Arc::new(Win32Owners), Box::new(SystemClock)));
    core.set_appbar_server(Box::new(Win32AppBar));
    // the procedure needs the core and the lifecycle BEFORE the window exists (messages arrive during creation)
    CORE.with(|c| *c.borrow_mut() = Some(core.clone()));
    let mut life = Lifecycle::new(Win32Window::new(cfg.visible), Win32Broadcast { taskbar_created: tc }, cfg.broadcast_on_start);
    let shell_mode = std::env::var_os(crate::shellhost::ready::VAR).is_some();
    let mut explorer = if shell_mode { core.explorer_tray() } else { ready_explorer_tray(&core) };
    let mut ready_sent = false;
    if should_wait_for_explorer(shell_mode, explorer) {
        // Release the UI thread right away (`win::spawn` waits up to 5 s on `ready`) and wait off-thread until Explorer creates
        // its taskbar at sign-in so we do not create a competing `Shell_TrayWnd` ahead of Explorer (issue 4145).
        let _ = ready.send(Ok(()));
        ready_sent = true;
        log::info!("tray host: waiting for Explorer's tray window before creating ours");
        match wait_for_explorer(
            EXPLORER_WAIT_MAX_POLLS,
            || ready_explorer_tray(&core),
            || core.shared.beat(),
            || hs.wait_gave_up(std::time::Duration::from_millis(u64::from(TICK_MS))),
        ) {
            ExplorerWait::Found(h) => {
                explorer = Some(h);
            }
            ExplorerWait::Cancelled => {
                CORE.with(|c| *c.borrow_mut() = None);
                log::info!("tray host: stopped while waiting for Explorer's tray window");
                return;
            }
            ExplorerWait::TimedOut => {
                explorer = core.explorer_tray();
                log::warn!("tray host: Explorer's tray window did not appear in time; starting without it");
            }
        }
    }
    if hs.gave_up() {
        CORE.with(|c| *c.borrow_mut() = None);
        return;
    }
    if let Err(e) = life.start(explorer) {
        if !ready_sent {
            let _ = ready.send(Err(e));
        } else {
            log::warn!("tray host: could not start after waiting for Explorer: {e}");
        }
        CORE.with(|c| *c.borrow_mut() = None);
        return;
    }
    let me = life.window().hwnd().unwrap_or(0);
    core.set_self(me);
    LIFE.with(|l| *l.borrow_mut() = Some(life));
    // Only now ask programs to add their icons again, and with no borrow of LIFE held: a program that answers by deleting its
    // icon at once (the tray-icon crate, ShareX) makes Explorer raise its window, and the window procedure needs LIFE to put ours
    // back in front before that program's add, or the add goes to Explorer and the icon never shows in the dock (issue 7848).
    let announcer = LIFE.with(|l| l.borrow_mut().as_mut().and_then(|life| life.announcer()));
    if let Some(mut announcer) = announcer {
        announcer.taskbar_created();
    }
    let closed_meanwhile = hs.published(me);
    log::info!(
        "tray host: window made{}; Explorer's tray window {}",
        if cfg.log_only { " (log-only: no picture or label is read)" } else { "" },
        if explorer.is_some() { "found" } else { "not found" }
    );
    unsafe {
        SetTimer(Some(hwnd_of(me)), TIMER_TICK, TICK_MS, None);
    }
    if closed_meanwhile {
        // (the starter gave up while the window was being made: it is closed by our own message loop, which ends and unwinds as usual)
        request_close(me);
    }
    if !ready_sent {
        let _ = ready.send(Ok(()));
    }

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // the window is gone (WM_DESTROY ended the loop): Explorer's tray window is first again; now ask the programs to add their icons
    // again, which they do to Explorer's window
    LIFE.with(|l| {
        if let Some(mut life) = l.borrow_mut().take() {
            life.stop();
        }
    });
    CORE.with(|c| *c.borrow_mut() = None);
    ALLOW_VISIBLE.with(|v| v.set(false));
    log::info!("tray host: window destroyed, programs asked to add their icons again");
}

/// Explorer's `Shell_TrayWnd` once Explorer has finished setting its `TaskbandHWND` property on it (issue 4145), so we do not step
/// in front of a half-initialised taskbar during sign-in.
fn ready_explorer_tray(core: &Core) -> Option<isize> {
    let hwnd = core.explorer_tray()?;
    let mut prop = TASKBAND_W.to_vec();
    prop.push(0);
    let has_taskband = unsafe { !GetPropW(hwnd_of(hwnd), PCWSTR(prop.as_ptr())).0.is_null() };
    has_taskband.then_some(hwnd)
}

#[cfg(test)]
mod band_tests {
    use super::*;
    use crate::trayhost::relay::WaitScope;

    #[test]
    fn a_taskband_call_inside_another_wait_does_not_wait() {
        let outer = WaitScope::enter();
        assert_eq!(band_timeout(outer.nested), FORWARD_TIMEOUT_MS);
        {
            let inner = WaitScope::enter();
            assert_eq!(band_timeout(inner.nested), 0);
        }
        drop(outer);
        assert_eq!(band_timeout(WaitScope::enter().nested), FORWARD_TIMEOUT_MS);
    }
}

#[cfg(test)]
mod gdi_tests {
    //! Reads pictures through GDI from icons made here. No window, no message, nothing of the shell.
    use super::*;
    use windows::Win32::Graphics::Gdi::CreateBitmap;
    use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, DestroyIcon};

    unsafe fn make_icon(color: Option<(&[u8], i32, i32)>, mask_bits: &[u8], mask_w: i32, mask_h: i32) -> HICON {
        unsafe {
            let hbm_mask = CreateBitmap(mask_w, mask_h, 1, 1, Some(mask_bits.as_ptr() as *const _));
            let hbm_color = match color {
                Some((px, w, h)) => CreateBitmap(w, h, 1, 32, Some(px.as_ptr() as *const _)),
                None => HBITMAP::default(),
            };
            let ii = ICONINFO { fIcon: BOOL(1), xHotspot: 0, yHotspot: 0, hbmMask: hbm_mask, hbmColor: hbm_color };
            let icon = CreateIconIndirect(&ii).expect("an icon from two bitmaps");
            let _ = DeleteObject(HGDIOBJ(hbm_mask.0));
            if !hbm_color.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(hbm_color.0));
            }
            icon
        }
    }

    #[test]
    fn a_block_of_preview_buttons_comes_as_an_atom_or_as_a_handle() {
        // Windows 11: an atom that says whose it is
        assert!(names_our_block(0xc123, Some(7), 7));
        assert!(!names_our_block(0xc123, Some(8), 7), "another program's");
        // an older Windows: a handle in our process, always a multiple of four
        assert!(names_our_block(0x4f8, None, 7));
        for no in [0, -1, -4, 0x4f9, i32::MAX as isize + 5] {
            assert!(!names_our_block(no, None, 7), "{no}");
        }
    }

    #[test]
    fn a_colour_icon_with_alpha_is_read_back() {
        // 16x16, left half opaque red, right half fully transparent
        let mut px = vec![0u8; 16 * 16 * 4];
        for y in 0..16 {
            for x in 0..16 {
                let o = (y * 16 + x) * 4;
                if x < 8 {
                    px[o..o + 4].copy_from_slice(&[0, 0, 255, 255]);
                }
            }
        }
        let mask = vec![0u8; 2 * 16]; // 1bpp, 16 px = 2 bytes per row, all zero
        let icon = unsafe { make_icon(Some((&px, 16, 16)), &mask, 16, 16) };
        let bmp = read_icon(icon.0 as isize).expect("the picture");
        unsafe {
            let _ = DestroyIcon(icon);
        }
        assert_eq!((bmp.width, bmp.height), (16, 16));
        assert_eq!(&bmp.bgra[0..4], &[0, 0, 255, 255], "left pixel: opaque red");
        assert_eq!(bmp.bgra[(15 * 4) + 3], 0, "right pixel: transparent");
    }

    #[test]
    fn a_large_icon_is_shrunk_to_64() {
        let px = vec![200u8; 128 * 128 * 4];
        let mask = vec![0u8; 16 * 128];
        let icon = unsafe { make_icon(Some((&px, 128, 128)), &mask, 128, 128) };
        let bmp = read_icon(icon.0 as isize).expect("the picture");
        unsafe {
            let _ = DestroyIcon(icon);
        }
        assert_eq!((bmp.width, bmp.height), (64, 64));
    }

    /// An icon as big as an app's one 1024 x 1024 picture (what an Electron app hands over when that is all it has): read and
    /// shrunk, not left out. It used to be refused for its size, and the tray showed a question mark in its place.
    #[test]
    fn a_1024_px_icon_is_read_and_shrunk() {
        let (w, h) = (1024usize, 1024usize);
        // left half opaque red, right half transparent
        let mut px = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w / 2 {
                let o = (y * w + x) * 4;
                px[o..o + 4].copy_from_slice(&[0, 0, 255, 255]);
            }
        }
        let mask = vec![0u8; (w / 8) * h];
        let icon = unsafe { make_icon(Some((&px, w as i32, h as i32)), &mask, w as i32, h as i32) };
        let bmp = read_icon(icon.0 as isize).expect("the picture of a 1024 px icon");
        unsafe {
            let _ = DestroyIcon(icon);
        }
        assert_eq!((bmp.width, bmp.height), (64, 64));
        assert_eq!(&bmp.bgra[0..4], &[0, 0, 255, 255], "left: opaque red");
        assert_eq!(bmp.bgra[(63 * 4) + 3], 0, "right: transparent");
    }

    #[test]
    fn a_monochrome_icon_is_read_back() {
        // 8x8: AND plane (top) all 1 = transparent except the first row, XOR plane (bottom) all 0. Every row of a 1-bit bitmap is
        // padded to a whole word: two bytes
        let mut bits = Vec::new();
        for row in 0..16 {
            let word: [u8; 2] = match row {
                0 => [0x00, 0x00],
                1..=7 => [0xFF, 0xFF],
                _ => [0x00, 0x00],
            };
            bits.extend_from_slice(&word);
        }
        let icon = unsafe { make_icon(None, &bits, 8, 16) };
        let bmp = read_icon(icon.0 as isize).expect("the picture");
        unsafe {
            let _ = DestroyIcon(icon);
        }
        assert_eq!((bmp.width, bmp.height), (8, 8));
        assert_eq!(&bmp.bgra[0..4], &[0, 0, 0, 255], "AND 0, XOR 0: black");
        assert_eq!(bmp.bgra[(8 * 4) + 3], 0, "second row: transparent");
    }

    #[test]
    fn a_null_or_bad_handle_gives_nothing() {
        assert!(Win32Pixels.read(0).is_none());
        assert!(Win32Pixels.read(0x1234_5678).is_none());
    }

    #[test]
    fn hidden_tray_host_strips_show_requests_unless_visible_is_enabled() {
        let with_show = SWP_SHOWWINDOW.0 | SWP_NOACTIVATE.0 | SWP_NOMOVE.0 | SWP_NOSIZE.0;
        assert_eq!(window_pos_changing_flags(with_show, false), SWP_NOACTIVATE.0 | SWP_NOMOVE.0 | SWP_NOSIZE.0);
        assert_eq!(window_pos_changing_flags(with_show, true), with_show);

        let with_visible = WS_POPUP.0 | WS_CLIPCHILDREN.0 | WS_CLIPSIBLINGS.0 | WS_VISIBLE.0;
        assert_eq!(style_changing_bits(with_visible, false), WS_POPUP.0 | WS_CLIPCHILDREN.0 | WS_CLIPSIBLINGS.0);
        assert_eq!(style_changing_bits(with_visible, true), with_visible);
    }

    #[test]
    fn reclaim_own_shared_handle_ignores_non_atoms_and_unrelated_atoms() {
        use windows::Win32::System::DataExchange::{GlobalAddAtomW, GlobalDeleteAtom};
        assert!(!reclaim_own_shared_handle(0));
        assert!(!reclaim_own_shared_handle(0x1234));
        assert!(!reclaim_own_shared_handle(-1));
        let atom = unsafe { GlobalAddAtomW(w!("rustyfiles_test_non_marc_atom")) };
        assert!(atom >= 0xC000);
        assert!(!reclaim_own_shared_handle(atom as isize), "unrelated global atoms must never be freed");
        let mut buf = [0u16; 64];
        let len = unsafe { GlobalGetAtomNameW(atom, &mut buf) } as usize;
        assert_eq!(String::from_utf16_lossy(&buf[..len]), "rustyfiles_test_non_marc_atom");
        unsafe {
            GlobalDeleteAtom(atom);
        }
    }
}

/// The window code's half of `appbar_server` (issue 4468): the primary monitor's band, and the write into a request's shared block.
struct Win32AppBar;

impl super::appbar_server::AppBarServer for Win32AppBar {
    fn band(&self) -> Option<(u32, crate::tray_wire::Rect)> {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint};
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        // SAFETY: a monitor handle Windows just gave, and an info block of the size it says.
        unsafe {
            let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            if !GetMonitorInfoW(mon, &mut info).as_bool() {
                return None;
            }
        }
        let r = |r: RECT| crate::tray_wire::Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
        super::appbar_server::band_of(r(info.rcMonitor), r(info.rcWork))
    }

    fn write(&self, req: &crate::tray_wire::appbar::AppBarRequest, edge: u32, rect: crate::tray_wire::Rect) -> bool {
        use windows::Win32::UI::Shell::{SHLockShared, SHUnlockShared};
        // SAFETY: the handle and the process id come with the request; `SHLockShared` checks them and gives null for a bad pair. The
        // block is at least the `APPBARDATA` shell32 allocated for the answer, and is released before this returns.
        unsafe {
            let p = SHLockShared(HANDLE(req.shared_memory as isize as *mut c_void), req.source_pid);
            if p.is_null() {
                return false;
            }
            let abd = std::slice::from_raw_parts_mut(p as *mut u8, crate::tray_wire::appbar::ABD_LEN);
            let written = crate::tray_wire::appbar::write_reply(abd, edge, rect);
            let _ = SHUnlockShared(p);
            written
        }
    }

    fn full_screen(&self) -> bool {
        crate::dock::fullscreen::foreground_is_fullscreen()
    }

    fn monitor(&self, rect: Option<crate::tray_wire::Rect>) -> isize {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint, MonitorFromRect};
        // SAFETY: both only read the values they are given.
        let mon = match rect {
            Some(r) => unsafe { MonitorFromRect(&RECT { left: r.left, top: r.top, right: r.right, bottom: r.bottom }, MONITOR_DEFAULTTONEAREST) },
            None => unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) },
        };
        mon.0 as isize
    }

    fn window_exists(&self, hwnd: isize) -> bool {
        // SAFETY: a check of a handle; any value is allowed.
        unsafe { IsWindow(Some(HWND(hwnd as *mut c_void))).as_bool() }
    }
}
