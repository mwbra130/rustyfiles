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

/// `.` and `..` are worked out here, from the path as it is shown, the way Windows follows such a link. The listing opens its paths
/// with `\\?\`, where Windows takes them for names, and a denied link to `..\Other` said "Invalid folder name". (Not
/// `std::path::absolute`: it drops a dot or a space at the end of a name.)
fn joined_target(dir: &Path, target: std::path::PathBuf) -> std::path::PathBuf {
    use std::path::Component;
    if target.is_absolute() {
        return target;
    }
    let Some(parent) = dir.parent() else { return target };
    let mut at = parent.to_path_buf();
    for part in target.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                at.pop();
            }
            part => at.push(part),
        }
    }
    at
}

/// While it lives, this thread is shown Cloud Files placeholders as they are. Windows hides their reparse point and its tag from a
/// program that does not ask, so a file of a connected OneDrive read as an ordinary one and the sync status column went away.
/// For the listing only: everything else keeps seeing plain files.
///
/// The call is asked for by name while the program runs and is not linked into it. It arrived with Windows 10 1709. A linked name
/// that an older Windows does not have stops the whole program before it opens (issue 7089: Windows 10 LTSB 1607). Such a Windows
/// has no Cloud Files placeholders either. There is nothing to expose there and the listing goes on as it is.
struct SeePlaceholders(i8);

type SetPlaceholderMode = unsafe extern "system" fn(i8) -> i8;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> *mut std::ffi::c_void;
    fn GetProcAddress(module: *mut std::ffi::c_void, name: *const u8) -> Option<SetPlaceholderMode>;
}

/// The placeholder mode call of this Windows. Nothing on a Windows too old to have it. Asked once.
fn set_placeholder_mode() -> Option<SetPlaceholderMode> {
    static SET: std::sync::OnceLock<Option<SetPlaceholderMode>> = std::sync::OnceLock::new();
    *SET.get_or_init(|| {
        let ntdll = crate::wide::wide("ntdll.dll");
        // SAFETY: ntdll stands in every process and both names end with a NUL. The call found this way takes and returns a mode
        // by value for the calling thread only.
        unsafe {
            let module = GetModuleHandleW(ntdll.as_ptr());
            if module.is_null() {
                None
            } else {
                GetProcAddress(module, c"RtlSetThreadPlaceholderCompatibilityMode".as_ptr().cast())
            }
        }
    })
}

impl SeePlaceholders {
    fn new() -> Self {
        const PHCM_EXPOSE_PLACEHOLDERS: i8 = 2;
        // (nothing found means no earlier mode to go back to, as a negative answer from the call itself does)
        Self(set_placeholder_mode().map_or(-1, |set| unsafe { set(PHCM_EXPOSE_PLACEHOLDERS) }))
    }
}

impl Drop for SeePlaceholders {
    fn drop(&mut self) {
        // (a negative answer is an error: there is no earlier mode to go back to)
        if self.0 >= 0 {
            if let Some(set) = set_placeholder_mode() {
                // SAFETY: as above
                unsafe { set(self.0) };
            }
        }
    }
}

fn list_dir_here(
    dir: &Path,
    batch_size: usize,
    cancelled: &dyn Fn() -> bool,
    on_batch: &mut dyn FnMut(Vec<Entry>),
) -> Result<usize, ListError> {
    let network = crate::localized::is_network(dir);
    // a sleeping or switched-off server: said in two seconds, not after Windows' own SMB timeout (21 s and more)
    if network && crate::netprobe::server_of(dir).is_some_and(|s| !crate::netprobe::answers(&s)) {
        return Err(ListError::ServerSilent);
    }
    if !network {
        return look_through(dir, batch_size, cancelled, on_batch, true, network);
    }
    let looks = ask_the_share(cancelled, &mut |ms| std::thread::sleep(std::time::Duration::from_millis(ms)), &mut |last| {
        let mut given = false;
        let answer = look_through(dir, batch_size, cancelled, &mut |b| { given = true; on_batch(b) }, last, network);
        (answer, given)
    });
    if let Some(e) = &looks.first_error {
        match &looks.answer {
            Ok(0) => log::warn!("listing: a network folder answered \"{e}\" first and then had nothing in it, {} looks", looks.count),
            Ok(n) => log::warn!("listing: a network folder answered \"{e}\" first and showed {n} entries at look {}", looks.count),
            Err(_) => {}
        }
    }
    looks.answer
}

/// The pauses before a network folder is asked again after an error. Short, because a folder that is really gone waits for all of them.
const SHARE_PAUSES_MS: [u64; 2] = [150, 500];

/// What came of asking a share for a folder: the answer to show, the first error on the way to it, and how often it was asked.
struct ShareLooks {
    answer: Result<usize, ListError>,
    first_error: Option<String>,
    count: usize,
}

/// Asks a share for a folder until it answers. A Synology NAS answered the first look with "invalid name", "invalid handle" or "nothing
/// here", and the same folder opened when it was asked for again (issue 7641). With one repeat the reporter still met folders that
/// looked empty: "nothing here" right after an error was taken as the truth. So after an error an empty answer is asked for again too.
/// A folder that is empty without any error is asked for twice, without a pause.
/// `look(last)` gives the answer and whether entries were handed over; once some were, there is no way back to the beginning.
fn ask_the_share(
    cancelled: &dyn Fn() -> bool,
    pause: &mut dyn FnMut(u64),
    look: &mut dyn FnMut(bool) -> (Result<usize, ListError>, bool),
) -> ShareLooks {
    let (mut answer, mut given) = look(false);
    let mut first_error: Option<String> = None;
    let mut count = 1;
    for (n, ms) in SHARE_PAUSES_MS.into_iter().enumerate() {
        if given || cancelled() || !asks_the_share_again(&answer) {
            break;
        }
        if let (None, Err(e)) = (&first_error, &answer) {
            first_error = Some(e.to_string());
        }
        if first_error.is_some() {
            pause(ms);
            if cancelled() {
                break;
            }
        } else if n > 0 {
            break; // empty twice and never an error: it is empty
        }
        (answer, given) = look(n + 1 == SHARE_PAUSES_MS.len());
        count += 1;
    }
    ShareLooks { answer, first_error, count }
}

/// Whether what a share said about a folder is asked for once more: an answer that can be a passing one, or nothing in it.
fn asks_the_share_again(first: &Result<usize, ListError>) -> bool {
    matches!(first, Ok(0) | Err(ListError::NotFound | ListError::InvalidName | ListError::Os(_)))
}

/// The Win32 code of a failed call. Taken from the error itself: making it asks COM for details, and `GetLastError` after that can
/// be another call's.
fn win32_code(e: &windows::core::Error) -> u32 {
    e.code().0 as u32 & 0xFFFF
}

/// One look through `dir`. `last`: no other look follows, so what was read before a failure is handed over.
/// `network` is the answer `list_dir_here` already asked for, so the drive is not asked twice.
fn look_through(
    dir: &Path,
    batch_size: usize,
    cancelled: &dyn Fn() -> bool,
    on_batch: &mut dyn FnMut(Vec<Entry>),
    last: bool,
    network: bool,
) -> Result<usize, ListError> {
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
        Err(e) => {
            let err = win32_code(&e);
            // Some volumes do not answer the quick form of this call (basic records, large fetch) and say "no more files" or "bad
            // parameter" for a root that does hold files: the roots of E: and F: on a Windows 10 PC opened as "Listing error code
            // 18" while their folders opened by path (issue 3729). Asked once more the plain way before anything is concluded.
            if !asks_again_plainly(err) {
                return classify_find_failure(dir, err);
            }
            let again = unsafe { FindFirstFileExW(PCWSTR(pattern.as_ptr()), FindExInfoStandard, &mut data as *mut _ as *mut _, FindExSearchNameMatch, None, FIND_FIRST_EX_FLAGS(0)) };
            match again {
                Ok(h) => h,
                Err(e) => return classify_find_failure(dir, win32_code(&e)),
            }
        }
    };

    let mut total = 0usize;
    let mut batch = Vec::with_capacity(batch_size.min(4096));
    // on network folders that would be a round trip per folder: skipped there
    let localize = !network;
    // (issue 4222: a folder that is on this device loses the Cloud Files tag its files keep, so
    // items listed inside a registered sync root count as synced by where they stand; with no
    // sync roots there is nothing to compare, so the folder is not folded either)
    let folded_roots = folded_sync_roots();
    let folded_dir = if folded_roots.is_empty() { String::new() } else { folded_path(dir) };
    let in_sync = inside_folded_dir(&folded_dir, &folded_roots);
    let child_roots = ChildSyncRoots::new(dir, &folded_dir, &folded_roots);
    let result = loop {
        if let Some(mut e) = to_entry(&data) {
            if in_sync || (e.is_dir() && child_roots.contains(&e.name)) {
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
        if let Err(e) = unsafe { FindNextFileW(handle, &mut data) } {
            let err = win32_code(&e);
            if err == ERROR_NO_MORE_FILES.0 {
                break Ok(());
            }
            break Err(ListError::Os(err));
        }
    };
    unsafe {
        let _ = FindClose(handle);
    }
    // (nothing handed over yet and another look to come: that one starts from the beginning)
    let again = !last && total == 0 && result.is_err();
    if !batch.is_empty() && !again {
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
    if synced_by_where_it_stands(dir, &e.name, &folded_sync_roots()) {
        e.cloud = true;
    }
    if e.is_dir() && e.attrs & (attrs::READONLY | attrs::SYSTEM) != 0 && !crate::localized::is_network(dir) {
        e.label = crate::localized::folder_label(&dir.join(&*e.name), Some(e.attrs));
    }
    Ok(Some(e))
}

pub(crate) fn to_entry(d: &WIN32_FIND_DATAW) -> Option<Entry> {
    // The shared entry name owns its bytes. For ASCII, avoid first allocating a UTF-16
    // conversion String. Stop at the first NUL or non-ASCII unit; all other names use the
    // original lossy decoder (including malformed UTF-16).
    let len = d.cFileName.iter().position(|&u| u == 0 || u > 0x7f).unwrap_or(d.cFileName.len());
    let mut ascii;
    let decoded;
    let name = if d.cFileName.get(len).is_none_or(|&u| u == 0) {
        ascii = [0u8; 260];
        for (src, dst) in d.cFileName[..len].iter().zip(&mut ascii[..len]) {
            *dst = *src as u8;
        }
        std::str::from_utf8(&ascii[..len]).expect("ASCII file name")
    } else {
        decoded = from_wide(&d.cFileName);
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
pub(crate) fn is_cloud_tag(tag: u32) -> bool {
    const IO_REPARSE_TAG_CLOUD: u32 = 0x9000_001A;
    const SUBTYPE_BITS: u32 = 0x0000_F000;
    tag & !SUBTYPE_BITS == IO_REPARSE_TAG_CLOUD
}

/// The registered sync roots, folded as paths are compared here, read again at most once a
/// minute: a listing is asked for often and the roots change only when a sync program is set up
/// or removed. The folded roots are shared, so a listing or a changed name takes a reference
/// instead of a fresh copy of every root, folded again.
fn folded_sync_roots() -> std::sync::Arc<[String]> {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static CACHE: Mutex<Option<(Instant, std::sync::Arc<[String]>)>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((at, roots)) = &*cache {
        if at.elapsed() < Duration::from_secs(60) {
            return roots.clone();
        }
    }
    let roots: Vec<std::path::PathBuf> = crate::syncroots::list().into_iter().map(|r| r.path).collect();
    let folded: std::sync::Arc<[String]> = folded_paths(&roots).into();
    *cache = Some((Instant::now(), folded.clone()));
    folded
}

/// Whether the entry `name` in `dir` counts as synced by where it stands (issue 4222): `dir` is a
/// registered sync root or stands inside one, or the entry itself is a root. The folder is folded
/// once for both checks, and not at all when there are no sync roots.
fn synced_by_where_it_stands(dir: &Path, name: &str, folded_roots: &[String]) -> bool {
    if folded_roots.is_empty() {
        return false;
    }
    let folded_dir = folded_path(dir);
    inside_folded_dir(&folded_dir, folded_roots) || ChildSyncRoots::new(dir, &folded_dir, folded_roots).contains(name)
}

/// A path as paths are compared here: one separator, no long path prefix, no trailing separator,
/// letters folded (Windows paths do not tell case apart).
fn folded_path(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\");
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    s.trim_end_matches('\\').to_lowercase()
}

fn folded_paths(roots: &[std::path::PathBuf]) -> Vec<String> {
    roots.iter().map(|r| folded_path(r)).collect()
}

/// Whether the entry `name` in `dir` is itself a registered sync root (the root folder listed
/// inside its parent). The roots are folded once for the whole listing.
#[cfg(test)]
fn child_is_sync_root(dir: &Path, name: &str, folded_roots: &[String]) -> bool {
    ChildSyncRoots::new(dir, &folded_path(dir), folded_roots).contains(name)
}

/// A plain ASCII drive-letter path with `\` separators, below the drive root: `C:\Users\me`,
/// optionally with one trailing `\`. No forward slash, no doubled separator, no second colon,
/// nothing non-ASCII or unprintable.
fn plain_drive_path(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() > 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && b[2] == b'\\'
        && b.iter().all(|&c| (0x20..0x7f).contains(&c) && c != b'/')
        && !b[2..].contains(&b':')
        && !s.contains("\\\\")
}

/// A plain entry name: ASCII, no separator or colon, not `.` or `..`.
fn plain_entry_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && name.bytes().all(|c| (0x20..0x7f).contains(&c) && !matches!(c, b'\\' | b'/' | b':'))
}

/// The sync roots that can stand directly in the folder being listed, worked out once for the
/// whole listing: a root can only be an entry of `dir` when the root's parent is `dir`, and for
/// almost every folder no root's parent is, so its entries skip the check entirely instead of
/// each joining and folding its full path to compare against the roots (issue 4222's check).
/// When a root can stand here, only its name is compared, without allocating. `names` is `None`
/// when the folder or a root is not a plain drive-letter path (a drive root, a network or
/// `\\?\` path, a forward slash, anything non-ASCII): then every entry is checked by its joined,
/// folded path exactly as before, and so is any entry whose name is not plain.
struct ChildSyncRoots<'a> {
    dir: &'a Path,
    folded_roots: &'a [String],
    names: Option<Vec<&'a str>>,
}

impl<'a> ChildSyncRoots<'a> {
    fn new(dir: &'a Path, folded_dir: &str, folded_roots: &'a [String]) -> Self {
        let names = dir.to_str().filter(|d| plain_drive_path(d)).and_then(|_| {
            let mut names = Vec::new();
            for root in folded_roots {
                if !plain_drive_path(root) || root.ends_with('\\') {
                    return None;
                }
                if let Some((parent, name)) = root.rsplit_once('\\') {
                    if parent == folded_dir {
                        names.push(name);
                    }
                }
            }
            Some(names)
        });
        Self { dir, folded_roots, names }
    }

    fn contains(&self, name: &str) -> bool {
        match &self.names {
            Some(names) if plain_entry_name(name) => names.iter().any(|root| root.eq_ignore_ascii_case(name)),
            _ if self.folded_roots.is_empty() => false,
            _ => {
                let child = folded_path(&self.dir.join(name));
                self.folded_roots.iter().any(|root| *root == child)
            }
        }
    }
}

/// [`inside_folded_sync_root`] from the roots' paths, for a single lookup (a listing folds them
/// once with [`folded_paths`]).
#[cfg(test)]
fn inside_sync_root(dir: &Path, roots: &[std::path::PathBuf]) -> bool {
    inside_folded_sync_root(dir, &folded_paths(roots))
}

/// Whether `dir` is a registered sync root or stands inside one. Only then do its items count as
/// synced by where they stand: a plain folder beside a sync root does not (issue 2613) and an old
/// pinned attribute outside one does not either (issue 3437). The roots are already folded: a
/// listing asks this of every entry and does not rewrite the drive's roots for each one.
#[cfg(test)]
fn inside_folded_sync_root(dir: &Path, folded_roots: &[String]) -> bool {
    inside_folded_dir(&folded_path(dir), folded_roots)
}

/// [`inside_folded_sync_root`] from the folder already folded, so a listing folds it once.
fn inside_folded_dir(folded_dir: &str, folded_roots: &[String]) -> bool {
    folded_roots.iter().any(|root| {
        folded_dir == root || folded_dir.strip_prefix(root.as_str()).is_some_and(|rest| rest.starts_with('\\'))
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

    #[test]
    fn find_record_name_conversion_preserves_names_and_metadata() {
        let names = ["Normal.TXT", "x", ".gitignore", "folder.", "Şarkı.mp3", "file-é.pdf", "文件📷.pdf", "cafe\u{0301}.png"];
        for name in names {
            let mut d = WIN32_FIND_DATAW::default();
            let units: Vec<_> = name.encode_utf16().collect();
            d.cFileName[..units.len()].copy_from_slice(&units);
            // Data after the first NUL is not part of the name.
            d.cFileName[units.len() + 1] = 0xd800;
            d.nFileSizeHigh = 1;
            d.nFileSizeLow = 123;
            d.ftCreationTime.dwHighDateTime = 0x01dc9360;
            d.ftLastWriteTime.dwHighDateTime = 0x01dc9361;
            let expected = Entry::new(
                &from_wide(&d.cFileName), EntryKind::File, (1u64 << 32) + 123,
                filetime_to_unix_ms(0x01dc9361u64 << 32), filetime_to_unix_ms(0x01dc9360u64 << 32), 0,
            );
            let entry = to_entry(&d).unwrap();
            assert_eq!(entry.name, expected.name);
            assert_eq!(entry.ext, expected.ext);
            assert_eq!(entry.kind, expected.kind);
            assert_eq!(entry.size, expected.size);
            assert_eq!(entry.modified_ms, expected.modified_ms);
            assert_eq!(entry.created_ms, expected.created_ms);
            assert_eq!(entry.attrs, expected.attrs);
            assert_eq!(entry.label, expected.label);
            assert!(!entry.cloud && !entry.link);
            d.dwFileAttributes = attrs::DIRECTORY | attrs::REPARSE_POINT;
            d.dwReserved0 = 0xa000000c;
            let entry = to_entry(&d).unwrap();
            assert_eq!(entry.name, expected.name);
            assert!(entry.is_dir() && entry.link && !entry.cloud);
            assert!(entry.ext.is_empty());
            assert_eq!(entry.size, 0);
            assert_eq!(entry.attrs, d.dwFileAttributes);
            d.dwReserved0 = 0x9000601a;
            let entry = to_entry(&d).unwrap();
            assert!(entry.is_dir() && !entry.link && entry.cloud);
            assert_eq!(entry.attrs, attrs::DIRECTORY);
        }
        let mut broken = WIN32_FIND_DATAW::default();
        broken.cFileName[..5].copy_from_slice(&[b'x' as u16, 0xd800, b'.' as u16, b't' as u16, b'x' as u16]);
        assert_eq!(to_entry(&broken).unwrap().name.as_ref(), from_wide(&broken.cFileName));
        let mut full = WIN32_FIND_DATAW::default();
        full.cFileName.fill(b'a' as u16);
        assert_eq!(to_entry(&full).unwrap().name.as_ref(), from_wide(&full.cFileName));
        for name in [".", ".."] {
            let mut d = WIN32_FIND_DATAW::default();
            let units: Vec<_> = name.encode_utf16().collect();
            d.cFileName[..units.len()].copy_from_slice(&units);
            assert!(to_entry(&d).is_none());
        }
    }

    /// Issue 7641: an error and then "nothing here" is asked for a third time; an empty folder is asked for twice, without a wait.
    #[test]
    fn a_share_that_says_empty_after_an_error_is_asked_once_more() {
        use super::ask_the_share;
        let run = |answers: Vec<(Result<usize, ListError>, bool)>| {
            let (mut answers, mut waited) = (answers.into_iter(), Vec::new());
            let looks = ask_the_share(&|| false, &mut |ms| waited.push(ms), &mut |_| answers.next().expect("one look too many"));
            assert_eq!(answers.next().is_some(), false, "a look was left out");
            (looks.answer.ok(), looks.first_error.is_some(), looks.count, waited)
        };
        let bad = || (Err(ListError::Os(6)), false);
        assert_eq!(run(vec![(Ok(5), true)]), (Some(5), false, 1, vec![]));
        assert_eq!(run(vec![(Ok(0), false), (Ok(0), false)]), (Some(0), false, 2, vec![]));
        assert_eq!(run(vec![(Ok(0), false), (Ok(3), true)]), (Some(3), false, 2, vec![]));
        assert_eq!(run(vec![bad(), (Ok(7), true)]), (Some(7), true, 2, vec![150]));
        assert_eq!(run(vec![bad(), (Ok(0), false), (Ok(7), true)]), (Some(7), true, 3, vec![150, 500]));
        assert_eq!(run(vec![bad(), bad(), bad()]), (None, true, 3, vec![150, 500]));
        // (entries were handed over before the failure: asking again would show them twice)
        assert_eq!(run(vec![(Err(ListError::Os(64)), true)]), (None, false, 1, vec![]));
        assert_eq!(run(vec![(Err(ListError::AccessDenied), false)]), (None, false, 1, vec![]));
    }

    /// Issue 7641: a passing answer of a share is asked for again, a plain one is not; the code is the failed call's own.
    #[test]
    fn a_share_is_asked_again_only_after_an_answer_that_can_pass() {
        use super::{asks_the_share_again, win32_code};
        for again in [Ok(0), Err(ListError::NotFound), Err(ListError::InvalidName), Err(ListError::Os(6))] {
            assert!(asks_the_share_again(&again), "{again:?}");
        }
        for plain in [Ok(3), Err(ListError::AccessDenied), Err(ListError::NetworkPath), Err(ListError::ServerSilent), Err(ListError::Cancelled)] {
            assert!(!asks_the_share_again(&plain), "{plain:?}");
        }
        for code in [2, 6, 18, 123, 267] {
            assert_eq!(win32_code(&windows::core::Error::from(windows::core::HRESULT::from_win32(code))), code);
        }
    }

    /// Issue 1834: a blank disc's root lists as empty, not as "List error (code 1)"; only a drive's root, since the same code
    /// elsewhere is a real error.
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
        let folded = folded_paths(&roots);
        assert!(inside_folded_sync_root(Path::new(r"c:\users\me\onedrive\Photos"), &folded));
        assert!(!inside_folded_sync_root(Path::new(r"C:\Users\me\OneDrive old"), &folded));
        // the root folder listed inside its parent is recognized as the root itself
        assert!(child_is_sync_root(Path::new(r"C:\Users\me"), "OneDrive", &folded));
        assert!(child_is_sync_root(Path::new(r"C:\Users\me"), "onedrive", &folded));
        assert!(!child_is_sync_root(Path::new(r"C:\Users\me"), "OneDrive old", &folded));
        assert!(!child_is_sync_root(Path::new(r"C:\Users\me"), "OneDrive", &[]));
        // no root stands in an unrelated folder, whatever the entry is called
        assert!(!child_is_sync_root(Path::new(r"C:\Windows\WinSxS"), "OneDrive", &folded));
        // a root directly under a drive root is still found there, and only there
        let at_root = folded_paths(&[std::path::PathBuf::from(r"C:\OneDrive")]);
        assert!(child_is_sync_root(Path::new(r"C:\"), "OneDrive", &at_root));
        assert!(!child_is_sync_root(Path::new(r"C:\"), "Other", &at_root));
        assert!(!child_is_sync_root(Path::new(r"C:\Users\me"), "OneDrive", &at_root));
        // paths that are not plain drive-letter paths keep the joined-path check:
        // non-ASCII (letters still fold the Unicode way), forward slashes, network
        // and long paths
        let accented = folded_paths(&[std::path::PathBuf::from(r"C:\Users\José\OneDrive")]);
        assert!(child_is_sync_root(Path::new(r"C:\Users\José"), "onedrive", &accented));
        assert!(!child_is_sync_root(Path::new(r"C:\Users\José"), "Other", &accented));
        let accented_name = folded_paths(&[std::path::PathBuf::from(r"C:\Users\me\JoséDrive")]);
        assert!(child_is_sync_root(Path::new(r"C:\Users\me"), "JOSÉDRIVE", &accented_name));
        assert!(child_is_sync_root(Path::new("C:/Users/me"), "OneDrive", &folded));
        assert!(child_is_sync_root(Path::new(r"\\?\C:\Users\me"), "OneDrive", &folded));
        let network = folded_paths(&[std::path::PathBuf::from(r"\\server\share\me\OneDrive")]);
        assert!(child_is_sync_root(Path::new(r"\\server\share\me"), "OneDrive", &network));
        assert!(!child_is_sync_root(Path::new(r"\\server\share\me"), "Other", &network));
    }

    /// A changed name is told synced by where it stands, as in a listing: a child of a sync root,
    /// the root itself listed in its parent, and nothing beside or away from a root. With no sync
    /// roots nothing counts.
    #[test]
    fn a_changed_name_counts_as_synced_by_where_it_stands() {
        let folded = folded_paths(&[std::path::PathBuf::from(r"C:\Users\me\OneDrive")]);
        assert!(synced_by_where_it_stands(Path::new(r"C:\Users\me\OneDrive"), "Photos", &folded));
        assert!(synced_by_where_it_stands(Path::new(r"c:\users\me\onedrive\Photos"), "2026.jpg", &folded));
        assert!(synced_by_where_it_stands(Path::new(r"C:\Users\me"), "OneDrive", &folded));
        assert!(synced_by_where_it_stands(Path::new(r"C:\Users\me"), "onedrive", &folded));
        assert!(!synced_by_where_it_stands(Path::new(r"C:\Users\me"), "Documents", &folded));
        assert!(!synced_by_where_it_stands(Path::new(r"C:\Users\me\OneDrive old"), "Photos", &folded));
        assert!(!synced_by_where_it_stands(Path::new(r"C:\Windows"), "OneDrive", &folded));
        assert!(!synced_by_where_it_stands(Path::new(r"C:\Users\me"), "OneDrive", &[]));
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
        assert_eq!(joined_target(dir, r"..\Shared".into()), Path::new(r"C:\Shared"), "the listing takes no dots in a path");
        assert_eq!(joined_target(dir, r".\Shared\..\Other".into()), Path::new(r"C:\ProgramData\Other"));
        assert_eq!(joined_target(dir, r"..\..\..\Shared".into()), Path::new(r"C:\Shared"), "there is nothing above the drive");
        assert_eq!(joined_target(dir, r"\Shared".into()), Path::new(r"C:\Shared"));
        assert_eq!(joined_target(dir, r"..\Studio Inc.".into()).as_os_str(), r"C:\Studio Inc.", "a dot at the end belongs to the name");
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

    /// Issue 7089: the placeholder mode call is found by name while the program runs and is not linked into it. A Windows too old
    /// to have the call must still start. This Windows has it so the lookup finds it and the guard can be made and dropped.
    #[test]
    fn the_placeholder_mode_call_is_found_by_name() {
        assert!(set_placeholder_mode().is_some());
        let _see = SeePlaceholders::new();
    }

    #[test]
    fn missing_dir() {
        let r = list_dir(Path::new(r"C:\definitely\not\here\rf"), 100, &|| false, &mut |_| {});
        assert!(matches!(r, Err(ListError::NotFound)));
    }
}
