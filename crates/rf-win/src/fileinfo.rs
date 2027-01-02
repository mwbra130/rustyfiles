//! Facts for the Properties window: times, attributes, size on disk, default app. Blocking
//! (disk / registry): call off the UI thread.

use std::os::windows::fs::MetadataExt;
use std::path::Path;

use windows::Win32::Storage::FileSystem::{
    CreateFileW, DecryptFileW, EncryptFileW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetCompressedFileSizeW, GetDiskFreeSpaceW, GetVolumeInformationW, GetVolumePathNameW,
    INVALID_FILE_SIZE, OPEN_EXISTING, SetFileAttributesW,
};
use windows::Win32::UI::Shell::{ASSOCF_INIT_IGNOREUNKNOWN, ASSOCSTR, ASSOCSTR_FRIENDLYAPPNAME, ASSOCSTR_FRIENDLYDOCNAME, AssocQueryStringW};
use windows::core::{PCWSTR, PWSTR, w};

use crate::wide::{exact, from_wide, long_path, wide};

#[derive(Debug, Clone, Default)]
pub struct Info {
    pub is_dir: bool,
    pub size: u64,
    /// Allocated size (compression / sparse / cluster rounding). Files only.
    pub size_on_disk: Option<u64>,
    pub created_ms: i64,
    pub modified_ms: i64,
    pub accessed_ms: i64,
    pub attrs: u32,
    /// Friendly name of the app that opens this type ("Fotoğraflar"). Files only.
    pub opens_with: Option<String>,
    /// The name Windows gives this file type. Files only. It is the name Explorer shows in Properties.
    pub type_name: Option<String>,
}

/// Milliseconds since 1970 (negative before it), 0 for a time that is not kept: Windows gives the beginning of 1601 then.
fn ms(t: std::io::Result<std::time::SystemTime>) -> i64 {
    const NOT_KEPT: i64 = -11_644_473_600_000;
    let ms = match t.map(|t| t.duration_since(std::time::UNIX_EPOCH)) {
        Ok(Ok(after)) => after.as_millis() as i64,
        Ok(Err(before)) => -(before.duration().as_millis() as i64),
        Err(_) => 0,
    };
    if ms == NOT_KEPT { 0 } else { ms }
}

/// Whether a name in `path` ends in a space or a dot, as in `C:\Windows \System32`. Explorer can't make such a folder. They are
/// used to pass for Windows' own, so an antivirus may keep one as a trap and stop the program that asks for write access in it:
/// holding the Last Access time asks for that, and measuring `C:\` got rustyfiles frozen (issue 6692). What is in such a folder is
/// opened for reading only, and its Last Access time is not kept.
pub(crate) fn has_look_alike_name(path: &Path) -> bool {
    path.to_string_lossy().split(['\\', '/']).any(|name| name != "." && name != ".." && name.ends_with([' ', '.']))
}

/// Runs `read` (code that opens `path` to look inside it) and puts the file's Last Access time back if it changed meanwhile.
///
/// WHY (issue 3297): the Properties window reads the file's property store, version info and signature, and NTFS stamps the file
/// with the time of those reads; Explorer's Properties leaves the time alone. A read cannot be told to skip the stamp from outside
/// (only a handle of our own can ask for that, and the shell's and the signature check's handles are not ours), so the time is
/// read first and written back after, through a handle opened for attributes only. A file that cannot be opened that way (a
/// read-only share, no right to write attributes) is left as `read` made it, and so is one under a look-alike name.
pub fn keeping_access_time<T>(path: &Path, read: impl FnOnce() -> T) -> T {
    use std::os::windows::fs::OpenOptionsExt;
    if has_look_alike_name(path) {
        return read();
    }
    // FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES, and backup semantics so that a folder opens too
    let keeper = std::fs::OpenOptions::new().access_mode(0x80 | 0x100).share_mode(7).custom_flags(0x0200_0000).open(path).ok();
    let before = keeper.as_ref().and_then(|f| f.metadata().ok()).and_then(|m| m.accessed().ok());
    let out = read();
    if let (Some(f), Some(before)) = (keeper.as_ref(), before)
        && f.metadata().ok().and_then(|m| m.accessed().ok()).is_some_and(|now| now != before)
    {
        let _ = f.set_times(std::fs::FileTimes::new().set_accessed(before));
    }
    out
}

pub fn info(path: &Path) -> std::io::Result<Info> {
    let mut info = info_for_totals(path)?;
    if !info.is_dir {
        info.opens_with = opens_with(path);
        info.type_name = type_name(path);
    }
    Ok(info)
}

/// [`info`] without the default app's and the type's names: about 2 ms each, and totals show neither.
pub fn info_for_totals(path: &Path) -> std::io::Result<Info> {
    let m = std::fs::metadata(exact(path))?;
    let is_dir = m.is_dir();
    Ok(Info {
        is_dir,
        size: if is_dir { 0 } else { m.len() },
        size_on_disk: if is_dir { None } else { size_on_disk(path, m.len()) },
        created_ms: ms(m.created()),
        modified_ms: ms(m.modified()),
        accessed_ms: ms(m.accessed()),
        attrs: m.file_attributes(),
        opens_with: None,
        type_name: None,
    })
}

/// Bytes the file of `size` bytes occupies: compressed size rounded up to whole clusters (its plain size on a router's share, which
/// is not asked for the compressed one).
pub fn size_on_disk(path: &Path, size: u64) -> Option<u64> {
    let raw = if crate::netprobe::on_router_share(path) { size } else { held_bytes(path)? };
    let cluster = cluster_size(path).unwrap_or(4096).max(1);
    Some(raw.div_ceil(cluster) * cluster)
}

/// What the file system holds of the file's data: less than its size for an NTFS-compressed or
/// sparse file, its size for any other. `None` when it can't be told, and always on a share of this PC's router: the question can
/// take a router down (see netprobe's "router shares"), and the caller has the file's plain size.
pub fn held_bytes(path: &Path) -> Option<u64> {
    if crate::netprobe::on_router_share(path) {
        return None;
    }
    let w = long_path(path);
    let mut high = 0u32;
    let low = unsafe { GetCompressedFileSizeW(PCWSTR(w.as_ptr()), Some(&mut high)) };
    if low == INVALID_FILE_SIZE && unsafe { windows::Win32::Foundation::GetLastError() }.0 != 0 {
        return None;
    }
    Some(((high as u64) << 32) | low as u64)
}

fn cluster_size(path: &Path) -> Option<u64> {
    let root = path.ancestors().last()?.to_path_buf();
    let mut r = root.to_string_lossy().to_string();
    if !r.ends_with('\\') {
        r.push('\\');
    }
    let w = wide(r);
    let (mut spc, mut bps, mut free, mut total) = (0u32, 0u32, 0u32, 0u32);
    unsafe { GetDiskFreeSpaceW(PCWSTR(w.as_ptr()), Some(&mut spc), Some(&mut bps), Some(&mut free), Some(&mut total)) }.ok()?;
    Some(spc as u64 * bps as u64)
}

/// Friendly name of the default app for the file's type.
pub fn opens_with(path: &Path) -> Option<String> {
    assoc_string(path, ASSOCSTR_FRIENDLYAPPNAME, w!("open"))
}

/// The name Windows gives the file type. Explorer shows this name in Properties.
/// An archive therefore carries the full name its program registered for the type.
/// The name follows the Windows display language. It is `None` when Windows knows no name for the type.
pub fn type_name(path: &Path) -> Option<String> {
    assoc_string(path, ASSOCSTR_FRIENDLYDOCNAME, PCWSTR::null())
}

fn assoc_string(path: &Path, what: ASSOCSTR, verb: PCWSTR) -> Option<String> {
    let ext = wide(format!(".{}", rf_core::openrules::type_ext(path)?));
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    unsafe {
        AssocQueryStringW(ASSOCF_INIT_IGNOREUNKNOWN, what, PCWSTR(ext.as_ptr()), verb, Some(PWSTR(buf.as_mut_ptr())), &mut len).ok().ok()?;
    }
    Some(from_wide(&buf)).filter(|s| !s.trim().is_empty())
}

fn zone_stream(path: &Path) -> std::ffi::OsString {
    let mut s = exact(path).as_os_str().to_owned();
    s.push(":Zone.Identifier");
    s
}

/// Whether Windows treats the file as downloaded (its Zone.Identifier stream names the Internet
/// or Restricted zone): Explorer's "This file came from another computer… Unblock".
pub fn zone_blocked(path: &Path) -> bool {
    std::fs::read(zone_stream(path)).is_ok_and(|b| {
        // usually ANSI, sometimes UTF-16 (written by other tools)
        let text = if b.starts_with(&[0xff, 0xfe]) {
            String::from_utf16_lossy(&b[2..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>())
        } else {
            String::from_utf8_lossy(&b).into_owned()
        };
        text.lines().any(|l| l.trim().strip_prefix("ZoneId=").and_then(|v| v.trim().parse::<u32>().ok()).is_some_and(|z| z >= 3))
    })
}

/// The named data streams of a file or folder (NTFS alternate data streams): (name, bytes).
/// The unnamed stream, which is the file's own content, is left out. Empty on file systems
/// without streams and for items that can't be read.
pub fn streams(path: &Path) -> Vec<(String, u64)> {
    use windows::Win32::Storage::FileSystem::{FindClose, FindFirstStreamW, FindNextStreamW, FindStreamInfoStandard, WIN32_FIND_STREAM_DATA};
    let mut out = Vec::new();
    let w = long_path(path);
    let mut data = WIN32_FIND_STREAM_DATA::default();
    unsafe {
        let Ok(h) = FindFirstStreamW(PCWSTR(w.as_ptr()), FindStreamInfoStandard, &mut data as *mut _ as *mut _, Some(0)) else { return out };
        loop {
            // ":name:$DATA" (the unnamed one is "::$DATA")
            let raw = from_wide(&data.cStreamName);
            if let Some(name) = stream_name(&raw) {
                out.push((name.to_string(), data.StreamSize.max(0) as u64));
            }
            if FindNextStreamW(h, &mut data as *mut _ as *mut _).is_err() {
                break;
            }
        }
        let _ = FindClose(h);
    }
    out
}

/// ":Zone.Identifier:$DATA" -> "Zone.Identifier"; None for the unnamed stream ("::$DATA").
fn stream_name(raw: &str) -> Option<&str> {
    let rest = raw.strip_prefix(':')?;
    let name = rest.split(':').next().unwrap_or(rest);
    (!name.is_empty()).then_some(name)
}

/// Marks a file as come from another computer (the Internet zone), as a browser marks a download: SmartScreen then asks before a
/// program in it runs and Office opens its documents in Protected View. Ferry marks what it receives. A file system without named
/// streams (FAT32, exFAT) cannot carry the mark: an error, which the caller may ignore.
pub fn mark_downloaded(path: &Path, from: &str) -> std::io::Result<()> {
    let from: String = from.chars().filter(|c| !c.is_control()).collect();
    std::fs::write(zone_stream(path), format!("[ZoneTransfer]\r\nZoneId=3\r\nReferrerUrl={from}\r\n"))
}

/// Removes the downloaded mark (the Zone.Identifier stream), as Explorer's "Unblock" does.
pub fn unblock(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(zone_stream(path)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

/// Sets / clears read-only and hidden, keeping the other attribute bits.
pub fn set_flags(path: &Path, readonly: Option<bool>, hidden: Option<bool>) -> std::io::Result<()> {
    let path = &*exact(path);
    let cur = std::fs::metadata(path)?.file_attributes();
    let mut a = cur;
    let mut put = |bit: u32, on: Option<bool>| match on {
        Some(true) => a |= bit,
        Some(false) => a &= !bit,
        None => {}
    };
    put(FILE_ATTRIBUTE_READONLY.0, readonly);
    put(FILE_ATTRIBUTE_HIDDEN.0, hidden);
    if a == cur {
        return Ok(());
    }
    let w = wide(path);
    unsafe { SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(a)) }.map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF))
}

pub const ARCHIVE: u32 = 0x20;
pub const NOT_INDEXED: u32 = 0x2000;
pub const COMPRESSED: u32 = 0x800;
pub const ENCRYPTED: u32 = 0x4000;
const READONLY: u32 = 0x1;
const HIDDEN: u32 = 0x2;
const REPARSE_POINT: u32 = 0x400;
/// The bits `set_attrs` is allowed to change.
const SETTABLE: u32 = READONLY | HIDDEN | ARCHIVE | NOT_INDEXED;

fn os_err(e: windows::core::Error) -> std::io::Error {
    std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF)
}

/// Sets the bits in `set` and clears those in `clear` among READONLY/HIDDEN/ARCHIVE/NOT_CONTENT_INDEXED
/// (others ignored), keeping the rest. Acts on a link itself, not its target.
pub fn set_attrs(path: &Path, set: u32, clear: u32) -> std::io::Result<()> {
    set_attrs_changed(path, set, clear).map(|_| ())
}

/// The two dates Properties can change (issue 1301). `None`: that one is left as it is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Dates {
    pub created: Option<std::time::SystemTime>,
    pub modified: Option<std::time::SystemTime>,
}

/// Sets the file's or the folder's created and modified dates (of a link's target, whose dates [`info`] reads) and gives back what the
/// changed ones were. The file is opened for its attributes only: a read-only one takes the dates too, one in use is not disturbed, and
/// what is in a cloud file is not downloaded.
pub fn set_dates(path: &Path, dates: Dates) -> std::io::Result<Dates> {
    use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
    // FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES, and backup semantics so that a folder opens too
    let file = std::fs::OpenOptions::new().access_mode(0x80 | 0x100).share_mode(7).custom_flags(0x0200_0000).open(exact(path))?;
    let now = file.metadata()?;
    let mut was = Dates::default();
    let mut times = std::fs::FileTimes::new();
    if let Some(t) = dates.created {
        was.created = Some(now.created()?);
        times = times.set_created(t);
    }
    if let Some(t) = dates.modified {
        was.modified = Some(now.modified()?);
        times = times.set_modified(t);
    }
    file.set_times(times)?;
    Ok(was)
}

/// Like `set_attrs`; true when the attributes actually changed.
fn set_attrs_changed(path: &Path, set: u32, clear: u32) -> std::io::Result<bool> {
    let path = &*exact(path);
    let cur = std::fs::symlink_metadata(path)?.file_attributes();
    let a = (cur & !(clear & SETTABLE)) | (set & SETTABLE);
    if a == cur {
        return Ok(false);
    }
    // SetFileAttributes refuses 0: "no attributes" is FILE_ATTRIBUTE_NORMAL
    let a = if a == 0 { 0x80 } else { a };
    let w = long_path(path);
    unsafe { SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(a)) }.map_err(os_err)?;
    Ok(true)
}

/// `set_attrs` on the folder and everything under it (reparse points / junctions are changed themselves but
/// not entered). Returns how many items changed; the first error stops. `cancel` is polled per item and ends
/// the walk early with what was done so far.
pub fn set_attrs_tree(dir: &Path, set: u32, clear: u32, cancel: &dyn Fn() -> bool) -> std::io::Result<usize> {
    let dir = &*exact(dir);
    let mut changed = 0usize;
    if cancel() {
        return Ok(0);
    }
    if set_attrs_changed(dir, set, clear)? {
        changed += 1;
    }
    if std::fs::symlink_metadata(dir)?.file_attributes() & REPARSE_POINT != 0 {
        return Ok(changed);
    }
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(exact(&d))? {
            if cancel() {
                return Ok(changed);
            }
            let p = e?.path();
            if set_attrs_changed(&p, set, clear)? {
                changed += 1;
            }
            let m = std::fs::symlink_metadata(exact(&p))?;
            if m.is_dir() && m.file_attributes() & REPARSE_POINT == 0 {
                stack.push(p);
            }
        }
    }
    Ok(changed)
}

/// NTFS compression on or off for a file or folder (FSCTL_SET_COMPRESSION, COMPRESSION_FORMAT_DEFAULT / NONE;
/// a folder only changes what new files get).
pub fn set_compressed(path: &Path, on: bool) -> std::io::Result<()> {
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::FSCTL_SET_COMPRESSION;
    let w = long_path(path);
    let h = unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            0xC000_0000, // GENERIC_READ | GENERIC_WRITE
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS, // lets a folder be opened
            None,
        )
    }
    .map_err(os_err)?;
    let fmt: u16 = if on { 1 } else { 0 }; // COMPRESSION_FORMAT_DEFAULT / COMPRESSION_FORMAT_NONE
    let mut ret = 0u32;
    let r = unsafe { DeviceIoControl(h, FSCTL_SET_COMPRESSION, Some(&fmt as *const u16 as *const _), 2, None, 0, Some(&mut ret), None) };
    let _ = unsafe { windows::Win32::Foundation::CloseHandle(h) };
    r.map_err(os_err)
}

/// EFS encryption on or off (EncryptFileW / DecryptFileW).
pub fn set_encrypted(path: &Path, on: bool) -> std::io::Result<()> {
    let w = long_path(path);
    if on {
        unsafe { EncryptFileW(PCWSTR(w.as_ptr())) }.map_err(os_err)
    } else {
        unsafe { DecryptFileW(PCWSTR(w.as_ptr()), None) }.map_err(os_err)
    }
}

/// What the volume holding `path` supports: (compression, encryption), from the FILE_FILE_COMPRESSION /
/// FILE_SUPPORTS_ENCRYPTION flags of GetVolumeInformationW.
pub fn volume_caps(path: &Path) -> (bool, bool) {
    let w = wide(path);
    let mut root = [0u16; 261];
    if unsafe { GetVolumePathNameW(PCWSTR(w.as_ptr()), &mut root) }.is_err() {
        return (false, false);
    }
    let mut flags = 0u32;
    if unsafe { GetVolumeInformationW(PCWSTR(root.as_ptr()), None, None, None, Some(&mut flags), None) }.is_err() {
        return (false, false);
    }
    (flags & 0x10 != 0, flags & 0x2_0000 != 0)
}

/// The path a folder is shared as on the network (`\\PC\Paylaşım`), from the LanmanServer share list
/// (REG_MULTI_SZ values holding `Path=...`). Case-insensitive; admin shares (ending in `$`) are ignored.
/// None when not shared or the list is not readable.
pub fn share_of(dir: &Path) -> Option<String> {
    let key = windows_registry::LOCAL_MACHINE.open(r"SYSTEM\CurrentControlSet\Services\LanmanServer\Shares").ok()?;
    let want = dir.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase();
    for (name, _) in key.values().ok()? {
        if name.ends_with('$') {
            continue;
        }
        let Ok(lines) = key.get_multi_string(&name) else { continue };
        let path = lines.iter().find_map(|l| l.strip_prefix("Path=")).map(|p| p.trim_end_matches(['\\', '/']).to_lowercase());
        if path.as_deref() == Some(want.as_str()) {
            let pc = std::env::var("COMPUTERNAME").unwrap_or_default();
            return Some(format!(r"\\{pc}\{name}"));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_dates_asked_for_change_also_on_a_read_only_file_and_a_folder() {
        use super::Dates;
        use std::time::{Duration, UNIX_EPOCH};
        let dir = std::env::temp_dir().join(format!("rf-dates-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("x.txt");
        std::fs::write(&file, b"x").unwrap();
        set_attrs(&file, READONLY, 0).unwrap();
        let (created, modified) = (UNIX_EPOCH + Duration::from_secs(1_000_000_000), UNIX_EPOCH - Duration::from_secs(100_000_000));
        let first = info(&file).unwrap();
        // the created date alone: the modified one and the attributes stay
        let was = set_dates(&file, Dates { created: Some(created), modified: None }).unwrap();
        let now = info(&file).unwrap();
        assert_eq!((ms(Ok(was.created.unwrap())), was.modified), (first.created_ms, None));
        assert_eq!((now.created_ms, now.modified_ms, now.attrs & READONLY), (1_000_000_000_000, first.modified_ms, READONLY));
        // before 1970, and back again
        let was = set_dates(&file, Dates { created: None, modified: Some(modified) }).unwrap();
        assert_eq!(info(&file).unwrap().modified_ms, -100_000_000_000);
        set_dates(&file, was).unwrap();
        assert_eq!(info(&file).unwrap().modified_ms, first.modified_ms);
        set_dates(&dir, Dates { created: Some(created), modified: Some(modified) }).unwrap();
        let folder = info(&dir).unwrap();
        assert_eq!((folder.created_ms, folder.modified_ms), (1_000_000_000_000, -100_000_000_000));
        assert!(set_dates(&dir.join("gone.txt"), Dates { created: Some(created), modified: None }).is_err());
        set_attrs(&file, 0, READONLY).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_read_that_stamps_the_access_time_is_undone() {
        let dir = std::env::temp_dir().join(format!("rf-atime-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("x.txt");
        std::fs::write(&file, b"x").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(5 * 24 * 3600);
        std::fs::File::options().write(true).open(&file).unwrap().set_times(std::fs::FileTimes::new().set_accessed(old)).unwrap();
        let was = std::fs::metadata(&file).unwrap().accessed().unwrap();
        // the stamp NTFS puts on a read, made by hand so the test does not depend on the volume's last-access setting
        let out = keeping_access_time(&file, || {
            std::fs::File::options().write(true).open(&file).unwrap().set_times(std::fs::FileTimes::new().set_accessed(std::time::SystemTime::now())).unwrap();
            7
        });
        assert_eq!(out, 7);
        assert_eq!(std::fs::metadata(&file).unwrap().accessed().unwrap(), was);
        // a path that does not exist just runs the read
        assert_eq!(keeping_access_time(&dir.join("none"), || 1), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Issue 6692: the names an antivirus may watch, on their own and above other folders.
    #[test]
    fn names_ending_in_a_space_or_a_dot_are_look_alikes() {
        for p in [r"C:\Windows ", r"C:\Windows \System32", r"\\?\C:\Windows.\System32\x.dll", r"C:\a\b...", "C:/Windows /System32"] {
            assert!(super::has_look_alike_name(std::path::Path::new(p)), "{p}");
        }
        for p in [r"C:\", r"C:\Windows\System32", r"\\?\C:\Program Files\a.b", r"\\.\C:\x", r"C:\a\..\b\.\c", r"C:\.git\ x", r"\\nas\media\"] {
            assert!(!super::has_look_alike_name(std::path::Path::new(p)), "{p}");
        }
    }

    /// A stream written to a file is listed with its size; the file's own content is not.
    #[test]
    fn named_streams_are_listed() {
        assert_eq!(super::stream_name(":Zone.Identifier:$DATA"), Some("Zone.Identifier"));
    }

    #[test]
    fn a_marked_file_is_blocked_until_unblocked() {
        let dir = std::env::temp_dir().join(format!("rf-motw-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("got.exe");
        std::fs::write(&f, b"MZ").unwrap();
        assert!(!super::zone_blocked(&f));
        super::mark_downloaded(&f, "ferry://Mac\u{0}").unwrap();
        assert!(super::zone_blocked(&f));
        super::unblock(&f).unwrap();
        assert!(!super::zone_blocked(&f));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(super::stream_name("::$DATA"), None);
        let f = std::env::temp_dir().join(format!("rf-streams-{}.txt", std::process::id()));
        std::fs::write(&f, b"content").unwrap();
        assert!(super::streams(&f).is_empty());
        let mut named = f.as_os_str().to_owned();
        named.push(":not");
        // (a volume without streams, FAT or a RAM disk: nothing to check)
        if std::fs::write(&named, b"12345").is_ok() {
            assert_eq!(super::streams(&f), vec![("not".to_string(), 5)]);
        }
        let _ = std::fs::remove_file(&f);
    }

    #[test]
    fn archive_and_not_indexed_toggle() {
        let dir = std::env::temp_dir().join(format!("rf-attrs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.txt");
        std::fs::write(&f, b"x").unwrap();
        super::set_attrs(&f, super::NOT_INDEXED, super::ARCHIVE).unwrap();
        let a = super::info(&f).unwrap().attrs;
        assert!(a & super::NOT_INDEXED != 0 && a & super::ARCHIVE == 0);
        super::set_attrs(&f, super::ARCHIVE, super::NOT_INDEXED).unwrap();
        let a = super::info(&f).unwrap().attrs;
        assert!(a & super::NOT_INDEXED == 0 && a & super::ARCHIVE != 0);
        // bits outside the four are ignored
        super::set_attrs(&f, super::COMPRESSED | super::ENCRYPTED, 0).unwrap();
        assert!(super::info(&f).unwrap().attrs & (super::COMPRESSED | super::ENCRYPTED) == 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn compression_toggles_on_ntfs() {
        let dir = std::env::temp_dir().join(format!("rf-compress-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.txt");
        std::fs::write(&f, vec![b'a'; 100_000]).unwrap();
        if super::volume_caps(&f).0 {
            super::set_compressed(&f, true).unwrap();
            assert!(super::info(&f).unwrap().attrs & super::COMPRESSED != 0);
            super::set_compressed(&f, false).unwrap();
            assert!(super::info(&f).unwrap().attrs & super::COMPRESSED == 0);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn attrs_tree_and_share_lookup() {
        use super::{NOT_INDEXED, info, set_attrs_tree};
        let dir = std::env::temp_dir().join(format!("rf-attrs-tree-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("alt/derin")).unwrap();
        std::fs::write(dir.join("a.txt"), b"x").unwrap();
        std::fs::write(dir.join("alt/b.txt"), b"x").unwrap();
        std::fs::write(dir.join("alt/derin/c.txt"), b"x").unwrap();
        // 3 folders (the root, alt, derin) + 3 files
        assert_eq!(set_attrs_tree(&dir, NOT_INDEXED, 0, &|| false).unwrap(), 6);
        assert!(info(&dir.join("alt/derin/c.txt")).unwrap().attrs & NOT_INDEXED != 0);
        assert!(info(&dir).unwrap().attrs & NOT_INDEXED != 0);
        assert_eq!(set_attrs_tree(&dir, NOT_INDEXED, 0, &|| false).unwrap(), 0);
        assert_eq!(set_attrs_tree(&dir, 0, NOT_INDEXED, &|| true).unwrap(), 0); // cancelled at once
        assert_eq!(set_attrs_tree(&dir, 0, NOT_INDEXED, &|| false).unwrap(), 6);
        assert_eq!(super::share_of(&dir), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn downloaded_mark_is_read_and_removed() {
        let p = std::env::temp_dir().join(format!("rf-zone-{}.exe", std::process::id()));
        std::fs::write(&p, b"MZ").unwrap();
        assert!(!super::zone_blocked(&p));
        std::fs::write(super::zone_stream(&p), "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://example.com/\r\n").unwrap();
        assert!(super::zone_blocked(&p));
        super::unblock(&p).unwrap();
        assert!(!super::zone_blocked(&p));
        assert_eq!(std::fs::read(&p).unwrap(), b"MZ"); // the file itself untouched
        super::unblock(&p).unwrap(); // nothing to remove: fine
        // a local-intranet mark is not a block
        std::fs::write(super::zone_stream(&p), "[ZoneTransfer]\r\nZoneId=1\r\n").unwrap();
        assert!(!super::zone_blocked(&p));
        std::fs::remove_file(&p).unwrap();
    }

    use super::*;

    /// A path past 260 characters: the listing shows such a file, so Properties has to work on it.
    #[test]
    fn a_file_past_260_characters_has_its_properties() {
        let dir = std::env::temp_dir().join(format!("rf-long-props-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let deep = dir.join("a".repeat(120)).join("b".repeat(120));
        std::fs::create_dir_all(&deep).unwrap();
        let f = deep.join("a.txt");
        std::fs::write(&f, vec![b'x'; 10_000]).unwrap();
        assert!(f.as_os_str().len() > 260);
        let mut named = f.as_os_str().to_owned();
        named.push(":not");
        let has_stream = std::fs::write(&named, b"12345").is_ok();

        assert!(info(&f).unwrap().size_on_disk.is_some(), "no size on disk");
        if has_stream {
            assert_eq!(streams(&f), vec![("not".to_string(), 5)]);
        }
        set_attrs(&f, NOT_INDEXED, ARCHIVE).unwrap();
        assert!(info(&f).unwrap().attrs & (NOT_INDEXED | ARCHIVE) == NOT_INDEXED);
        // the folder, its two folders and the file
        assert_eq!(set_attrs_tree(&dir, HIDDEN, 0, &|| false).unwrap(), 4);
        assert!(info(&f).unwrap().attrs & HIDDEN != 0);
        assert_eq!(volume_caps(&f), volume_caps(&dir));
        if volume_caps(&dir).0 {
            set_compressed(&f, true).unwrap();
            assert!(info(&f).unwrap().attrs & COMPRESSED != 0);
        }
        // (off only: on would make an encryption certificate for the user who runs the tests)
        if volume_caps(&dir).1 {
            set_encrypted(&f, false).unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn info_and_flags_roundtrip() {
        let dir = std::env::temp_dir().join(format!("rf-fileinfo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.txt");
        std::fs::write(&f, vec![b'x'; 10]).unwrap();
        let i = info(&f).unwrap();
        assert_eq!(i.size, 10);
        assert!(i.size_on_disk.unwrap() >= 10 || i.size_on_disk == Some(0));
        set_flags(&f, Some(true), Some(true)).unwrap();
        let a = info(&f).unwrap().attrs;
        assert!(a & FILE_ATTRIBUTE_READONLY.0 != 0 && a & FILE_ATTRIBUTE_HIDDEN.0 != 0);
        set_flags(&f, Some(false), Some(false)).unwrap();
        let a = info(&f).unwrap().attrs;
        assert!(a & FILE_ATTRIBUTE_READONLY.0 == 0 && a & FILE_ATTRIBUTE_HIDDEN.0 == 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The totals get what [`info`] gives a file or a folder, without the two names.
    #[test]
    fn totals_info_is_info_without_the_names() {
        let dir = std::env::temp_dir().join(format!("rf-totals-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.txt");
        std::fs::write(&f, vec![b'x'; 5000]).unwrap();
        for p in [&f, &dir] {
            let (full, light) = (info(p).unwrap(), info_for_totals(p).unwrap());
            assert_eq!(
                (light.is_dir, light.size, light.size_on_disk, light.attrs, light.created_ms, light.modified_ms),
                (full.is_dir, full.size, full.size_on_disk, full.attrs, full.created_ms, full.modified_ms)
            );
            assert_eq!((light.opens_with, light.type_name), (None, None));
        }
        let full = info(&f).unwrap();
        assert_eq!((full.opens_with, full.type_name), (opens_with(&f), type_name(&f)));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
