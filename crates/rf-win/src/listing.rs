use std::path::Path;

use rf_core::format::filetime_to_unix_ms;
use rf_core::{Entry, EntryKind, attrs};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES, ERROR_PATH_NOT_FOUND, GetLastError,
};
use windows::Win32::Storage::FileSystem::{
    FIND_FIRST_EX_FLAGS, FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic, FindExInfoStandard, FindExSearchLimitToDirectories, FindExSearchNameMatch,
    FindFirstFileExW,
    FindNextFileW, WIN32_FIND_DATAW,
};
use windows::core::PCWSTR;

use crate::wide::{from_wide, long_path};

#[derive(Debug, thiserror::Error)]
pub enum ListError {
    #[error("Klasör bulunamadı")]
    NotFound,
    #[error("Erişim reddedildi")]
    AccessDenied,
    #[error("Geçersiz klasör adı")]
    InvalidName,
    #[error("Sürücü hazır değil")]
    NotReady,
    #[error("Sürücüde medya yok")]
    NoMedia,
    #[error("Ağ yolu bulunamadı")]
    NetworkPath,
    /// The share's server did not answer the quick question of [`crate::netprobe`] (asleep, off or gone).
    #[error("Sunucu cevap vermiyor")]
    ServerSilent,
    #[error("Listeleme hatası (kod {0})")]
    Os(u32),
    #[error("İptal edildi")]
    Cancelled,
}

impl ListError {
    /// Whether `text` is the display string of [`ListError::NoMedia`] (avoids allocating per frame).
    pub fn is_no_media_text(text: &str) -> bool {
        text == "Sürücüde medya yok"
    }
}

/// Enumerates `dir` with the fastest Win32 path (basic info, large fetch) and streams entries
/// to `on_batch` in chunks so the UI can show the first items immediately.
///
/// `cancelled` is polled between batches; return early when the user navigated away.
///
/// A legacy junction such as `C:\ProgramData\Application Data` points at a folder the user may
/// read while Windows denies listing through the junction itself so that old paths keep working
/// without letting a walk circle back (issue 2047). When listing is denied and `dir` is a link,
/// its target is listed instead. The place shown stays the link and known children still open
/// through it. A plain folder that is denied stays denied.
pub fn list_dir(
    dir: &Path,
    batch_size: usize,
    cancelled: &dyn Fn() -> bool,
    on_batch: &mut dyn FnMut(Vec<Entry>),
) -> Result<usize, ListError> {
    match list_dir_here(dir, batch_size, cancelled, on_batch) {
        Err(ListError::AccessDenied) => match link_target(dir) {
            Some(target) if target != dir && target.is_dir() => list_dir_here(&target, batch_size, cancelled, on_batch),
            _ => Err(ListError::AccessDenied),
        },
        result => result,
    }
}

/// The folder a link or junction at `dir` points at. A relative target stands beside the link.
pub(crate) fn link_target(dir: &Path) -> Option<std::path::PathBuf> {
    let target = std::fs::read_link(dir).ok()?;
    Some(joined_target(dir, target))
}

fn joined_target(dir: &Path, target: std::path::PathBuf) -> std::path::PathBuf {
    if target.is_absolute() {
        target
    } else {
        dir.parent().map_or(target.clone(), |parent| parent.join(target))
    }
}

/// While it lives, this thread is shown Cloud Files placeholders as they are. Windows hides their reparse point and its tag from a
/// program that does not ask, so a file of a connected OneDrive read as an ordinary one and the sync status column went away.
/// For the listing only: everything else keeps seeing plain files.
struct SeePlaceholders(i8);

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlSetThreadPlaceholderCompatibilityMode(mode: i8) -> i8;
}

impl SeePlaceholders {
    fn new() -> Self {
        const PHCM_EXPOSE_PLACEHOLDERS: i8 = 2;
        // SAFETY: takes and returns a mode by value, for the calling thread only
        Self(unsafe { RtlSetThreadPlaceholderCompatibilityMode(PHCM_EXPOSE_PLACEHOLDERS) })
    }
}

impl Drop for SeePlaceholders {
    fn drop(&mut self) {
        // (a negative answer is an error: there is no earlier mode to go back to)
        if self.0 >= 0 {
            // SAFETY: as above
            unsafe { RtlSetThreadPlaceholderCompatibilityMode(self.0) };
        }
    }
}

fn list_dir_here(
    dir: &Path,
    batch_size: usize,
    cancelled: &dyn Fn() -> bool,
    on_batch: &mut dyn FnMut(Vec<Entry>),
) -> Result<usize, ListError> {
    // a sleeping or switched-off server: said in two seconds, not after Windows' own SMB timeout (21 s and more)
    if crate::localized::is_network(dir) && crate::netprobe::server_of(dir).is_some_and(|s| !crate::netprobe::answers(&s)) {
        return Err(ListError::ServerSilent);
    }
    let _see = SeePlaceholders::new();
    let mut pattern = long_path(dir);
    pattern.pop(); // NUL
    if pattern.last() != Some(&(b'\\' as u16)) {
        pattern.push(b'\\' as u16);
    }
    pattern.push(b'*' as u16);
    pattern.push(0);

    let mut data = WIN32_FIND_DATAW::default();
    let handle = unsafe {
        FindFirstFileExW(
            PCWSTR(pattern.as_ptr()),
            FindExInfoBasic,
            &mut data as *mut _ as *mut _,
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    let handle = match handle {
        Ok(h) => h,
        Err(_) => {
            let err = unsafe { GetLastError() };
            // Some volumes do not answer the quick form of this call (basic records, large fetch) and say "no more files" or "bad
            // parameter" for a root that does hold files: the roots of E: and F: on a Windows 10 PC opened as "Listing error code
            // 18" while their folders opened by path (issue 3729). Asked once more the plain way before anything is concluded.
            if !asks_again_plainly(err.0) {
                return classify_find_failure(dir, err.0);
            }
            let again = unsafe { FindFirstFileExW(PCWSTR(pattern.as_ptr()), FindExInfoStandard, &mut data as *mut _ as *mut _, FindExSearchNameMatch, None, FIND_FIRST_EX_FLAGS(0)) };
            match again {
                Ok(h) => h,
                Err(_) => {
                    let err = unsafe { GetLastError() };
                    return classify_find_failure(dir, err.0);
                }
            }
        }
    };

    let mut total = 0usize;
    let mut batch = Vec::with_capacity(batch_size.min(4096));
    // on network folders that would be a round trip per folder: skipped there
    let localize = !crate::localized::is_network(dir);
    // (issue 4222: a folder that is on this device loses the Cloud Files tag its files keep, so
    // items listed inside a registered sync root count as synced by where they stand)
    let roots = sync_root_paths();
    let in_sync = inside_sync_root(dir, &roots);
    let result = loop {
        if let Some(mut e) = to_entry(&data) {
            if in_sync || (e.is_dir() && roots.iter().any(|r| same_path(&dir.join(&*e.name), r))) {
                e.cloud = true;
            }
            // Explorer's localized folder names (only read-only / system folders can have one)
            if localize && e.is_dir() && e.attrs & (attrs::READONLY | attrs::SYSTEM) != 0 {
                e.label = crate::localized::folder_label(&dir.join(&*e.name), Some(e.attrs));
            }
            batch.push(e);
            if batch.len() >= batch_size {
                total += batch.len();
                on_batch(std::mem::replace(&mut batch, Vec::with_capacity(batch_size.min(4096))));
                if cancelled() {
                    break Err(ListError::Cancelled);
                }
            }
        }
        if unsafe { FindNextFileW(handle, &mut data) }.is_err() {
            let err = unsafe { GetLastError() };
            if err == ERROR_NO_MORE_FILES {
                break Ok(());
            }
            break Err(ListError::Os(err.0));
        }
    };
    unsafe {
        let _ = FindClose(handle);
    }
    if !batch.is_empty() {
        total += batch.len();
        on_batch(batch);
    }
    result.map(|_| total)
}

/// Whether the folder `dir` holds at least one folder, by its first entries only: `Some(false)` when it surely holds none (the folder
/// tree then shows no arrow on it, as Explorer's, discussion 1232), `None` when it can't be told (no access, gone, a name the call
/// refuses). Stops at the first folder it meets; `FindExSearchLimitToDirectories` only lets the file system skip files where it
/// can, so every entry is still looked at.
pub fn has_subfolder(dir: &Path) -> Option<bool> {
    let mut pattern = long_path(&dir.join("*"));
    if pattern.last() != Some(&0) {
        pattern.push(0);
    }
    let mut data = WIN32_FIND_DATAW::default();
    let handle = unsafe {
        FindFirstFileExW(PCWSTR(pattern.as_ptr()), FindExInfoBasic, &mut data as *mut _ as *mut _, FindExSearchLimitToDirectories, None, FIND_FIRST_EX_LARGE_FETCH)
    }
    .ok()?;
    let mut found = false;
    loop {
        if data.dwFileAttributes & attrs::DIRECTORY != 0 {
            let name = from_wide(&data.cFileName);
            if name != "." && name != ".." {
                found = true;
                break;
            }
        }
        if unsafe { FindNextFileW(handle, &mut data) }.is_err() {
            break;
        }
    }
    unsafe {
        let _ = FindClose(handle);
    }
    Some(found)
}

/// The entry `name` in `dir` as [`list_dir`] would list it (the same source, the same fields):
/// `Ok(None)` when there is no such entry (deleted, renamed away), `Err` when it can't be told
/// (no access, the folder itself gone…). The name comes back as the disk spells it.
pub fn stat_entry(dir: &Path, name: &str) -> Result<Option<Entry>, ListError> {
    let _see = SeePlaceholders::new();
    if name.is_empty() || name.contains(['*', '?', '\\', '/']) {
        return Err(ListError::InvalidName);
    }
    let mut pattern = long_path(&dir.join(name));
    if pattern.last() != Some(&0) {
        pattern.push(0);
    }
    let mut data = WIN32_FIND_DATAW::default();
    let handle = unsafe { FindFirstFileExW(PCWSTR(pattern.as_ptr()), FindExInfoBasic, &mut data as *mut _ as *mut _, FindExSearchNameMatch, None, Default::default()) };
    let handle = match handle {
        Ok(h) => h,
        Err(_) => {
            let err = unsafe { GetLastError() };
            return match err {
                ERROR_FILE_NOT_FOUND => Ok(None),
                ERROR_PATH_NOT_FOUND => Err(ListError::NotFound),
                ERROR_ACCESS_DENIED => Err(ListError::AccessDenied),
                e => Err(ListError::Os(e.0)),
            };
        }
    };
    unsafe {
        let _ = FindClose(handle);
    }
    let Some(mut e) = to_entry(&data) else { return Ok(None) };
    // (issue 4222: as in `list_dir`, where the item stands can make it a synced one)
    let roots = sync_root_paths();
    if inside_sync_root(dir, &roots) || roots.iter().any(|r| same_path(&dir.join(&*e.name), r)) {
        e.cloud = true;
    }
    if e.is_dir() && e.attrs & (attrs::READONLY | attrs::SYSTEM) != 0 && !crate::localized::is_network(dir) {
        e.label = crate::localized::folder_label(&dir.join(&*e.name), Some(e.attrs));
    }
    Ok(Some(e))
}

pub(crate) fn to_entry(d: &WIN32_FIND_DATAW) -> Option<Entry> {
    let len = d.cFileName.iter().position(|&c| c == 0).unwrap_or(d.cFileName.len());
    let units = &d.cFileName[..len];
    // A typical Windows name is ASCII. Entry::new copies it into the entry's shared name,
    // so avoid first allocating an intermediate String. Preserve the lossy UTF-16 conversion
    // exactly for every other name, including an unpaired surrogate.
    let mut ascii;
    let decoded;
    let name = if units.iter().all(|&u| u <= 0x7f) {
        ascii = [0u8; 260];
        for (src, dst) in units.iter().zip(&mut ascii[..len]) {
            *dst = *src as u8;
        }
        std::str::from_utf8(&ascii[..len]).expect("ASCII file name")
    } else {
        decoded = String::from_utf16_lossy(units);
        &decoded
    };
    if name == "." || name == ".." {
        return None;
    }
    let a = d.dwFileAttributes;
    let kind = if a & attrs::DIRECTORY != 0 { EntryKind::Dir } else { EntryKind::File };
    let size = ((d.nFileSizeHigh as u64) << 32) | d.nFileSizeLow as u64;
    let ft = |f: windows::Win32::Foundation::FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    let mut e = Entry::new(
        name,
        kind,
        if kind == EntryKind::Dir { 0 } else { size },
        filetime_to_unix_ms(ft(d.ftLastWriteTime)),
        filetime_to_unix_ms(ft(d.ftCreationTime)),
        a,
    );
    // (the find data carries a reparse point's tag in `dwReserved0`)
    e.link = a & attrs::REPARSE_POINT != 0 && is_link_tag(d.dwReserved0);
    e.cloud = a & attrs::REPARSE_POINT != 0 && is_cloud_tag(d.dwReserved0);
    // (the rest of the program goes on seeing a cloud file as the ordinary one it behaves as)
    if e.cloud {
        e.attrs &= !attrs::REPARSE_POINT;
    }
    Some(e)
}

/// Whether a failed first look is asked again the plain way (standard records, no large fetch): ERROR_NO_MORE_FILES, which a
/// first look should never give for a folder that holds something, and ERROR_INVALID_PARAMETER / ERROR_NOT_SUPPORTED /
/// ERROR_INVALID_FUNCTION, a file system that does not know the quick form.
fn asks_again_plainly(code: u32) -> bool {
    matches!(code, 18 | 87 | 50 | 1)
}

/// Classifies a failed `FindFirstFileExW` on `dir`, checking whether an optical or removable drive
/// has no media loaded only for the error codes that can mean empty media.
fn classify_find_failure(dir: &Path, code: u32) -> Result<usize, ListError> {
    let drive_root = is_drive_root(dir);
    let no_media = match code {
        21 => drive_letter(dir).is_some_and(|l| matches!(crate::drives::kind_of(l), crate::drives::DriveKind::Optical | crate::drives::DriveKind::Removable)),
        87 if drive_root => drive_letter(dir).is_some_and(|l| {
            matches!(crate::drives::kind_of(l), crate::drives::DriveKind::Optical | crate::drives::DriveKind::Removable)
                && crate::drives::has_no_media(l)
        }),
        _ => false,
    };
    find_failure(code, drive_root, no_media)
}

/// What a failed `FindFirstFileExW` on `dir` means for the listing: an empty folder (`Ok(0)`) or an error.
fn find_failure(code: u32, drive_root: bool, no_media: bool) -> Result<usize, ListError> {
    Err(match code {
        // ERROR_FILE_NOT_FOUND: an empty root. ERROR_NO_MORE_FILES: the same said another way (some volumes, issue 3729); it is
        // the end of a listing, never a failure.
        2 | 18 => return Ok(0),
        // ERROR_INVALID_FUNCTION / ERROR_UNRECOGNIZED_VOLUME on a drive's root: a blank CD or DVD (or a disc with no file system
        // yet), which File Explorer shows as an empty disc to burn; it said "List error (code 1)" (issue 1834)
        1 | 1005 if drive_root => return Ok(0),
        3 => ListError::NotFound,      // ERROR_PATH_NOT_FOUND
        5 => ListError::AccessDenied,  // ERROR_ACCESS_DENIED
        // ERROR_INVALID_NAME / ERROR_DIRECTORY / ERROR_BAD_PATHNAME
        123 | 267 | 161 => ListError::InvalidName,
        // Empty CD/DVD drive, USB floppy, or empty card-reader slot: ERROR_NO_MEDIA_IN_DRIVE (1112),
        // ERROR_NOT_READY (21), or ERROR_INVALID_PARAMETER (87) on the root of an optical/removable drive with no media
        1112 => ListError::NoMedia,
        21 if no_media => ListError::NoMedia,
        87 if drive_root && no_media => ListError::NoMedia,
        // ERROR_NOT_READY (non-removable device not ready) / ERROR_DEV_NOT_EXIST
        21 | 55 => ListError::NotReady,
        // ERROR_BAD_NETPATH / ERROR_BAD_NET_NAME / ERROR_NETWORK_UNREACHABLE / ERROR_LOGON_FAILURE…
        53 | 67 | 1231 | 1222 | 64 => ListError::NetworkPath,
        e => ListError::Os(e),
    })
}

/// The drive letter of a local path (`D:\`, `D:\sub`, `\\?\D:\`), if it has one.
fn drive_letter(dir: &Path) -> Option<char> {
    let s = dir.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let b = s.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':').then(|| (b[0] as char).to_ascii_uppercase())
}

/// `C:\` (also `\\?\C:\`): the top of a drive.
fn is_drive_root(dir: &Path) -> bool {
    let s = dir.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let b = s.trim_end_matches('\\').as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// A Cloud Files placeholder's reparse tag (IO_REPARSE_TAG_CLOUD and its sixteen provider subtypes `0x9000_X01A`).
fn is_cloud_tag(tag: u32) -> bool {
    const IO_REPARSE_TAG_CLOUD: u32 = 0x9000_001A;
    const SUBTYPE_BITS: u32 = 0x0000_F000;
    tag & !SUBTYPE_BITS == IO_REPARSE_TAG_CLOUD
}

/// The registered sync roots, read again at most once a minute: a listing is asked for often and
/// the roots change only when a sync program is set up or removed.
fn sync_root_paths() -> Vec<std::path::PathBuf> {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static CACHE: Mutex<Option<(Instant, Vec<std::path::PathBuf>)>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((at, roots)) = &*cache {
        if at.elapsed() < Duration::from_secs(60) {
            return roots.clone();
        }
    }
    let roots: Vec<std::path::PathBuf> = crate::syncroots::list().into_iter().map(|r| r.path).collect();
    *cache = Some((Instant::now(), roots.clone()));
    roots
}

/// A path as paths are compared here: one separator, no long path prefix, no trailing separator,
/// letters folded (Windows paths do not tell case apart).
fn folded_path(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\");
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    s.trim_end_matches('\\').to_lowercase()
}

fn same_path(a: &Path, b: &Path) -> bool {
    folded_path(a) == folded_path(b)
}

/// Whether `dir` is a registered sync root or stands inside one. Only then do its items count as
/// synced by where they stand: a plain folder beside a sync root does not (issue 2613) and an old
/// pinned attribute outside one does not either (issue 3437).
fn inside_sync_root(dir: &Path, roots: &[std::path::PathBuf]) -> bool {
    let dir = folded_path(dir);
    roots.iter().any(|r| {
        let root = folded_path(r);
        dir == root || dir.strip_prefix(&root).is_some_and(|rest| rest.starts_with('\\'))
    })
}

/// The reparse tags of a symbolic link and of a junction (or a volume mount point): the ones Explorer marks with its arrow.
fn is_link_tag(tag: u32) -> bool {
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
    const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
    matches!(tag, IO_REPARSE_TAG_MOUNT_POINT | IO_REPARSE_TAG_SYMLINK)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue 1834: a blank disc's root lists as empty, not as "List error (code 1)"; only a drive's root, since the same code
    /// elsewhere is a real error.
    #[test]
    fn find_record_name_conversion_matches_the_original_utf16_decoder() {
        let make = |units: &[u16]| {
            let mut d = WIN32_FIND_DATAW::default();
            d.cFileName[..units.len()].copy_from_slice(units);
            d.nFileSizeLow = 123;
            d
        };
        let names = ["Normal.TXT", "x", "Folder.with.dot", "Şarkı.mp3", "文件📷.pdf", "cafe\u{0301}.png"];
        for name in names {
            let data = make(&name.encode_utf16().collect::<Vec<_>>());
            let entry = to_entry(&data).unwrap();
            assert_eq!(entry.name.as_ref(), from_wide(&data.cFileName));
            assert_eq!(entry.size, 123);
        }
        let data = make(&[b'x' as u16, 0xd800, b'.' as u16, b't' as u16, b'x' as u16, b't' as u16]);
        assert_eq!(to_entry(&data).unwrap().name.as_ref(), from_wide(&data.cFileName));
        let mut folder = make(&"folder.txt".encode_utf16().collect::<Vec<_>>());
        folder.dwFileAttributes = attrs::DIRECTORY;
        let entry = to_entry(&folder).unwrap();
        assert!(entry.is_dir());
        assert!(entry.ext.is_empty());
        assert_eq!(entry.size, 0);
        for name in [".", ".."] {
            assert!(to_entry(&make(&name.encode_utf16().collect::<Vec<_>>())).is_none());
        }
        let full = make(&[b'a' as u16; 260]);
        assert_eq!(to_entry(&full).unwrap().name.len(), 260);
    }

    #[test]
    fn a_blank_disc_is_an_empty_drive() {
        assert_eq!(find_failure(1, true, false).ok(), Some(0));
        assert_eq!(find_failure(1005, true, false).ok(), Some(0));
        assert!(matches!(find_failure(1, false, false), Err(ListError::Os(1))));
        assert!(matches!(find_failure(21, true, false), Err(ListError::NotReady)));
        assert_eq!(find_failure(2, false, false).ok(), Some(0));
        // issue 3729: "no more files" at the first look is an empty folder, on a root or anywhere, never "Listing error code 18";
        // and it, like a file system that does not know the quick form of the call, is asked once more the plain way first
        assert_eq!(find_failure(18, true, false).ok(), Some(0));
        assert_eq!(find_failure(18, false, false).ok(), Some(0));
        assert!(super::asks_again_plainly(18) && super::asks_again_plainly(87) && super::asks_again_plainly(50) && super::asks_again_plainly(1));
        assert!(!super::asks_again_plainly(5) && !super::asks_again_plainly(3) && !super::asks_again_plainly(2));
        assert!(is_drive_root(Path::new("E:")) && is_drive_root(Path::new(r"E:\")) && is_drive_root(Path::new(r"\\?\E:\")));
        assert!(!is_drive_root(Path::new(r"E:\a")) && !is_drive_root(Path::new(r"\\server\share")));
    }

    /// Optical drives, USB floppies and empty card-reader slots with no media report `NoMedia`
    /// instead of a raw `Listing error (code 87)` or a generic `NotReady`; non-removable drives
    /// and non-root code 87 errors keep their original classification.
    #[test]
    fn an_empty_removable_or_optical_drive_reports_no_media() {
        assert!(matches!(find_failure(1112, true, false), Err(ListError::NoMedia)));
        assert!(matches!(find_failure(1112, false, false), Err(ListError::NoMedia)));
        assert!(matches!(find_failure(21, true, true), Err(ListError::NoMedia)));
        assert!(matches!(find_failure(21, false, true), Err(ListError::NoMedia)));
        assert!(matches!(find_failure(87, true, true), Err(ListError::NoMedia)));
        assert!(matches!(find_failure(87, false, true), Err(ListError::Os(87))));
        assert!(matches!(find_failure(87, true, false), Err(ListError::Os(87))));
        assert!(matches!(find_failure(21, true, false), Err(ListError::NotReady)));
        assert!(ListError::is_no_media_text(&ListError::NoMedia.to_string()));
        assert!(!ListError::is_no_media_text(&ListError::NotReady.to_string()));
        assert_eq!(drive_letter(Path::new("d:")), Some('D'));
        assert_eq!(drive_letter(Path::new(r"D:\")), Some('D'));
        assert_eq!(drive_letter(Path::new(r"\\?\d:\sub")), Some('D'));
        assert_eq!(drive_letter(Path::new(r"\\server\share")), None);
    }

    /// Issue 1719: Huawei Family Storage marks its folders only with a Cloud Files tag (`0x9000601a`, attributes 0x410), with none
    /// of the "online only" bits OneDrive sets, so a synced folder that held only folders showed no Status column.
    #[test]
    fn a_cloud_files_tag_of_any_provider_is_a_cloud_item() {
        for tag in [0x9000_001A, 0x9000_401A, 0x9000_601A, 0x9000_701A, 0x9000_F01A] {
            assert!(is_cloud_tag(tag), "{tag:#x}");
        }
        for tag in [0xA000_0003, 0xA000_000C, 0x8000_0013, 0x8000_0017, 0] {
            assert!(!is_cloud_tag(tag), "{tag:#x}");
        }
    }

    /// Issue 4222: folders inside OneDrive showed no sync status while files did. A folder on this
    /// device has no Cloud Files tag left, so where it stands decides: inside a registered sync
    /// root it counts as synced, beside the root it does not.
    #[test]
    fn a_folder_inside_a_sync_root_counts_as_synced_and_one_beside_it_does_not() {
        let roots = vec![std::path::PathBuf::from(r"C:\Users\me\OneDrive")];
        assert!(inside_sync_root(Path::new(r"C:\Users\me\OneDrive"), &roots));
        assert!(inside_sync_root(Path::new(r"c:\users\me\onedrive\Photos\2026"), &roots));
        assert!(inside_sync_root(Path::new(r"\\?\C:\Users\me\OneDrive\Photos"), &roots));
        assert!(!inside_sync_root(Path::new(r"C:\Users\me"), &roots));
        assert!(!inside_sync_root(Path::new(r"C:\Users\me\OneDrive old"), &roots));
        assert!(!inside_sync_root(Path::new(r"D:\OneDrive\Photos"), &roots));
        assert!(same_path(Path::new(r"C:\Users\me\OneDrive\"), &roots[0]));
    }

    #[test]
    fn a_folder_with_files_only_has_no_subfolder() {
        let dir = std::env::temp_dir().join(format!("rf-subfolder-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("leaf")).unwrap();
        std::fs::write(dir.join("leaf").join("a.txt"), b"x").unwrap();
        std::fs::create_dir_all(dir.join("branch").join("inner")).unwrap();
        std::fs::create_dir_all(dir.join("empty")).unwrap();
        assert_eq!(has_subfolder(&dir.join("leaf")), Some(false), "files only");
        assert_eq!(has_subfolder(&dir.join("empty")), Some(false));
        assert_eq!(has_subfolder(&dir.join("branch")), Some(true));
        assert_eq!(has_subfolder(&dir.join("gone")), None, "can't be told");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A junction is listed as a link; the plain folder beside it is not (issue 50). A junction needs no rights to make, unlike a
    /// symbolic link.
    #[test]
    fn a_junction_is_listed_as_a_link() {
        let dir = std::env::temp_dir().join(format!("rf-link-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("real")).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(dir.join("joined"))
            .arg(dir.join("real"))
            .output()
            .is_ok_and(|o| o.status.success());
        if !made {
            let _ = std::fs::remove_dir_all(&dir);
            eprintln!("mklink /J did not run here: skipped");
            return;
        }
        let mut seen = Vec::new();
        list_dir(&dir, 100, &|| false, &mut |b| seen.extend(b)).unwrap();
        let link_of = |n: &str| seen.iter().find(|e| &*e.name == n).map(|e| e.link);
        assert_eq!((link_of("joined"), link_of("real")), (Some(true), Some(false)));
        assert!(!is_link_tag(0x9000_601A), "a cloud placeholder's tag is not a link");
        let _ = std::fs::remove_dir(dir.join("joined"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lists_temp_dir() {
        let dir = std::env::temp_dir().join(format!("rf-list-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        for i in 0..250 {
            std::fs::write(dir.join(format!("f{i}.txt")), b"hello").unwrap();
        }
        let mut all = Vec::new();
        let mut batches = 0;
        let n = list_dir(&dir, 100, &|| false, &mut |b| {
            batches += 1;
            all.extend(b)
        })
        .unwrap();
        assert_eq!(n, 251);
        assert_eq!(all.len(), 251);
        assert!(batches >= 3);
        assert!(all.iter().any(|e| e.is_dir() && &*e.name == "sub"));
        assert!(all.iter().any(|e| &*e.name == "f7.txt" && e.size == 5 && &*e.ext == "txt"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Issue 2047: a denied legacy junction is listed through its target. The target may be
    /// stored beside the link as a relative path so it is joined to the link's parent.
    #[test]
    fn a_link_target_is_joined_to_the_links_parent() {
        let dir = Path::new(r"C:\ProgramData\Application Data");
        assert_eq!(joined_target(dir, r"C:\ProgramData".into()), Path::new(r"C:\ProgramData"));
        assert_eq!(joined_target(dir, r"..\Shared".into()), Path::new(r"C:\ProgramData\..\Shared"));
    }

    /// Issue 2047: listing a junction whose own listing is denied still shows the target.
    /// The deny is put on the junction itself with `icacls /L`, the way Windows guards the
    /// legacy junctions. Where that cannot be set up the test steps aside.
    #[test]
    fn a_denied_junction_lists_its_target() {
        let dir = std::env::temp_dir().join(format!("rf-denied-link-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("real")).unwrap();
        std::fs::write(dir.join("real").join("inside.txt"), b"x").unwrap();
        let link = dir.join("joined");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(dir.join("real"))
            .output()
            .is_ok_and(|o| o.status.success());
        let denied = made
            && std::process::Command::new("icacls")
                .arg(&link)
                .args(["/deny", "Everyone:(RD)", "/L"])
                .output()
                .is_ok_and(|o| o.status.success());
        if !denied {
            let _ = std::fs::remove_dir(&link);
            let _ = std::fs::remove_dir_all(&dir);
            eprintln!("a denied junction could not be set up here: skipped");
            return;
        }
        let mut seen = Vec::new();
        let listed = list_dir(&link, 100, &|| false, &mut |b| seen.extend(b));
        let _ = std::fs::remove_dir(&link);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(listed.ok(), Some(1));
        assert!(seen.iter().any(|e| &*e.name == "inside.txt"));
    }

    #[test]
    fn missing_dir() {
        let r = list_dir(Path::new(r"C:\definitely\not\here\rf"), 100, &|| false, &mut |_| {});
        assert!(matches!(r, Err(ListError::NotFound)));
    }
}
