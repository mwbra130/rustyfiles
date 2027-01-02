//! The battery: percent, charging, battery saver. `GetSystemPowerStatus` for the reading and `PowerSettingRegisterNotification` for
//! the changes, in its CALLBACK form (no window needed; Windows calls a function of ours on a thread of its own). The machine this
//! was written on is a desktop with no battery: `present` is false there and the panel leaves the tile out (and registers nothing).
//!
//! Multiple callers (the dock's right island and the control centre while it is open) follow it through [`Hub`]; one shared set
//! of Windows notifications runs while at least one caller is listening, and ends when the last one leaves (issue 1698).

use std::ffi::c_void;
use std::sync::{Once, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use windows::Win32::Foundation::{ERROR_SUCCESS, HANDLE};
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::Power::{
    CallNtPowerInformation, DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, GetSystemPowerStatus, HPOWERNOTIFY, POWERBROADCAST_SETTING, PowerSettingRegisterNotification, PowerSettingUnregisterNotification,
    SYSTEM_BATTERY_STATE, SYSTEM_POWER_STATUS, SystemBatteryState,
};
use windows::Win32::UI::WindowsAndMessaging::REGISTER_NOTIFICATION_FLAGS;
use windows::core::GUID;

use super::{Hub, Subscription};

/// What the interface draws the battery from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct BatterySnapshot {
    /// The machine has a battery.
    pub present: bool,
    /// 0..=100; `None`: Windows does not know.
    pub percent: Option<u8>,
    pub charging: bool,
    /// Plugged in (it may be full, not charging).
    pub on_ac: bool,
    /// Battery saver is on.
    pub saver: bool,
    /// Minutes left on the battery, when Windows says.
    pub minutes_left: Option<u32>,
}

/// The pure part: a `SYSTEM_POWER_STATUS` as its fields.
pub fn from_status(ac_line: u8, battery_flag: u8, percent: u8, system_flag: u8, seconds_left: u32) -> BatterySnapshot {
    // BatteryFlag: 128 no system battery, 255 unknown; bit 8 (value 8) charging
    let present = battery_flag != 255 && battery_flag & 128 == 0;
    if !present {
        return BatterySnapshot::default();
    }
    BatterySnapshot {
        present: true,
        percent: (percent <= 100).then_some(percent),
        charging: battery_flag & 8 != 0,
        on_ac: ac_line == 1,
        saver: system_flag & 1 != 0,
        // 0xFFFFFFFF: unknown (also while on AC)
        minutes_left: (seconds_left != u32::MAX).then_some(seconds_left / 60),
    }
}

/// Reads the battery now (cheap; no blocking to speak of).
pub fn read() -> BatterySnapshot {
    let mut s = SYSTEM_POWER_STATUS::default();
    if unsafe { GetSystemPowerStatus(&mut s) }.is_err() {
        return BatterySnapshot::default();
    }
    let mut b = from_status(s.ACLineStatus, s.BatteryFlag, s.BatteryLifePercent, s.SystemStatusFlag, s.BatteryLifeTime);
    b.saver |= b.present && ENERGY_SAVER.load(Ordering::Relaxed);
    b.charging |= !b.charging && b.present && b.on_ac && (charging_by_the_battery() || charging_by_winrt());
    b
}

/// Whether the battery is filling, as its driver says. Two people with build 26300 saw no bolt while their laptop charged (issues 6490
/// and 6600). Why is not known yet; one possible cause is the "charging" bit of `SYSTEM_POWER_STATUS` staying off, so Windows is asked
/// in its two other ways too. Only with the charger in and that bit missing; both only read what Windows knows.
fn charging_by_the_battery() -> bool {
    let mut s = SYSTEM_BATTERY_STATE::default();
    // SAFETY: the level's output is one SYSTEM_BATTERY_STATE, and the size given is its own.
    let status = unsafe { CallNtPowerInformation(SystemBatteryState, None, 0, Some((&raw mut s).cast()), size_of::<SYSTEM_BATTERY_STATE>() as u32) };
    status.is_ok() && s.BatteryPresent && s.Charging
}

fn charging_by_winrt() -> bool {
    use windows::System::Power::{BatteryStatus, PowerManager};
    // `windows` keeps the pointer to PowerManager's factory for good, but when the last thread leaves COM, Windows unloads the library
    // it points into, and the next reading ended the program (0xC0000005). A program with a window is safe, GPUI keeps COM open there;
    // the tests have none. So it is kept open here too, before the pointer is made. Never let go again, as the pointer.
    static COM_STAYS: Once = Once::new();
    COM_STAYS.call_once(|| {
        // SAFETY: only counts one more user of the process' multithreaded apartment.
        if let Err(e) = unsafe { CoIncrementMTAUsage() } {
            log::debug!("power: COM could not be kept open: {e}");
        }
    });
    PowerManager::BatteryStatus().is_ok_and(|s| s == BatteryStatus::Charging)
}

/// Windows 11's energy saver is on, as its last notification said. Energy saver took the place of battery saver (22H2 and later),
/// and it is not in `SYSTEM_POWER_STATUS`' flag: with energy saver on ("always", or below its level on the battery) the flag stays
/// 0, so the dock never showed it. Windows tells it only through `GUID_ENERGY_SAVER_STATUS`, which is followed with the others
/// below (it sends the current value as soon as the notification is registered).
static ENERGY_SAVER: AtomicBool = AtomicBool::new(false);

/// `GUID_ENERGY_SAVER_STATUS`: 0 off, 1 standard, 2 high savings.
const ENERGY_SAVER_STATUS: GUID = GUID::from_u128(0x550e8400_e29b_41d4_a716_446655440000);

/// The pure part of the callback: whether a notification of `setting` with `data` says energy saver is on. `None`: it is about
/// something else.
fn energy_saver_from(setting: &GUID, data: &[u8]) -> Option<bool> {
    (*setting == ENERGY_SAVER_STATUS && data.len() >= 4).then(|| u32::from_le_bytes([data[0], data[1], data[2], data[3]]) != 0)
}

static HUB: OnceLock<Hub<BatterySnapshot>> = OnceLock::new();

fn hub() -> &'static Hub<BatterySnapshot> {
    HUB.get_or_init(Hub::new)
}

struct Reg {
    count: usize,
    handles: Vec<isize>,
}

static REG: Mutex<Reg> = Mutex::new(Reg { count: 0, handles: Vec::new() });

/// When the battery is read again after the charger went in or out: Windows tells of the power source at once, but whether the battery
/// is charging may be known only a few seconds later, and that comes without a word (the Dock looks by itself every 30 s only).
const AFTER_CHARGER: [Duration; 4] = [Duration::from_secs(1), Duration::from_secs(2), Duration::from_secs(5), Duration::from_secs(12)];

/// Counts the changes of the power source, so that an older round of readings ends when a newer one begins.
static CHARGER: AtomicU32 = AtomicU32::new(0);

fn read_again_after_the_charger() {
    let mine = CHARGER.fetch_add(1, Ordering::Relaxed) + 1;
    let started = std::thread::Builder::new().name("power-settle".into()).stack_size(256 * 1024).spawn(move || {
        for wait in AFTER_CHARGER {
            std::thread::sleep(wait);
            let Some(hub) = HUB.get().filter(|_| CHARGER.load(Ordering::Relaxed) == mine) else { return };
            // (a reading that says the same as the last one reaches nobody)
            hub.publish(read());
        }
    });
    if let Err(e) = started {
        log::debug!("power: no thread to read the battery again: {e}");
    }
}

/// Windows' callback. The system calls it on a thread of its own; it reads the battery again and tells every follower.
unsafe extern "system" fn on_power(_context: *const c_void, _kind: u32, setting: *const c_void) -> u32 {
    // (a POWERBROADCAST_SETTING: the setting's GUID, the data's length, the data)
    if !setting.is_null() {
        let s = unsafe { &*(setting as *const POWERBROADCAST_SETTING) };
        let data = unsafe { std::slice::from_raw_parts(s.Data.as_ptr(), s.DataLength as usize) };
        if let Some(on) = energy_saver_from(&s.PowerSetting, data) {
            ENERGY_SAVER.store(on, Ordering::Relaxed);
        }
        if s.PowerSetting == POWER_SOURCE {
            read_again_after_the_charger();
        }
    }
    if let Some(hub) = HUB.get() {
        hub.publish(read());
    }
    0
}

/// `GUID_ACDC_POWER_SOURCE`: the charger went in or out.
const POWER_SOURCE: GUID = GUID::from_u128(0x5d3e9a59_e9d5_4b00_a6bd_ff34ff516548);

/// `GUID_BATTERY_PERCENTAGE_REMAINING`, `GUID_ACDC_POWER_SOURCE`, `GUID_POWER_SAVING_STATUS`, `GUID_ENERGY_SAVER_STATUS` (Windows
/// 11's energy saver; on older Windows its registration fails and is left out).
const SETTINGS: [GUID; 4] = [
    GUID::from_u128(0xa7ad8041_b45a_4cae_87a3_eecbb468a9e1),
    POWER_SOURCE,
    GUID::from_u128(0xe00958c0_c213_4ace_ac77_fecced2eeea5),
    ENERGY_SAVER_STATUS,
];

/// The notification flag for "the recipient is a callback" (`DEVICE_NOTIFY_CALLBACK`).
const DEVICE_NOTIFY_CALLBACK: u32 = 2;

/// Follows the battery: `callback` is told the reading when the percentage, the power source or battery saver changes (from a thread
/// of Windows'). Not called at once unless another follower already started it: [`read`] is cheap, the caller reads first.
/// Registers nothing on a machine without a battery. Multiple callers share one set of Windows notifications.
pub fn subscribe(callback: impl Fn(BatterySnapshot) + Send + Sync + 'static) -> Subscription {
    if !read().present {
        return Subscription::new(|| {});
    }
    let sub = hub().subscribe(move |b| callback(*b));
    let watch = watch_energy_saver();
    Subscription::new(move || {
        drop(sub);
        drop(watch);
    })
}

/// Windows 11 can save energy even on a desktop with no battery. Share the dock's notifications.
pub fn watch_energy_saver() -> Subscription {
    // The parameters are what the "recipient" handle points at; Windows may read them again later, so they live for the process (one
    // small block, made once; they only name the callback and carry no context).
    static PARAMS: OnceLock<usize> = OnceLock::new();
    let params = *PARAMS.get_or_init(|| Box::into_raw(Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS { Callback: Some(on_power), Context: std::ptr::null_mut() })) as usize);
    {
        let mut reg = REG.lock();
        reg.count += 1;
        if reg.count == 1 {
            // `RegisterPowerSettingNotification` in user32 rejects `DEVICE_NOTIFY_CALLBACK` with
            // `ERROR_INVALID_PARAMETER`; callback delivery requires `PowerSettingRegisterNotification` (issue 1698).
            let recipient = HANDLE(params as *mut c_void);
            for g in &SETTINGS {
                let mut handle: *mut c_void = std::ptr::null_mut();
                let err = unsafe { PowerSettingRegisterNotification(g, REGISTER_NOTIFICATION_FLAGS(DEVICE_NOTIFY_CALLBACK), recipient, &mut handle) };
                if err == ERROR_SUCCESS {
                    reg.handles.push(handle as isize);
                } else {
                    log::debug!("power: no notification for {g:?}: {err:?}");
                }
            }
        }
    }
    Subscription::new(move || {
        let mut reg = REG.lock();
        reg.count = reg.count.saturating_sub(1);
        if reg.count == 0 {
            for h in reg.handles.drain(..) {
                unsafe {
                    let _ = PowerSettingUnregisterNotification(HPOWERNOTIFY(h));
                }
            }
            if let Some(hub) = HUB.get() {
                hub.clear();
            }
        }
    })
}

/// Read AC directly because the battery tile discards it on desktops.
pub fn can_prefetch() -> bool {
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s) }.is_ok()
        && prefetch_power(s.ACLineStatus, s.SystemStatusFlag, ENERGY_SAVER.load(Ordering::Relaxed))
}

fn prefetch_power(ac: u8, saver: u8, energy_saver: bool) -> bool {
    ac == 1 && saver == 0 && !energy_saver
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefetch_needs_known_ac_and_both_savers_off() {
        assert!(prefetch_power(1, 0, false));
        assert!(!prefetch_power(0, 0, false));
        assert!(!prefetch_power(255, 0, false));
        assert!(!prefetch_power(1, 1, false));
        assert!(!prefetch_power(1, 0, true));
    }

    #[test]
    fn the_two_other_ways_answer_and_agree_on_a_pc_without_a_battery() {
        let b = read();
        let (driver, winrt) = (charging_by_the_battery(), charging_by_winrt());
        assert!(b.present || !(driver || winrt), "no battery, yet one is charging: {driver} {winrt}");
    }

    /// In a process of its own: another test may keep COM open, and without the fix the second reading ends the whole process.
    #[test]
    fn the_battery_can_be_asked_after_the_last_thread_left_com() {
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
        const CHILD: &str = "RF_TEST_BATTERY_AFTER_COM";
        if std::env::var_os(CHILD).is_some() {
            for _ in 0..2 {
                std::thread::spawn(|| {
                    // SAFETY: a fresh thread enters COM and leaves it again.
                    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.unwrap();
                    charging_by_winrt();
                    unsafe { CoUninitialize() };
                })
                .join()
                .unwrap();
            }
            println!("asked twice");
            return;
        }
        let name = std::thread::current().name().unwrap().to_owned();
        let out = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", &name, "--nocapture"]).env(CHILD, "1").output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        // (a filter that finds no test ends well too, so what it says counts)
        assert!(out.status.success() && said.contains("asked twice"), "{}: {said}", out.status);
    }

    #[test]
    fn a_desktop_has_no_battery() {
        // AC on, "no system battery" (128), percent unknown (255), no saver, no time
        assert_eq!(from_status(1, 128, 255, 0, u32::MAX), BatterySnapshot::default());
        assert!(!from_status(1, 128, 255, 0, u32::MAX).present);
    }

    #[test]
    fn a_laptop_on_battery_and_on_the_charger() {
        // on battery, 63 %, high (1), 2 h 5 min left
        let a = from_status(0, 1, 63, 0, 7500);
        assert_eq!(a, BatterySnapshot { present: true, percent: Some(63), charging: false, on_ac: false, saver: false, minutes_left: Some(125) });
        // plugged in and charging (flag 8 | 1), no time known
        let b = from_status(1, 9, 80, 0, u32::MAX);
        assert!(b.present && b.charging && b.on_ac);
        assert_eq!(b.minutes_left, None);
        // plugged in, full, not charging
        let c = from_status(1, 1, 100, 0, u32::MAX);
        assert!(c.present && !c.charging && c.on_ac);
    }

    #[test]
    fn windows_11s_energy_saver_is_read_from_its_own_notification() {
        assert_eq!(energy_saver_from(&ENERGY_SAVER_STATUS, &1u32.to_le_bytes()), Some(true), "standard");
        assert_eq!(energy_saver_from(&ENERGY_SAVER_STATUS, &2u32.to_le_bytes()), Some(true), "high savings");
        assert_eq!(energy_saver_from(&ENERGY_SAVER_STATUS, &0u32.to_le_bytes()), Some(false));
        assert_eq!(energy_saver_from(&ENERGY_SAVER_STATUS, &[1]), None, "too short to read");
        assert_eq!(energy_saver_from(&SETTINGS[0], &1u32.to_le_bytes()), None, "the percentage, not energy saver");
    }

    #[test]
    fn multiple_followers_receive_updates_until_their_own_subscription_drops() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let hub = Hub::<BatterySnapshot>::new();
        let first_hits = Arc::new(AtomicUsize::new(0));
        let second_hits = Arc::new(AtomicUsize::new(0));
        let f1 = first_hits.clone();
        let f2 = second_hits.clone();

        let s1 = hub.subscribe(move |_| {
            f1.fetch_add(1, Ordering::SeqCst);
        });
        let s2 = hub.subscribe(move |_| {
            f2.fetch_add(1, Ordering::SeqCst);
        });
        hub.publish(from_status(1, 9, 80, 0, u32::MAX));
        assert_eq!(first_hits.load(Ordering::SeqCst), 1);
        assert_eq!(second_hits.load(Ordering::SeqCst), 1);

        drop(s2);
        hub.publish(from_status(0, 1, 79, 0, 7200));
        assert_eq!(first_hits.load(Ordering::SeqCst), 2, "the remaining follower still hears changes");
        assert_eq!(second_hits.load(Ordering::SeqCst), 1);
        drop(s1);

        hub.clear();
        assert_eq!(hub.latest(), None, "clearing drops stale cached snapshots once nobody listens");
    }

    #[test]
    fn power_setting_callback_registration_succeeds_on_windows() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static CALLS: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn cb(_ctx: *const c_void, _kind: u32, _setting: *const c_void) -> u32 {
            CALLS.fetch_add(1, Ordering::SeqCst);
            0
        }

        let params = DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS { Callback: Some(cb), Context: std::ptr::null_mut() };
        let recipient = HANDLE((&params as *const DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS) as *mut c_void);
        let mut handle: *mut c_void = std::ptr::null_mut();
        let err = unsafe { PowerSettingRegisterNotification(&SETTINGS[1], REGISTER_NOTIFICATION_FLAGS(DEVICE_NOTIFY_CALLBACK), recipient, &mut handle) };
        assert_eq!(err, ERROR_SUCCESS);
        assert!(!handle.is_null());
        let unreg = unsafe { PowerSettingUnregisterNotification(HPOWERNOTIFY(handle as isize)) };
        assert_eq!(unreg, ERROR_SUCCESS);
    }

    #[test]
    fn battery_saver_is_a_flag() {
        assert!(from_status(0, 2, 18, 1, 600).saver);
        assert!(!from_status(0, 2, 18, 0, 600).saver);
    }

    #[test]
    fn a_battery_that_does_not_know_its_level_has_no_percent() {
        // flag 255 (unknown) with percent 255 is "no battery information": treated as none; a present battery with an unreadable
        // percent is a battery without a number
        assert!(!from_status(1, 255, 255, 0, u32::MAX).present);
        let s = from_status(0, 1, 255, 0, u32::MAX);
        assert!(s.present && s.percent.is_none());
    }
}
