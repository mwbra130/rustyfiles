//! The small switches of the control centre's row of quick buttons that have something to switch: Windows' dark mode, "keep the PC
//! awake" and the power mode. (The other buttons of that row only open a page or a panel of Windows.)
//!
//! Each write is the user's press and nothing else.
//!
//! * DARK MODE is the two values Windows' own Settings write ("Choose your mode": the apps' and the system's), followed by the
//!   broadcast that tells the running programs. One button for both, as macOS has it.
//! * KEEP AWAKE is `SetThreadExecutionState` (the screen stays on, the PC does not go to sleep by itself), which belongs to the
//!   thread that asked: a thread of its own holds it for as long as the button is lit and gives it back when it is pressed again.
//!   It is the dock's process that holds it, so it ends with the dock; nothing is written anywhere.
//! * THE POWER MODE (Settings > System > Power: best power efficiency, balanced, best performance) is the "overlay" of the active
//!   power plan. Its two calls are exports of `powrprof.dll` that Microsoft's headers do not declare, in every Windows since 10
//!   version 1709; they are looked up when first needed, so a Windows without them only has no such button. A power plan that
//!   has no overlays (High performance, Ultimate) answers the reading with an error or an all-zero GUID over a known actual
//!   overlay, and the button is left out too.

use std::sync::{Arc, Mutex};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::Duration;

use windows::Win32::Foundation::{HMODULE, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::GetProcAddress;
use windows::Win32::System::Power::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
use windows::Win32::UI::WindowsAndMessaging::{HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE};
use windows::core::{GUID, s, w};

use super::Subscription;

// ------------------------------------------------------------------ dark mode

const PERSONALIZE: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

/// The two values of a mode, as Windows' own Settings write them (1 is light).
pub fn theme_values(dark: bool) -> [(&'static str, u32); 2] {
    let light = u32::from(!dark);
    [("AppsUseLightTheme", light), ("SystemUsesLightTheme", light)]
}

/// Whether programs are in dark mode now (no value: Windows' default, light).
pub fn is_dark() -> bool {
    windows_registry::CURRENT_USER.open(PERSONALIZE).ok().and_then(|k| k.get_u32("AppsUseLightTheme").ok()) == Some(0)
}

/// The user pressed the button: switches Windows to dark or to light, on a thread of its own (telling every program takes a
/// moment).
pub fn set_dark(dark: bool) {
    let spawned = std::thread::Builder::new().name("rf-theme".into()).spawn(move || {
        let Ok(key) = windows_registry::CURRENT_USER.create(PERSONALIZE) else {
            log::warn!("theme: the key could not be opened");
            return;
        };
        for (name, value) in theme_values(dark) {
            if let Err(e) = key.set_u32(name, value) {
                log::warn!("theme: {name} was not written: {e}");
            }
        }
        unsafe {
            // (what Windows' own Settings send; a program that does not answer is not waited for)
            let what = w!("ImmersiveColorSet");
            let _ = SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, WPARAM(0), LPARAM(what.as_ptr() as isize), SMTO_ABORTIFHUNG, 200, None);
        }
    });
    if let Err(e) = spawned {
        log::warn!("theme: the thread did not start: {e}");
    }
}

// ------------------------------------------------------------------ keep awake

/// The thread that holds the PC awake is told to let go by this sender being dropped.
static AWAKE: Mutex<Option<Sender<()>>> = Mutex::new(None);

pub fn is_awake() -> bool {
    AWAKE.lock().map(|h| h.is_some()).unwrap_or(false)
}

/// The user pressed the button: holds the screen and the PC awake, or lets go.
pub fn set_awake(on: bool) {
    let Ok(mut hold) = AWAKE.lock() else { return };
    match (on, hold.is_some()) {
        (true, false) => {
            let (tx, rx) = channel::<()>();
            let spawned = std::thread::Builder::new().name("rf-awake".into()).spawn(move || unsafe {
                SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED);
                // (until the sender goes)
                let _ = rx.recv();
                SetThreadExecutionState(ES_CONTINUOUS);
            });
            match spawned {
                Ok(_) => *hold = Some(tx),
                Err(e) => log::warn!("awake: the thread did not start: {e}"),
            }
        }
        (false, true) => *hold = None,
        _ => {}
    }
}

// ------------------------------------------------------------------ the power mode

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerMode {
    Efficiency,
    Balanced,
    Performance,
}

const EFFICIENCY: GUID = GUID::from_u128(0x961cc777_2547_4f9d_8174_7d86181b8a7a);
const PERFORMANCE: GUID = GUID::from_u128(0xded574b5_45a0_4f42_8737_46345c09c238);

/// The mode an overlay is. The plan with no overlay over it is "balanced"; an overlay this does not know (older Windows had a
/// fourth between two of these) is shown as balanced too, and a press from there goes on to "performance".
pub fn mode_of(overlay: &GUID) -> PowerMode {
    if *overlay == EFFICIENCY {
        PowerMode::Efficiency
    } else if *overlay == PERFORMANCE {
        PowerMode::Performance
    } else {
        PowerMode::Balanced
    }
}

pub fn overlay_of(mode: PowerMode) -> GUID {
    match mode {
        PowerMode::Efficiency => EFFICIENCY,
        PowerMode::Balanced => GUID::zeroed(),
        PowerMode::Performance => PERFORMANCE,
    }
}

/// What a press on the button goes to: balanced, performance, efficiency, and round again.
pub fn next_mode(now: PowerMode) -> PowerMode {
    match now {
        PowerMode::Balanced => PowerMode::Performance,
        PowerMode::Performance => PowerMode::Efficiency,
        PowerMode::Efficiency => PowerMode::Balanced,
    }
}

type OverlayCall = unsafe extern "system" fn(*mut GUID) -> u32;

/// One of `powrprof.dll`'s calls, looked up by name once and kept (see the module docs).
/// Every panel read looked the library and the name up again.
fn overlay_call(name: windows::core::PCSTR) -> Option<OverlayCall> {
    static KEPT: [std::sync::OnceLock<Option<usize>>; 3] = [std::sync::OnceLock::new(), std::sync::OnceLock::new(), std::sync::OnceLock::new()];
    let slot = match unsafe { std::ffi::CStr::from_ptr(name.0 as *const std::ffi::c_char) }.to_str().ok()? {
        "PowerGetEffectiveOverlayScheme" => 0,
        "PowerGetActualOverlayScheme" => 1,
        "PowerSetActiveOverlayScheme" => 2,
        _ => return None,
    };
    let found = *KEPT[slot].get_or_init(|| unsafe {
        let lib: HMODULE = crate::load_system_dll(w!("powrprof.dll")).ok()?;
        GetProcAddress(lib, name).map(|f| f as usize)
    });
    // SAFETY: both exports take one pointer to a GUID and return a Win32 error code
    found.map(|f| unsafe { std::mem::transmute::<usize, OverlayCall>(f) })
}

/// The mode from the two readings, or `None` where there is none to show. A plan with no overlays does not always answer
/// the effective reading with an error: on Ultimate Performance it can succeed with an all-zero GUID while the actual
/// overlay is performance (#5451), and reading that zero as balanced put the button back to "balanced" seconds after a
/// press. An effective zero over a known actual overlay is that case, so the button is left out, as intended above.
pub fn mode_from(effective: &GUID, actual: &GUID) -> Option<PowerMode> {
    if *effective == GUID::zeroed() && (*actual == EFFICIENCY || *actual == PERFORMANCE) {
        None
    } else {
        Some(mode_of(effective))
    }
}

/// The power mode now; `None` where Windows has none to tell (see the module docs). Where no mode is set, the active plan tells:
/// the classic "High performance" and "Power saver" plans have no modes, and the button said "balanced" over them (a Discord
/// report from Windows 10, 2027-01-01).
pub fn power_mode() -> Option<PowerMode> {
    let mode = overlay_mode()?;
    Some(if mode == PowerMode::Balanced { mode_of_plan(plan_kind(&active_plan())) } else { mode })
}

/// What a plan is when no mode is set over it, from its kind: 0 is a power saver, 1 a high performance plan (Ultimate Performance
/// too), 2 a balanced one. Pure.
fn mode_of_plan(kind: Option<u32>) -> PowerMode {
    match kind {
        Some(0) => PowerMode::Efficiency,
        Some(1) => PowerMode::Performance,
        _ => PowerMode::Balanced,
    }
}

/// The kind a plan names itself (its "personality"). A copy of a plan has an id of its own and keeps the kind.
fn plan_kind(plan: &str) -> Option<u32> {
    type ReadAc = unsafe extern "system" fn(*const core::ffi::c_void, *const GUID, *const GUID, *const GUID, *mut u32) -> u32;
    const NO_SUBGROUP: GUID = GUID::from_u128(0xfea3413e_7e05_4911_9a71_700331f1c294);
    const PERSONALITY: GUID = GUID::from_u128(0x245d8541_3943_4422_b025_13a784f679b7);
    let plan = GUID::from_u128(u128::from_str_radix(&plan.trim_matches(['{', '}']).replace('-', ""), 16).ok()?);
    let mut kind = 0u32;
    let code = unsafe {
        let lib: HMODULE = crate::load_system_dll(w!("powrprof.dll")).ok()?;
        let f = GetProcAddress(lib, s!("PowerReadACValueIndex"))?;
        // SAFETY: the documented signature: the root key (null), three GUIDs and the value to fill
        let read = std::mem::transmute::<unsafe extern "system" fn() -> isize, ReadAc>(f);
        read(std::ptr::null(), &plan, &NO_SUBGROUP, &PERSONALITY, &mut kind)
    };
    (code == 0).then_some(kind)
}

/// The mode Windows keeps over the plan, whatever the plan itself is.
fn overlay_mode() -> Option<PowerMode> {
    let read = overlay_call(s!("PowerGetEffectiveOverlayScheme"))?;
    let mut overlay = GUID::zeroed();
    if unsafe { read(&mut overlay) } != 0 {
        return None;
    }
    // (the actual overlay only tells the overlay-less plan apart, see mode_from; without it the old reading stands)
    let mut actual = GUID::zeroed();
    if let Some(read_actual) = overlay_call(s!("PowerGetActualOverlayScheme")) {
        if unsafe { read_actual(&mut actual) } != 0 {
            actual = GUID::zeroed();
        }
    }
    mode_from(&overlay, &actual)
}

/// The user pressed the button: asks Windows for that power mode. True when Windows took it.
pub fn set_power_mode(mode: PowerMode) -> bool {
    let Some(write) = overlay_call(s!("PowerSetActiveOverlayScheme")) else { return false };
    let mut overlay = overlay_of(mode);
    let code = unsafe { write(&mut overlay) };
    if code != 0 {
        log::warn!("power mode: Windows did not take {mode:?} ({code})");
        return false;
    }
    if mode != PowerMode::Balanced && !stayed(&active_plan(), overlay_mode()) {
        // WHY (issue 8027): a plan with no modes (Ultimate Performance) takes the call and works as before. The mode stayed
        // stored over it, which reads as "no mode to show": the button left the panel for good, restarts included.
        let mut none = GUID::zeroed();
        let code = unsafe { write(&mut none) };
        log::warn!("power mode: the active plan has no power modes; {mode:?} was taken back ({code})");
        return false;
    }
    true
}

const BALANCED_PLAN: &str = "381b4222-f694-41f0-9685-ff5bb260df2e";

/// Whether a mode just asked for stands: always on the Balanced plan (where the modes belong), elsewhere only when there is
/// still a mode to read afterwards. Pure.
fn stayed(plan: &str, after: Option<PowerMode>) -> bool {
    plan.eq_ignore_ascii_case(BALANCED_PLAN) || after.is_some()
}

/// The active power plan's id as Windows keeps it; empty when it cannot be read.
fn active_plan() -> String {
    windows_registry::LOCAL_MACHINE
        .open(r"SYSTEM\CurrentControlSet\Control\Power\User\PowerSchemes")
        .ok()
        .and_then(|k| k.get_string("ActivePowerScheme").ok())
        .unwrap_or_default()
}

// ------------------------------------------------------------------ Night light, Do not disturb, Airplane mode (read-only)

const NIGHT_LIGHT_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\CloudStore\Store\DefaultAccount\Current\default$windows.data.bluelightreduction.bluelightreductionstate\windows.data.bluelightreduction.bluelightreductionstate";
const QUIET_HOURS_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\CloudStore\Store\DefaultAccount\Current\default$windows.data.donotdisturb.quiethourssettings";
const AIRPLANE_KEY: &str = r"SYSTEM\CurrentControlSet\Control\RadioManagement\SystemRadioState";

/// Whether Windows' CloudStore Night light state record says Night light is on. Pure.
pub fn night_light_from_bytes(data: &[u8]) -> bool {
    data.len() >= 25
        && data[..4] == [0x43, 0x42, 0x01, 0x00]
        && data[18] == 0x15
        && data[19..23] == [0x43, 0x42, 0x01, 0x00]
        && data[23] == 0x10
        && data[24] == 0x00
}

/// Whether Windows Night light is currently on (read-only).
pub fn is_night_light() -> bool {
    let Ok(key) = windows_registry::CURRENT_USER.open(NIGHT_LIGHT_KEY) else { return false };
    let Ok(raw) = key.get_value("Data") else { return false };
    night_light_from_bytes(&raw)
}

/// Whether Windows Do not disturb (quiet hours) is currently on (read-only).
pub fn is_focus() -> bool {
    !crate::toasts::mute::banners_enabled()
}

/// Whether Windows Airplane mode is currently on (read-only).
pub fn is_airplane() -> bool {
    windows_registry::LOCAL_MACHINE.open(AIRPLANE_KEY).ok().and_then(|k| k.get_u32("").ok()) == Some(1)
}

/// Snapshot of the Windows states reflected by the Control Centre's quick buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct SystemToggles {
    pub dark: bool,
    pub power: Option<PowerMode>,
    pub night_light: bool,
    pub focus: bool,
    pub airplane: bool,
}

/// Reads all quick-button system states once (blocks briefly; call off the UI thread).
pub fn read_all() -> SystemToggles {
    SystemToggles {
        dark: is_dark(),
        power: power_mode(),
        night_light: is_night_light(),
        focus: is_focus(),
        airplane: is_airplane(),
    }
}

enum ToggleMsg {
    Read,
    Quit,
}

/// Watches Dark mode, Night light, Airplane mode, Do not disturb and Power mode while the Control Centre is open.
/// Registry keys trigger an immediate re-read via `RegNotifyChangeKeyValue`, with a 2 s fallback for power overlay and COM quiet hours.
pub fn subscribe(callback: impl Fn(&SystemToggles) + Send + Sync + 'static) -> Subscription {
    let (tx, rx) = channel::<ToggleMsg>();
    let wake = tx.clone();
    let spawned = std::thread::Builder::new().name("rf-toggles".into()).spawn(move || {
        let _reg = crate::desktop::regnotify::watch_hive_keys(
            &[
                (HKEY_CURRENT_USER, PERSONALIZE),
                (HKEY_CURRENT_USER, NIGHT_LIGHT_KEY),
                (HKEY_CURRENT_USER, QUIET_HOURS_KEY),
                (HKEY_LOCAL_MACHINE, AIRPLANE_KEY),
            ],
            true,
            Arc::new(move |_| {
                let _ = wake.send(ToggleMsg::Read);
            }),
        );
        let mut shown: Option<SystemToggles> = None;
        let mut read_and_tell = |shown: &mut Option<SystemToggles>| {
            let now = read_all();
            if shown.as_ref() != Some(&now) {
                callback(&now);
                *shown = Some(now);
            }
        };
        read_and_tell(&mut shown);
        loop {
            match rx.recv_timeout(Duration::from_secs(2)) {
                Ok(ToggleMsg::Quit) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(ToggleMsg::Read) => {
                    // coalesce rapid multi-value registry writes (such as dark mode writing both theme keys)
                    while let Ok(msg) = rx.recv_timeout(Duration::from_millis(50)) {
                        if matches!(msg, ToggleMsg::Quit) {
                            return;
                        }
                    }
                    read_and_tell(&mut shown);
                }
                Err(RecvTimeoutError::Timeout) => read_and_tell(&mut shown),
            }
        }
    });
    if let Err(e) = spawned {
        log::warn!("toggles: the thread did not start: {e}");
    }
    Subscription::new(move || {
        let _ = tx.send(ToggleMsg::Quit);
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_mode_a_plan_cannot_hold_is_not_taken_as_set() {
        let ultimate = "0e3dc9bb-8e5b-4ebb-941e-a708c6165f28";
        assert!(!super::stayed(ultimate, None));
        assert!(super::stayed(ultimate, Some(super::PowerMode::Performance)), "a maker's plan that has modes");
        assert!(super::stayed("381B4222-F694-41F0-9685-FF5BB260DF2E", None));
    }

    use super::*;

    #[test]
    fn dark_mode_is_the_two_values_windows_writes() {
        assert_eq!(theme_values(true), [("AppsUseLightTheme", 0), ("SystemUsesLightTheme", 0)]);
        assert_eq!(theme_values(false), [("AppsUseLightTheme", 1), ("SystemUsesLightTheme", 1)]);
    }

    #[test]
    fn the_pc_is_held_awake_while_asked_and_let_go_after() {
        assert!(!is_awake());
        set_awake(true);
        assert!(is_awake());
        // (asked again: still one hold)
        set_awake(true);
        assert!(is_awake());
        set_awake(false);
        assert!(!is_awake());
        set_awake(false);
        assert!(!is_awake());
    }

    #[test]
    fn the_power_modes_are_three_overlays_and_a_press_goes_round_them() {
        for m in [PowerMode::Efficiency, PowerMode::Balanced, PowerMode::Performance] {
            assert_eq!(mode_of(&overlay_of(m)), m);
        }
        assert_eq!(overlay_of(PowerMode::Balanced), GUID::zeroed());
        // an overlay nobody here knows is shown as balanced
        assert_eq!(mode_of(&GUID::from_u128(0x3af9b8d9_7c97_431d_ad78_34a8bfea439f)), PowerMode::Balanced);
        let mut m = PowerMode::Balanced;
        let mut seen = Vec::new();
        for _ in 0..3 {
            m = next_mode(m);
            seen.push(m);
        }
        assert_eq!(seen, [PowerMode::Performance, PowerMode::Efficiency, PowerMode::Balanced]);
    }

    /// The High performance plan was shown as "balanced" (a Discord report, 2027-01-01): without a mode the plan's own kind tells.
    #[test]
    fn a_plan_without_modes_is_shown_as_what_it_is() {
        use super::{BALANCED_PLAN, PowerMode, mode_of_plan, plan_kind};
        assert_eq!(mode_of_plan(Some(1)), PowerMode::Performance);
        assert_eq!(mode_of_plan(Some(0)), PowerMode::Efficiency);
        assert_eq!(mode_of_plan(Some(2)), PowerMode::Balanced);
        assert_eq!(mode_of_plan(None), PowerMode::Balanced);
        assert_eq!(plan_kind(""), None);
        // (a PC may have taken a plan away: only an answer is checked)
        for (plan, kind) in [(BALANCED_PLAN, 2), ("8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c", 1), ("a1841308-3541-4fab-bc81-f71556f20b4a", 0)] {
            let read = plan_kind(plan);
            println!("{plan}: {read:?}");
            assert!(read.is_none_or(|k| k == kind), "{plan}: {read:?}");
        }
    }

    #[test]
    fn an_overlay_less_plan_is_not_read_as_balanced() {
        // #5451: effective zero over an actual performance overlay (Ultimate Performance) leaves the button out
        assert_eq!(mode_from(&GUID::zeroed(), &PERFORMANCE), None);
        assert_eq!(mode_from(&GUID::zeroed(), &EFFICIENCY), None);
        // a balanced plan reads zero over zero, and a set overlay reads as itself
        assert_eq!(mode_from(&GUID::zeroed(), &GUID::zeroed()), Some(PowerMode::Balanced));
        assert_eq!(mode_from(&PERFORMANCE, &PERFORMANCE), Some(PowerMode::Performance));
        assert_eq!(mode_from(&EFFICIENCY, &PERFORMANCE), Some(PowerMode::Efficiency));
    }

    #[test]
    fn night_light_state_parses_windows_cloudstore_records() {
        let off = [
            0x43, 0x42, 0x01, 0x00, 0x0A, 0x02, 0x01, 0x00, 0x2A, 0x06, 0xD3, 0x9E, 0x88, 0xD9, 0x06, 0x2A,
            0x2B, 0x0E, 0x13, 0x43, 0x42, 0x01, 0x00, 0xD0, 0x0A, 0x02, 0xC6, 0x14, 0xB2, 0xF1, 0x9A, 0x9B,
            0xB7, 0xA2, 0xE3, 0xEE, 0x01, 0x00, 0x00, 0x00, 0x00,
        ];
        let on = [
            0x43, 0x42, 0x01, 0x00, 0x0A, 0x02, 0x01, 0x00, 0x2A, 0x06, 0xD3, 0x9E, 0x88, 0xD9, 0x06, 0x2A,
            0x2B, 0x0E, 0x15, 0x43, 0x42, 0x01, 0x00, 0x10, 0x00, 0xD0, 0x0A, 0x02, 0xC6, 0x14, 0xB2, 0xF1,
            0x9A, 0x9B, 0xB7, 0xA2, 0xE3, 0xEE, 0x01, 0x00, 0x00, 0x00, 0x00,
        ];
        assert!(!night_light_from_bytes(&off), "0x13 record means Night light is off");
        assert!(night_light_from_bytes(&on), "0x15 record with 0x10 0x00 flag means Night light is on");
        assert!(!night_light_from_bytes(&[]), "empty or truncated bytes read as off");
        assert!(!night_light_from_bytes(&[0u8; 30]), "unrecognised header reads as off");
    }

    /// On the PC it is run on, by hand: what Windows says (nothing is changed).
    #[test]
    #[ignore = "reads the theme and the power mode of the PC it runs on; run by hand"]
    fn what_this_pc_says() {
        println!("dark {} power mode {:?}", is_dark(), power_mode());
    }
}
