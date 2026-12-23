//! Ask Windows' immersive shell to show its input panel without changing the foreground app.

use std::sync::Mutex;

use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, IServiceProvider};
use windows::core::{GUID, HRESULT, IUnknown_Vtbl, Interface, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Emoji = 1,
    Clipboard = 3,
}

impl View {
    pub const fn shortcut(self) -> &'static str {
        match self {
            Self::Emoji => "win+.",
            Self::Clipboard => "win+v",
        }
    }
}

const IMMERSIVE_SHELL: GUID = GUID::from_u128(0xc2f03a33_21f5_47fa_b4bb_156362a2f239);

windows_core::imp::define_interface!(ITouchKeyboardExperienceManager, ITouchKeyboardExperienceManager_Vtbl, 0x9516d866_ca0f_40ca_8997_efa618b50f99);

#[repr(C)]
pub struct ITouchKeyboardExperienceManager_Vtbl {
    base__: IUnknown_Vtbl,
    unused: usize,
    on_shell_hotkey: unsafe extern "system" fn(*mut std::ffi::c_void, i32) -> HRESULT,
}

/// Local to this logon session. Creating a named object never waits for another
/// host to release it. Only the creator keeps a handle, even across a crash.
pub fn try_claim() -> Option<crate::single_instance::InstanceGuard> {
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::w;
    unsafe {
        let handle = CreateMutexW(None, false, w!("Local\\rustyfiles-input-panel")).ok()?;
        let exists = GetLastError() == ERROR_ALREADY_EXISTS;
        let guard = crate::single_instance::InstanceGuard(handle);
        (!exists).then_some(guard)
    }
}

/// May wait on Windows. Call on a background thread, never in the keyboard hook or on the UI thread.
pub fn show(view: View) -> Result<()> {
    show_if(view, || true)
}

/// Resolving the shell service can outlast the foreground window or a second press.
pub fn show_if(view: View, still_wanted: impl FnOnce() -> bool) -> Result<()> {
    if super::mode::detect() != super::ShellMode::Shell {
        return Ok(());
    }
    show_after_capture(view, still_wanted)
}

/// Only for a press already consumed by our hook. Explorer cannot answer it now.
pub fn show_after_capture(view: View, still_wanted: impl FnOnce() -> bool) -> Result<()> {
    // A stalled shell request must not tie up more workers or queue up requests for a later foreground window.
    static REQUEST: Mutex<()> = Mutex::new(());
    let _request = REQUEST.try_lock().map_err(|_| windows::core::Error::from_hresult(HRESULT::from_win32(windows::Win32::Foundation::ERROR_BUSY.0)))?;

    // Issue 1097: Explorer's hotkey handling calls this immersive-shell service. ShellAppRuntime is already
    // started by the replacement shell, so ask its service to open the view for the app that still has focus.
    // SAFETY: this thread owns the COM initialization and drops its interfaces before uninitializing it.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let result = (|| {
            let shell: IServiceProvider = CoCreateInstance(&IMMERSIVE_SHELL, None, CLSCTX_LOCAL_SERVER)?;
            let manager: ITouchKeyboardExperienceManager = shell.QueryService(&ITouchKeyboardExperienceManager::IID)?;
            if still_wanted() {
                (manager.vtable().on_shell_hotkey)(manager.as_raw(), view as i32).ok()?;
            }
            Ok(())
        })();
        CoUninitialize();
        result
    }
}

/// Win+Space with no Explorer: asks the window in front to switch to the next keyboard layout, as Windows 10's own input
/// switcher (part of Explorer) does. False when no window is in front. Posted, not sent: a program that hangs holds nothing up.
pub fn next_keyboard_layout() -> bool {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, PostMessageW, WM_INPUTLANGCHANGEREQUEST};
    // INPUTLANGCHANGE_FORWARD with HKL_NEXT: "the next layout in the list", whichever one is active now
    const INPUTLANGCHANGE_FORWARD: usize = 0x0002;
    const HKL_NEXT: isize = 1;
    unsafe {
        let front = GetForegroundWindow();
        if front.0.is_null() {
            return false;
        }
        PostMessageW(Some(front), WM_INPUTLANGCHANGEREQUEST, WPARAM(INPUTLANGCHANGE_FORWARD), LPARAM(HKL_NEXT)).is_ok()
    }
}
