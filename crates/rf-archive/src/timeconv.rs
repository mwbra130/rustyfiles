//! Time conversions. ZIP stores DOS local time (no zone), so we convert through the Windows
//! time-zone APIs to match what Explorer shows.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub fn unix_ms(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_millis() as i64,
        Err(e) => -(e.duration().as_millis() as i64),
    }
}

/// Seconds since 1970 (negative before it) as an archive stores them, or `None` for a date the system cannot hold or that is
/// further from 1970 than the year 9999: the number comes from the file, and plain `+` and `-` panic on such a one, which closes
/// the app (issue 5394). (Linux holds any 64-bit number of seconds, but the calendar functions do not.)
pub fn from_unix_secs(secs: i64) -> Option<SystemTime> {
    const YEAR_9999_END: u64 = 253_402_300_799;
    let away = secs.unsigned_abs();
    if away > YEAR_9999_END {
        return None;
    }
    let away = Duration::from_secs(away);
    if secs < 0 { UNIX_EPOCH.checked_sub(away) } else { UNIX_EPOCH.checked_add(away) }
}

#[cfg(windows)]
pub use win::*;
#[cfg(not(windows))]
pub use portable::*;

#[cfg(windows)]
mod win {
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use std::os::windows::io::AsRawHandle;

use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime, TzSpecificLocalTimeToSystemTime,
};

/// 100 ns ticks between 1601-01-01 and 1970-01-01.
const EPOCH_DIFF_TICKS: u64 = 116_444_736_000_000_000;

pub fn systemtime_to_filetime(t: SystemTime) -> Option<FILETIME> {
    let d = t.duration_since(UNIX_EPOCH).ok()?;
    let ticks = EPOCH_DIFF_TICKS + (d.as_nanos() / 100) as u64;
    Some(FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 })
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetFileTime(handle: isize, creation: *const FILETIME, access: *const FILETIME, write: *const FILETIME) -> i32;
}

/// Stamps the modified and the created time of an extracted file with its entry time, in one call: two took 0.2 s longer over
/// 10,000 files. A plain archive entry
/// carries no true created time so without this Windows stamps the new file with the
/// extraction moment and a photo then sorts by the day it was extracted on anything that
/// reads the created date. The entry time is the closest date the archive carries.
pub fn set_times(file: &std::fs::File, t: SystemTime) {
    // (a time before 1970 is left to std, which can write it: the modified time only, as before)
    let Some(ft) = systemtime_to_filetime(t) else {
        let _ = file.set_modified(t);
        return;
    };
    // SAFETY: plain Win32 call on the open file handle. The null pointer leaves the access time alone.
    unsafe { SetFileTime(file.as_raw_handle() as isize, &ft, std::ptr::null(), &ft); }
}

pub fn filetime_to_systemtime(ft: FILETIME) -> Option<SystemTime> {
    let ticks = ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64;
    let since = ticks.checked_sub(EPOCH_DIFF_TICKS)?;
    Some(UNIX_EPOCH + Duration::from_nanos(since.checked_mul(100)?))
}

/// DOS local time fields -> `SystemTime` (UTC based).
pub fn dos_local_to_systemtime(y: u16, mo: u8, d: u8, h: u8, mi: u8, s: u8) -> Option<SystemTime> {
    thread_local! {
        static LAST: std::cell::Cell<Option<((u16, u8, u8, u8, u8, u8), Option<SystemTime>)>> = const { std::cell::Cell::new(None) };
    }
    let key = (y, mo, d, h, mi, s);
    if let Some((k, v)) = LAST.with(|c| c.get())
        && k == key
    {
        return v;
    }
    let v = dos_local_uncached(y, mo, d, h, mi, s);
    LAST.with(|c| c.set(Some((key, v))));
    v
}

fn dos_local_uncached(y: u16, mo: u8, d: u8, h: u8, mi: u8, s: u8) -> Option<SystemTime> {
    let local = SYSTEMTIME {
        wYear: y,
        wMonth: mo as u16,
        wDayOfWeek: 0,
        wDay: d as u16,
        wHour: h as u16,
        wMinute: mi as u16,
        wSecond: s as u16,
        wMilliseconds: 0,
    };
    let mut utc = SYSTEMTIME::default();
    unsafe {
        TzSpecificLocalTimeToSystemTime(None, &local, &mut utc).ok()?;
        let mut ft = FILETIME::default();
        SystemTimeToFileTime(&utc, &mut ft).ok()?;
        filetime_to_systemtime(ft)
    }
}

/// `SystemTime` -> local (year, month, day, hour, minute, second).
pub fn systemtime_to_local_fields(t: SystemTime) -> Option<(u16, u8, u8, u8, u8, u8)> {
    thread_local! {
        static LAST: std::cell::Cell<Option<(SystemTime, Option<(u16, u8, u8, u8, u8, u8)>)>> = const { std::cell::Cell::new(None) };
    }
    if let Some((k, v)) = LAST.with(|c| c.get())
        && k == t
    {
        return v;
    }
    let v = local_fields_uncached(t);
    LAST.with(|c| c.set(Some((t, v))));
    v
}

fn local_fields_uncached(t: SystemTime) -> Option<(u16, u8, u8, u8, u8, u8)> {
    let ft = systemtime_to_filetime(t)?;
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    unsafe {
        FileTimeToSystemTime(&ft, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some((local.wYear, local.wMonth as u8, local.wDay as u8, local.wHour as u8, local.wMinute as u8, local.wSecond as u8))
}
}

/// Off Windows the local zone comes from the C library (TZ / /etc/localtime) through chrono.
#[cfg(not(windows))]
mod portable {
    use std::time::SystemTime;

    use chrono::{DateTime, Datelike, Local, LocalResult, NaiveDate, NaiveDateTime, TimeDelta, TimeZone, Timelike};

    /// DOS local time fields -> `SystemTime` (UTC based). In the hour a DST change repeats,
    /// the earlier instant wins, like Windows.
    pub fn dos_local_to_systemtime(y: u16, mo: u8, d: u8, h: u8, mi: u8, s: u8) -> Option<SystemTime> {
        thread_local! {
            static LAST: std::cell::Cell<Option<((u16, u8, u8, u8, u8, u8), Option<SystemTime>)>> = const { std::cell::Cell::new(None) };
        }
        let key = (y, mo, d, h, mi, s);
        if let Some((k, v)) = LAST.with(|c| c.get())
            && k == key
        {
            return v;
        }
        let naive = NaiveDate::from_ymd_opt(y as i32, mo as u32, d as u32)?.and_hms_opt(h as u32, mi as u32, s as u32)?;
        let v = settle(naive, |t| Local.from_local_datetime(&t)).map(Into::into);
        LAST.with(|c| c.set(Some((key, v))));
        v
    }

    /// The moment `find` gives for a local time. The hour the clocks skip in spring is no time here, but it is one where the archive was
    /// made (a ZIP has no time zone), and its files had no date at all: such a time is an hour later.
    fn settle<T>(naive: NaiveDateTime, find: impl Fn(NaiveDateTime) -> LocalResult<T>) -> Option<T> {
        find(naive).earliest().or_else(|| find(naive.checked_add_signed(TimeDelta::hours(1))?).earliest())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_time_in_the_skipped_hour_is_an_hour_later() {
            let at = |h, m| NaiveDate::from_ymd_opt(2026, 3, 29).unwrap().and_hms_opt(h, m, 0).unwrap();
            // Central Europe on that day: there is no 02:00 to 02:59
            let find = |t: NaiveDateTime| if t.hour() == 2 { LocalResult::None } else { LocalResult::Single(t) };
            assert_eq!(settle(at(2, 30), find), Some(at(3, 30)));
            assert_eq!(settle(at(1, 59), find), Some(at(1, 59)));
            assert_eq!(settle(at(3, 0), find), Some(at(3, 0)));
            // the hour that comes twice in autumn is still the first of the two
            assert_eq!(settle(at(2, 30), |t| LocalResult::Ambiguous(t, t + TimeDelta::hours(1))), Some(at(2, 30)));
        }
    }

    /// Off Windows there is no portable way to stamp a birth time so extraction there
    /// restores the modified time only.
    pub fn set_times(file: &std::fs::File, t: SystemTime) {
        let _ = file.set_modified(t);
    }

    /// `SystemTime` -> local (year, month, day, hour, minute, second).
    pub fn systemtime_to_local_fields(t: SystemTime) -> Option<(u16, u8, u8, u8, u8, u8)> {
        thread_local! {
            static LAST: std::cell::Cell<Option<(SystemTime, Option<(u16, u8, u8, u8, u8, u8)>)>> = const { std::cell::Cell::new(None) };
        }
        if let Some((k, v)) = LAST.with(|c| c.get())
            && k == t
        {
            return v;
        }
        let l: DateTime<Local> = t.into();
        let v = u16::try_from(l.year()).ok().map(|y| (y, l.month() as u8, l.day() as u8, l.hour() as u8, l.minute() as u8, l.second() as u8));
        LAST.with(|c| c.set(Some((t, v))));
        v
    }
}

#[cfg(test)]
mod cache_tests {
    use super::{dos_local_to_systemtime, systemtime_to_local_fields};

    #[test]
    fn the_same_time_twice_and_other_times_in_between() {
        let a = dos_local_to_systemtime(2026, 1, 2, 3, 4, 6);
        assert!(a.is_some());
        assert_eq!(dos_local_to_systemtime(2026, 1, 2, 3, 4, 6), a);
        let b = dos_local_to_systemtime(2026, 1, 2, 3, 4, 8);
        assert_ne!(b, a);
        assert_eq!(dos_local_to_systemtime(2026, 1, 2, 3, 4, 6), a);
        let t = a.unwrap();
        let fields = systemtime_to_local_fields(t);
        assert_eq!(fields, Some((2026, 1, 2, 3, 4, 6)));
        assert_eq!(systemtime_to_local_fields(t), fields);
        assert_eq!(systemtime_to_local_fields(b.unwrap()), Some((2026, 1, 2, 3, 4, 8)));
        assert_eq!(systemtime_to_local_fields(t), fields);
    }
}
