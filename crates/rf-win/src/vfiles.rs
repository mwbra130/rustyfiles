//! Files that exist only inside another program's data object ("virtual files"), pasted as real files.
//!
//! WHY (issue 23, LokeYourC3PH, about Input Director, which carries the clipboard from one PC to the other: "if I simply copy a file
//! on Desktop 1, and press CTRL+V (or Paste) on Desktop 2 ... it is automatically being transferred via LAN ... This feature on Input
//! Director seems to so far only work when using Windows Explorer"). A program whose files are not files on THIS disk (a remote
//! desktop session, a tool that carries the clipboard between PCs, a mail program's attachments, an archive opened in Explorer)
//! cannot put paths on the clipboard (`CF_HDROP`), and paths were the only thing rustyfiles pasted. Such a program offers the
//! shell's two formats instead: "FileGroupDescriptorW" (older tools send the same list in ANSI as "FileGroupDescriptor"), a list of
//! names with sizes and times, and "FileContents", the bytes of the
//! i-th of them, usually as a stream that is read while the source fetches. Explorer pastes them; this module does the same.
//!
//! WHAT IS WRITTEN. Each item goes under the folder pasted into, at its relative path ("folder\sub\file.txt" makes the folders).
//! A top-level name that is already there is handled as the user chose ([`Clash`], asked as Explorer asks, issue 673: files copied
//! in a Remote Desktop window pasted as "test (2).txt" where Explorer asks to replace): it gets " (2)" (or the next free number) and
//! everything under it follows, or it is left out, or what is there is replaced. A file replaced is written beside the old one first
//! and put in its place only once it is whole. Otherwise a file is made with "create new", so one that appeared meanwhile is left
//! alone. A name is the SOURCE's word and
//! is not trusted: a drive, a root, ".." or a character a file name cannot have never reach the disk ([`safe_rel`]). A file that
//! was not read to its end (the source failed, the user cancelled) is removed, not left half written. One item that cannot be
//! read does not stop the others: the result says how many failed and why the first did.
//!
//! THREAD. [`paste_clipboard_with`] wants a thread of its own: it starts OLE there, asks for the clipboard's data object and reads. The
//! reads run in the SOURCE program and take as long as its fetching takes.
//!
//! A STRUCTURED STORAGE (`TYMED_ISTORAGE`) is written too: Outlook hands a mail it drags out as one, and Explorer saves it as the
//! `.msg` compound file it is (issue 4580: the drop said "The system cannot find the file specified"). It is copied into a
//! compound file in memory first, which is then written out like any other item.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Context;
use windows::Win32::Foundation::{E_FAIL, HGLOBAL};
use windows::Win32::Globalization::{MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IDataObject, IStream, STATFLAG_NONAME, STATSTG, STGM_CREATE, STGM_READWRITE, STGM_SHARE_EXCLUSIVE, STGMEDIUM, STREAM_SEEK_SET,
    TYMED_HGLOBAL, TYMED_ISTORAGE, TYMED_ISTREAM,
};
use windows::Win32::System::DataExchange::{IsClipboardFormatAvailable, RegisterClipboardFormatW};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{CF_HDROP, DROPEFFECT_COPY, OleGetClipboard, OleInitialize, OleUninitialize, ReleaseStgMedium};
use windows::Win32::UI::Shell::{HDROP, IDataObjectAsyncCapability};
use windows::core::{HRESULT, Interface, w};

// ------------------------------------------------------------------ pure: the list, the names, the plan

/// One item of the source's list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// The relative path as the source names it (backslashes between folders).
    pub name: String,
    pub is_dir: bool,
    /// The size, when the source tells it.
    pub size: Option<u64>,
    /// The last write time (a FILETIME: 100 ns steps since 1601), when the source tells it.
    pub modified: Option<u64>,
}

/// The size of one `FILEDESCRIPTORW`: five 32-bit and 64-bit fields (72 bytes) and a name of `MAX_PATH` UTF-16 units.
const DESCRIPTOR: usize = 592;
/// The size of one `FILEDESCRIPTORA`: the same fields in the same places and a name of `MAX_PATH` ANSI bytes.
const DESCRIPTOR_ANSI: usize = 332;
const FD_ATTRIBUTES: u32 = 0x4;
const FD_WRITESTIME: u32 = 0x20;
const FD_FILESIZE: u32 = 0x40;
const ATTRIBUTE_DIRECTORY: u32 = 0x10;

/// Reads a `FILEGROUPDESCRIPTORW` (a count, then that many descriptors). A count that says more than the bytes hold gives the items
/// that are there; the i-th item of the result is the i-th of the source, which is the index its contents are asked for with.
pub fn parse_group(bytes: &[u8]) -> Vec<Item> {
    parse_group_as(bytes, DESCRIPTOR, |d| {
        let name: Vec<u16> = d[72..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
        String::from_utf16_lossy(&name)
    })
}

/// Reads a `FILEGROUPDESCRIPTORA`, the ANSI form of the same list (issue 5524: a link cable tool offers only this form, so paste and
/// drop found no files at all). The name is in the system code page, as the shell reads it.
pub fn parse_group_ansi(bytes: &[u8]) -> Vec<Item> {
    parse_group_as(bytes, DESCRIPTOR_ANSI, |d| {
        let name = &d[72..];
        let name = &name[..name.iter().position(|b| *b == 0).unwrap_or(name.len())];
        decode_ansi(name)
    })
}

/// A name in the system code page (code page 0 is the ANSI code page of this PC).
fn decode_ansi(raw: &[u8]) -> String {
    if raw.is_ascii() {
        return String::from_utf8_lossy(raw).into_owned();
    }
    // SAFETY: the buffer is sized by the first call and filled by the second
    unsafe {
        let n = MultiByteToWideChar(0, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), raw, None);
        if n <= 0 {
            return String::from_utf8_lossy(raw).into_owned();
        }
        let mut out = vec![0u16; n as usize];
        let n = MultiByteToWideChar(0, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), raw, Some(&mut out));
        if n <= 0 { String::from_utf8_lossy(raw).into_owned() } else { String::from_utf16_lossy(&out[..n as usize]) }
    }
}

fn parse_group_as(bytes: &[u8], descriptor: usize, name: impl Fn(&[u8]) -> String) -> Vec<Item> {
    let Some(count) = bytes.get(..4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize) else { return Vec::new() };
    let mut out = Vec::new();
    for i in 0..count {
        let Some(d) = bytes.get(4 + i * descriptor..4 + (i + 1) * descriptor) else { break };
        let at = |o: usize| u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]]);
        let flags = at(0);
        let attributes = if flags & FD_ATTRIBUTES != 0 { at(36) } else { 0 };
        out.push(Item {
            name: name(d),
            is_dir: attributes & ATTRIBUTE_DIRECTORY != 0,
            size: (flags & FD_FILESIZE != 0).then(|| (u64::from(at(64)) << 32) | u64::from(at(68))),
            modified: (flags & FD_WRITESTIME != 0).then(|| (u64::from(at(60)) << 32) | u64::from(at(56))).filter(|t| *t != 0),
        });
    }
    out
}

/// Names Windows keeps for devices: a file of such a name is the device, whatever its extension.
fn is_device_name(stem: &str) -> bool {
    rf_core::rename::is_device_name(stem)
}

/// An item's name as a path under the folder pasted into: its parts, each a name a file can have. `None` for a name that tries to
/// climb out ("..") and for one that has nothing usable in it.
pub fn safe_rel(name: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in name.split(['\\', '/']) {
        if part.trim() == ".." {
            return None;
        }
        // (a drive's colon and the other characters a name cannot have become "_"; Windows drops dots and spaces at the end itself)
        let clean: String = part.chars().map(|c| if c < ' ' || "<>:\"|?*".contains(c) { '_' } else { c }).collect();
        let clean = clean.trim_end_matches([' ', '.']);
        if clean.is_empty() {
            continue;
        }
        if is_device_name(clean.split('.').next().unwrap_or("")) {
            out.push(format!("_{clean}"));
        } else {
            out.push(clean);
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// What happens to a top-level name of the paste that is already in the folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clash {
    /// It gets the next free number: " (2)".
    KeepBoth,
    /// It is left out, with everything under it.
    Skip,
    /// What is there is replaced (a folder is written into, its files of the same names replaced).
    Replace,
}

/// One item with the place it goes to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Planned {
    /// The item's place in the source's list: the index its contents are asked for with.
    pub index: usize,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub modified: Option<u64>,
    /// A file that is there may be replaced ([`Clash::Replace`]).
    pub replace: bool,
}

fn free_name(name: &str, folder: bool, free: impl Fn(&str) -> bool) -> String {
    if free(name) {
        return name.to_string();
    }
    (2u32..10_000)
        // (a folder's name has no extension to keep: "v1.2" becomes "v1.2 (2)")
        .map(|i| if folder { format!("{name} ({i})") } else { rf_core::organize::plan::numbered_name(name, i) })
        .find(|n| free(n))
        .unwrap_or_else(|| name.to_string())
}

/// Where every item goes under `dest`, and the top-level paths that will be new there. `taken` says whether a path is in use on
/// the disk. A folder of the source keeps what is under it together (one name for all its items); two FILES of the same name in
/// one list (a mail's two attachments) are two files.
pub fn plan(items: &[Item], dest: &Path, taken: &dyn Fn(&Path) -> bool) -> (Vec<Planned>, Vec<PathBuf>) {
    plan_with(items, dest, taken, Clash::KeepBoth)
}

/// [`plan`] with what to do about a top-level name that is there already.
pub fn plan_with(items: &[Item], dest: &Path, taken: &dyn Fn(&Path) -> bool, clash: Clash) -> (Vec<Planned>, Vec<PathBuf>) {
    // the source's top folder (lower case) -> the name it gets (None: left out); and every top-level name given out in this paste
    // (lower case)
    let mut folders: HashMap<String, Option<String>> = HashMap::new();
    let mut used: HashSet<String> = HashSet::new();
    let (mut out, mut tops) = (Vec::new(), Vec::new());
    // (an item that another one is under can only be a folder, whatever its attributes say: issue 5524's list is "PasteFile\x7f" and
    // a file in it)
    let mut reserved = HashSet::new();
    let mut written = HashSet::new();
    // each name is made safe once and kept for the loop below, not worked out again per item
    let rels: Vec<Option<PathBuf>> = items.iter().map(|i| safe_rel(&i.name)).collect();
    let mut parents: HashSet<String> = HashSet::new();
    for rel in rels.iter().flatten() {
        parents.extend(rel.ancestors().skip(1).map(|p| p.to_string_lossy().to_lowercase()));
    }
    for (index, item) in items.iter().enumerate() {
        let Some(rel) = &rels[index] else { continue };
        let mut rel = std::borrow::Cow::Borrowed(rel.as_path());
        let key = rel.to_string_lossy().to_lowercase();
        let is_dir = item.is_dir || parents.contains(&key);
        let nested = rel.iter().nth(1).is_some();
        // Keep both and Skip choose a name for the top folder, but two files inside it can still have the same name.
        // As with Replace (#6724), number just the file and leave the source's own numbered names free.
        let mut replace = clash == Clash::Replace;
        if !is_dir && (replace || nested) && !written.insert(key) {
            // The first copy already decided whether to skip this whole folder.
            if clash == Clash::Skip {
                let top = rel.iter().next().expect("safe_rel returned a name");
                if let Some(None) = folders.get(&top.to_string_lossy().to_lowercase()) {
                    continue;
                }
            }
            if reserved.is_empty() {
                reserved.extend(rels.iter().flatten().map(|p| p.to_string_lossy().to_lowercase()));
            }
            let leaf = rel.file_name().expect("safe_rel returned a name").to_string_lossy();
            let name = free_name(&leaf, false, |name| {
                let candidate = rel.with_file_name(name);
                let key = candidate.to_string_lossy().to_lowercase();
                // Only Replace merges into the original folder. Its files do not take names in a new copy.
                !reserved.contains(&key) && !parents.contains(&key) && (!replace || !taken(&dest.join(candidate)))
            });
            rel.to_mut().set_file_name(name);
            reserved.insert(rel.to_string_lossy().to_lowercase());
            replace = false;
        }
        let mut parts = rel.iter();
        let first = parts.next().expect("safe_rel returned a name").to_string_lossy().into_owned();
        let first_lower = first.to_lowercase();
        let folder = is_dir || nested;
        let known = if folder { folders.get(&first_lower).cloned() } else { None };
        let name = known.unwrap_or_else(|| {
            let there = !used.contains(&first_lower) && taken(&dest.join(&first));
            let name = match clash {
                Clash::Skip if there => None,
                Clash::Replace => Some(first.clone()),
                _ => Some(free_name(&first, folder, |n| !used.contains(&n.to_lowercase()) && !taken(&dest.join(n)))),
            };
            if folder {
                folders.insert(first_lower.clone(), name.clone());
            }
            if let Some(n) = &name
                && used.insert(n.to_lowercase())
            {
                tops.push(dest.join(n));
            }
            name
        });
        let Some(name) = name else { continue };
        let mut path = dest.join(name);
        if nested {
            path.push(parts.as_path());
        }
        out.push(Planned {
            index,
            path,
            is_dir,
            size: item.size,
            modified: item.modified,
            replace,
        });
    }
    (out, tops)
}

/// The top-level names of a paste that are already in `dest` (each once, as the source spells them).
pub fn clashes(items: &[Item], dest: &Path, taken: &dyn Fn(&Path) -> bool) -> Vec<String> {
    let mut seen = HashSet::new();
    items
        .iter()
        .filter_map(|i| safe_rel(&i.name)?.iter().next().map(|p| p.to_string_lossy().into_owned()))
        .filter(|first| seen.insert(first.to_lowercase()) && taken(&dest.join(first)))
        .collect()
}

/// A FILETIME as a time of the standard library; `None` for a time before 1970.
fn system_time(filetime: u64) -> Option<std::time::SystemTime> {
    const TO_1970: u64 = 116_444_736_000_000_000;
    let since = filetime.checked_sub(TO_1970)?;
    Some(std::time::UNIX_EPOCH + std::time::Duration::new(since / 10_000_000, (since % 10_000_000) as u32 * 100))
}

// ------------------------------------------------------------------ reading the data object

/// How far a paste is.
pub struct Progress<'a> {
    /// Bytes written, and the sum of the sizes the source told (0: it told none).
    pub bytes: (u64, u64),
    /// Files finished, and how many there are.
    pub files: (usize, usize),
    /// The file that is being written, when it has just begun.
    pub current: Option<&'a str>,
}

/// What a paste did.
#[derive(Debug, Default)]
pub struct Pasted {
    /// The top-level paths that are new in the folder.
    pub arrived: Vec<PathBuf>,
    /// How many items could not be read from the source, and why the first of them could not.
    pub failed: usize,
    pub first_error: Option<String>,
    pub cancelled: bool,
}

/// Lazily registers a clipboard format once (only caching nonzero format IDs).
fn cached_format(slot: &std::sync::atomic::AtomicU32, name: windows::core::PCWSTR) -> u16 {
    let cached = slot.load(std::sync::atomic::Ordering::Relaxed);
    if cached != 0 {
        return cached as u16;
    }
    let fmt = unsafe { RegisterClipboardFormatW(name) };
    if fmt != 0 {
        slot.store(fmt, std::sync::atomic::Ordering::Relaxed);
    }
    fmt as u16
}

/// The two clipboard formats: the list and the contents.
fn formats() -> (u16, u16) {
    static GROUP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    static CONTENTS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    (cached_format(&GROUP, w!("FileGroupDescriptorW")), cached_format(&CONTENTS, w!("FileContents")))
}

/// The ANSI form of the list (issue 5524).
fn ansi_format() -> u16 {
    static ANSI: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    cached_format(&ANSI, w!("FileGroupDescriptor"))
}

/// Does the clipboard hold virtual files and no ordinary ones? (Files with paths are pasted as files: `clipboard::get_files`.)
pub fn clipboard_has() -> bool {
    let (group, contents) = formats();
    unsafe {
        (IsClipboardFormatAvailable(u32::from(group)).is_ok() || IsClipboardFormatAvailable(u32::from(ansi_format())).is_ok())
            && IsClipboardFormatAvailable(u32::from(contents)).is_ok()
            && IsClipboardFormatAvailable(u32::from(CF_HDROP.0)).is_err()
    }
}

/// The source's list of virtual files: the wide list when it offers one, else the ANSI list (issue 5524).
fn listed_result(data: &IDataObject) -> anyhow::Result<Vec<Item>> {
    let (group, _) = formats();
    match ask(data, group, -1, TYMED_HGLOBAL.0 as u32) {
        Ok(list) => {
            anyhow::ensure!(list.0.tymed == TYMED_HGLOBAL.0 as u32, "the source's list of files came in a form that is not read here");
            // SAFETY: the medium says its union holds a global block
            Ok(parse_group(&unsafe { global_bytes(list.0.u.hGlobal, None) }))
        }
        Err(wide) => {
            let list = ask(data, ansi_format(), -1, TYMED_HGLOBAL.0 as u32).map_err(|_| wide).context("the source's list of files")?;
            anyhow::ensure!(list.0.tymed == TYMED_HGLOBAL.0 as u32, "the source's list of files came in a form that is not read here");
            // SAFETY: the medium says its union holds a global block
            Ok(parse_group_ansi(&unsafe { global_bytes(list.0.u.hGlobal, None) }))
        }
    }
}

/// A medium that is given back when it goes out of scope.
struct Medium(STGMEDIUM);

impl Drop for Medium {
    fn drop(&mut self) {
        unsafe { ReleaseStgMedium(&mut self.0) }
    }
}

fn ask(data: &IDataObject, format: u16, index: i32, tymed: u32) -> windows::core::Result<Medium> {
    let f = FORMATETC { cfFormat: format, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: index, tymed };
    unsafe { data.GetData(&f) }.map(Medium)
}

/// A file the source says has `size` bytes of which not one came is not pasted: it read as a finished, empty file, and took the place
/// of the one it was to replace. (Only that much: some sources give a size that is only about right, an Outlook mail's for one.)
fn nothing_came(size: Option<u64>, came: u64) -> Option<String> {
    size.filter(|&s| s > 0 && came == 0).map(|s| format!("the source gave none of its {s} bytes"))
}

/// The bytes of a global block, at most `limit` of them (a block is as long as it was allocated, which can be more than was put
/// into it).
unsafe fn global_bytes(h: HGLOBAL, limit: Option<u64>) -> Vec<u8> {
    unsafe {
        let len = GlobalSize(h);
        let len = limit.map_or(len, |l| len.min(usize::try_from(l).unwrap_or(usize::MAX)));
        let p = GlobalLock(h) as *const u8;
        if p.is_null() {
            return Vec::new();
        }
        let v = std::slice::from_raw_parts(p, len).to_vec();
        let _ = GlobalUnlock(h);
        v
    }
}

/// Writes a global block into `file` from the locked block itself, in bounded pieces so progress and cancel are
/// heard during a large one: the whole block was copied into a new allocation first. `Ok(false)`: cancelled.
unsafe fn global_write(h: HGLOBAL, limit: Option<u64>, file: &mut std::fs::File, wrote: &mut dyn FnMut(u64), cancel: &AtomicBool) -> anyhow::Result<bool> {
    unsafe {
        let len = GlobalSize(h);
        let len = limit.map_or(len, |l| len.min(usize::try_from(l).unwrap_or(usize::MAX)));
        let p = GlobalLock(h) as *const u8;
        if p.is_null() {
            return Ok(true);
        }
        let bytes = std::slice::from_raw_parts(p, len);
        let mut done = 0usize;
        let mut result = Ok(true);
        while done < len {
            if cancel.load(Ordering::Relaxed) {
                result = Ok(false);
                break;
            }
            let n = (len - done).min(1 << 20);
            match file.write_all(&bytes[done..done + n]) {
                Ok(()) => {
                    wrote(n as u64);
                    done += n;
                }
                Err(e) => {
                    result = Err(e.into());
                    break;
                }
            }
        }
        let _ = GlobalUnlock(h);
        result
    }
}

/// Pours the contents of item `index` into `file`. `Ok(false)`: cancelled part way.
fn pour(data: &IDataObject, contents: u16, p: &Planned, file: &mut std::fs::File, buf: &mut Vec<u8>, wrote: &mut dyn FnMut(u64), cancel: &AtomicBool) -> anyhow::Result<bool> {
    let medium = ask(data, contents, p.index as i32, (TYMED_ISTREAM.0 | TYMED_HGLOBAL.0 | TYMED_ISTORAGE.0) as u32).context("the source did not hand the file over")?;
    if medium.0.tymed == TYMED_ISTREAM.0 as u32 {
        // SAFETY: the medium says its union holds a stream
        let stream: IStream = unsafe { (*medium.0.u.pstm).clone() }.context("the source handed over no stream")?;
        // (some sources hand the stream over at its END, having just written it)
        unsafe {
            let _ = stream.Seek(0, STREAM_SEEK_SET, None);
        }
        // One buffer for the whole drop, filled through its spare capacity: no 1 MiB allocation and zeroing per file,
        // however small the file. Only the bytes the source reports are written.
        if buf.capacity() < (1 << 20) {
            buf.reserve((1 << 20) - buf.len());
        }
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }
            buf.clear();
            let mut got = 0u32;
            // SAFETY: the spare capacity is at least 1 MiB the source may write; the length is set only to the count it reports.
            unsafe { stream.Read(buf.spare_capacity_mut().as_mut_ptr() as *mut c_void, (1 << 20) as u32, Some(&mut got)) }.ok().context("reading from the source")?;
            if got == 0 {
                return Ok(true);
            }
            // SAFETY: the source wrote `got` bytes into the spare capacity (never more than it was offered).
            unsafe { buf.set_len((got as usize).min(1 << 20)) };
            file.write_all(buf)?;
            wrote(u64::from(got));
        }
    }
    if medium.0.tymed == TYMED_HGLOBAL.0 as u32 {
        // SAFETY: the medium says its union holds a global block
        return unsafe { global_write(medium.0.u.hGlobal, p.size, file, wrote, cancel) };
    }
    if medium.0.tymed == TYMED_ISTORAGE.0 as u32 {
        // SAFETY: the medium says its union holds a storage
        let storage = unsafe { (*medium.0.u.pstg).clone() }.context("the source handed over no storage")?;
        let bytes = storage_bytes(&storage)?;
        file.write_all(&bytes)?;
        wrote(bytes.len() as u64);
        return Ok(true);
    }
    anyhow::bail!("the source hands the file over in a form that is not read here (medium {})", medium.0.tymed)
}

/// A structured storage as the bytes of a compound file (an Outlook mail: a `.msg`): copied into a compound file kept in memory.
fn storage_bytes(source: &windows::Win32::System::Com::StructuredStorage::IStorage) -> anyhow::Result<Vec<u8>> {
    use windows::Win32::System::Com::StructuredStorage::{CreateILockBytesOnHGlobal, GetHGlobalFromILockBytes, StgCreateDocfileOnILockBytes};
    // SAFETY: COM calls on interfaces this function holds; the global block is read while the lock bytes that own it are alive
    unsafe {
        let bytes = CreateILockBytesOnHGlobal(None, true).context("a compound file in memory")?;
        let copy = StgCreateDocfileOnILockBytes(&bytes, STGM_CREATE | STGM_READWRITE | STGM_SHARE_EXCLUSIVE, 0).context("a compound file in memory")?;
        source.CopyTo(None, None, &copy).context("copying the source's storage")?;
        copy.Commit(0).context("writing the compound file")?;
        drop(copy);
        let mut stat = STATSTG::default();
        bytes.Stat(&mut stat, STATFLAG_NONAME.0 as u32).context("the compound file's size")?;
        let h = GetHGlobalFromILockBytes(&bytes).context("the compound file's memory")?;
        Ok(global_bytes(h, Some(stat.cbSize)))
    }
}

/// Writes the data object's virtual files under `dest`. See the module docs for what is written and what never is.
pub fn write_all(data: &IDataObject, dest: &Path, progress: &mut dyn FnMut(Progress), cancel: &AtomicBool) -> anyhow::Result<Pasted> {
    write_all_with(data, dest, Clash::KeepBoth, progress, cancel)
}

/// [`write_all`] with what to do about names that are there already.
pub fn write_all_with(data: &IDataObject, dest: &Path, clash: Clash, progress: &mut dyn FnMut(Progress), cancel: &AtomicBool) -> anyhow::Result<Pasted> {
    crate::fileops::refuse_look_alike(dest)?;
    let (_, contents) = formats();
    let items = listed_result(data)?;
    let (planned, arrived) = plan_with(&items, dest, &|p| p.symlink_metadata().is_ok(), clash);
    // (everything left out as the user asked: nothing to do, and nothing went wrong)
    if planned.is_empty() && clash == Clash::Skip {
        return Ok(Pasted::default());
    }
    anyhow::ensure!(!planned.is_empty(), "the source lists no file that can be written");
    let total: u64 = planned.iter().filter(|p| !p.is_dir).filter_map(|p| p.size).sum();
    let files = planned.iter().filter(|p| !p.is_dir).count();
    let mut out = Pasted { arrived, ..Default::default() };
    let mut buf: Vec<u8> = Vec::new();
    let (mut done, mut finished) = (0u64, 0usize);
    let fail = |out: &mut Pasted, p: &Planned, why: String| {
        out.failed += 1;
        out.first_error.get_or_insert_with(|| format!("{}: {why}", p.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
    };
    for p in &planned {
        if cancel.load(Ordering::Relaxed) {
            out.cancelled = true;
            break;
        }
        if p.is_dir {
            if let Err(e) = std::fs::create_dir_all(&p.path) {
                fail(&mut out, p, e.to_string());
            }
            continue;
        }
        let name = p.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        progress(Progress { bytes: (done, total), files: (finished, files), current: Some(&name) });
        // "create new": a file that is there (it appeared since the plan, or the source lists one path twice) is not touched. One to
        // replace: written beside it, put in its place once whole (`target`), so a failed read leaves the old file as it was.
        let replacing = p.replace && p.path.is_file();
        let target = p.path.clone();
        let p = &Planned { path: if replacing { part_path(&p.path) } else { p.path.clone() }, ..p.clone() };
        let made = p.path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::OpenOptions::new().write(true).create_new(true).open(&p.path));
        let mut file = match made {
            Ok(f) => f,
            Err(e) => {
                fail(&mut out, p, e.to_string());
                continue;
            }
        };
        let before = done;
        let poured = pour(data, contents, p, &mut file, &mut buf, &mut |n| {
            done += n;
            progress(Progress { bytes: (done, total), files: (finished, files), current: None });
        }, cancel);
        let poured = match poured {
            Ok(true) => nothing_came(p.size, done - before).map_or(Ok(true), |why| Err(anyhow::anyhow!(why))),
            other => other,
        };
        match poured {
            Ok(true) => {
                if let Some(t) = p.modified.and_then(system_time) {
                    let _ = file.set_modified(t);
                }
                drop(file);
                if replacing && let Err(e) = std::fs::rename(&p.path, &target) {
                    let _ = std::fs::remove_file(&p.path);
                    fail(&mut out, p, e.to_string());
                    continue;
                }
                finished += 1;
            }
            // not read to its end: it is not left half written
            Ok(false) | Err(_) => {
                drop(file);
                let _ = std::fs::remove_file(&p.path);
                done = before;
                match poured {
                    Err(e) => fail(&mut out, p, format!("{e:#}")),
                    _ => {
                        out.cancelled = true;
                        break;
                    }
                }
            }
        }
    }
    progress(Progress { bytes: (done, total), files: (finished, files), current: None });
    // (what never came to be is not reported as having arrived)
    out.arrived.retain(|p| p.symlink_metadata().is_ok());
    Ok(out)
}

/// The file a replacing write goes to first: beside the one it replaces, a name no one else uses.
fn part_path(path: &Path) -> PathBuf {
    crate::wide::replacement_part(path, "", &std::process::id().to_string())
}

/// The top-level names of the clipboard's virtual files that are already in `dest` (what to ask about before a paste). Same thread
/// rules as [`paste_clipboard_with`].
pub fn clipboard_clashes(dest: &Path) -> anyhow::Result<Vec<String>> {
    struct Ole(bool);
    impl Drop for Ole {
        fn drop(&mut self) {
            if self.0 {
                unsafe { OleUninitialize() }
            }
        }
    }
    let _ole = Ole(unsafe { OleInitialize(None) }.is_ok());
    let data = unsafe { OleGetClipboard() }.context("the clipboard's data object")?;
    let items = listed(&data).unwrap_or_default();
    Ok(clashes(&items, dest, &|p| p.symlink_metadata().is_ok()))
}

/// Size of each chunk read from a virtual `IStream` (256 KiB gives responsive progress and keeps channel buffering small).
const STREAM_CHUNK: usize = 256 << 10;
/// Bounded in-flight chunks between the OLE reader thread and the disk writer thread.
const STREAM_QUEUE: usize = 4;
/// How often the writer checks `cancel` while waiting on a blocking COM call (`OleGetClipboard`, `GetData`, or `IStream::Read`).
const CANCEL_POLL: std::time::Duration = std::time::Duration::from_millis(50);

/// Messages sent from the dedicated OLE STA reader thread to the writer thread so cancellation can close and delete
/// a partial destination file even when the source blocks indefinitely inside COM (issue #4795).
enum StreamEvent {
    /// Planned items and top-level paths computed from `FileGroupDescriptorW`.
    Plan { planned: Vec<Planned>, arrived: Vec<PathBuf> },
    /// Create directory `planned[idx]`.
    Dir(usize),
    /// Begin writing file `planned[idx]`.
    StartFile(usize),
    /// Next bytes read from the source for the active file.
    Chunk(Vec<u8>),
    /// Active file reached EOF cleanly.
    EndFile,
    /// Active file failed to read from the source.
    FailFile(String),
    /// Fatal error before or while reading the virtual file list.
    Fatal(String),
    /// All planned items have been processed.
    Done,
}

/// Destination file currently being written by [`paste_from_sta_source`].
struct ActiveFile {
    idx: usize,
    path: PathBuf,
    target: PathBuf,
    replacing: bool,
    modified: Option<u64>,
    before: u64,
    file: std::fs::File,
}

/// Closes the active destination file handle, deletes the incomplete file from disk, and rewinds `done` bytes.
fn abort_active(active: &mut Option<ActiveFile>, done: &mut u64) {
    if let Some(a) = active.take() {
        drop(a.file);
        let _ = std::fs::remove_file(&a.path);
        *done = a.before;
    }
}

/// Returns a `STREAM_CHUNK`-sized buffer from `free_rx` when available, avoiding per-chunk heap allocations on large streams.
fn take_chunk_buf(free_rx: &std::sync::mpsc::Receiver<Vec<u8>>) -> Vec<u8> {
    match free_rx.try_recv() {
        Ok(mut buf) if buf.capacity() == STREAM_CHUNK => {
            buf.resize(STREAM_CHUNK, 0);
            buf
        }
        _ => vec![0u8; STREAM_CHUNK],
    }
}

/// Reads one virtual file item from `data` and streams its bytes to `tx`, stopping early if `stop` is set or `tx` disconnects.
///
/// WHY THE ASYNCHRONOUS OPERATION IS STARTED FIRST (issue 7131: files copied in Sunlogin pasted only after a long wait):
/// Sunlogin offers `IDataObjectAsyncCapability` in asynchronous mode. Until `StartOperation` is called, its first `IStream::Read` on
/// `FileContents` waits 60 seconds and returns `STG_E_REVERTED` (measured: 60,000.8 ms). Calling `StartOperation` first makes the same
/// read return data at once. The retry below made the file arrive, but a minute late. So the operation is started before the first
/// byte is asked for. If a source still fails before its first byte, it is asked once more the second way: the stream is not put back
/// to the start, in case that is what upset it.
fn stream_item(
    data: &IDataObject,
    contents: u16,
    p: &Planned,
    tx: &std::sync::mpsc::SyncSender<StreamEvent>,
    free_rx: &std::sync::mpsc::Receiver<Vec<u8>>,
    stop: &AtomicBool,
) -> anyhow::Result<()> {
    let mut sent = false;
    let first = stream_once(data, contents, p, tx, free_rx, stop, true, &mut sent);
    match first {
        Ok(()) => Ok(()),
        Err(first) if sent || stop.load(Ordering::Acquire) => Err(first),
        Err(first) => {
            let second = stream_once(data, contents, p, tx, free_rx, stop, false, &mut sent);
            let told = match &second {
                Ok(()) => "read the second way".to_string(),
                Err(e) => format!("and the second way: {e:#}"),
            };
            log::warn!("paste from another program: {first:#}; {told}");
            second.map_err(|_| first)
        }
    }
}

/// The asynchronous operation of a paste (see [`stream_item`]): one for all its files, as File Explorer does. A source may let go of
/// its files when it is told that the operation ended, so it must not end after the first of several.
struct AsyncOperation<'a> {
    source: Option<IDataObjectAsyncCapability>,
    stop: &'a AtomicBool,
    failed: bool,
}

impl<'a> AsyncOperation<'a> {
    fn start(data: &IDataObject, stop: &'a AtomicBool) -> Self {
        // SAFETY: COM calls on the clipboard's live data object
        let source = data
            .cast::<IDataObjectAsyncCapability>()
            .ok()
            .filter(|l| unsafe { l.GetAsyncMode().is_ok_and(|on| on.as_bool()) && l.StartOperation(None).is_ok() });
        Self { source, stop, failed: false }
    }
}

impl Drop for AsyncOperation<'_> {
    fn drop(&mut self) {
        if let Some(l) = &self.source {
            let result = HRESULT(if self.failed || self.stop.load(Ordering::Acquire) { E_FAIL.0 } else { 0 });
            // SAFETY: as in `start`; this runs on the thread that started it
            let _ = unsafe { l.EndOperation(result, None, DROPEFFECT_COPY.0) };
        }
    }
}

/// One try of [`stream_item`]. `rewind`: the stream is put to its start first. `sent` is set at the first bytes handed on.
#[allow(clippy::too_many_arguments)]
fn stream_once(
    data: &IDataObject,
    contents: u16,
    p: &Planned,
    tx: &std::sync::mpsc::SyncSender<StreamEvent>,
    free_rx: &std::sync::mpsc::Receiver<Vec<u8>>,
    stop: &AtomicBool,
    rewind: bool,
    sent: &mut bool,
) -> anyhow::Result<()> {
    let medium = ask(data, contents, p.index as i32, (TYMED_ISTREAM.0 | TYMED_HGLOBAL.0 | TYMED_ISTORAGE.0) as u32)
        .context("the source did not hand the file over")?;
    if medium.0.tymed == TYMED_ISTREAM.0 as u32 {
        // SAFETY: the medium says its union holds a stream
        let stream: IStream = unsafe { (*medium.0.u.pstm).clone() }.context("the source handed over no stream")?;
        // (some sources hand the stream over at its END, having just written it)
        if rewind {
            let _ = unsafe { stream.Seek(0, STREAM_SEEK_SET, None) };
        }
        loop {
            if stop.load(Ordering::Acquire) {
                return Ok(());
            }
            let mut buf = take_chunk_buf(free_rx);
            let mut got = 0u32;
            unsafe { stream.Read(buf.as_mut_ptr() as *mut c_void, buf.len() as u32, Some(&mut got)) }
                .ok()
                .context("reading from the source")?;
            if stop.load(Ordering::Acquire) || got == 0 {
                return Ok(());
            }
            buf.truncate(got as usize);
            *sent = true;
            if tx.send(StreamEvent::Chunk(buf)).is_err() {
                return Ok(());
            }
        }
    }
    if medium.0.tymed == TYMED_HGLOBAL.0 as u32 {
        // SAFETY: the medium says its union holds a global block; it is sent in bounded chunks from the
        // locked block, not copied whole into one allocation first
        unsafe {
            let h = medium.0.u.hGlobal;
            let len = GlobalSize(h);
            let len = p.size.map_or(len, |l| len.min(usize::try_from(l).unwrap_or(usize::MAX)));
            let ptr = GlobalLock(h) as *const u8;
            if !ptr.is_null() {
                let bytes = std::slice::from_raw_parts(ptr, len);
                for part in bytes.chunks(STREAM_CHUNK) {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let mut buf = take_chunk_buf(free_rx);
                    buf.clear();
                    buf.extend_from_slice(part);
                    *sent = true;
                    if tx.send(StreamEvent::Chunk(buf)).is_err() {
                        break;
                    }
                }
                let _ = GlobalUnlock(h);
            }
        }
        return Ok(());
    }
    if medium.0.tymed == TYMED_ISTORAGE.0 as u32 {
        // SAFETY: the medium says its union holds a storage
        let storage = unsafe { (*medium.0.u.pstg).clone() }.context("the source handed over no storage")?;
        let bytes = storage_bytes(&storage)?;
        if !bytes.is_empty() && !stop.load(Ordering::Acquire) {
            let _ = tx.send(StreamEvent::Chunk(bytes));
        }
        return Ok(());
    }
    anyhow::bail!("the source hands the file over in a form that is not read here (medium {})", medium.0.tymed)
}

/// Runs on the dedicated STA reader thread to list and stream all items from `data` to `tx`.
fn produce_data_object(
    data: &IDataObject,
    dest: &Path,
    clash: Clash,
    tx: &std::sync::mpsc::SyncSender<StreamEvent>,
    free_rx: &std::sync::mpsc::Receiver<Vec<u8>>,
    stop: &AtomicBool,
) {
    let (_, contents) = formats();
    let items = match listed_result(data) {
        Ok(items) => items,
        Err(e) => {
            let _ = tx.send(StreamEvent::Fatal(format!("{e:#}")));
            return;
        }
    };
    let (planned, arrived) = plan_with(&items, dest, &|p| p.symlink_metadata().is_ok(), clash);
    if planned.is_empty() && clash == Clash::Skip {
        let _ = tx.send(StreamEvent::Plan { planned: Vec::new(), arrived: Vec::new() });
        let _ = tx.send(StreamEvent::Done);
        return;
    }
    if planned.is_empty() {
        let _ = tx.send(StreamEvent::Fatal("the source lists no file that can be written".into()));
        return;
    }
    if tx.send(StreamEvent::Plan { planned: planned.clone(), arrived }).is_err() {
        return;
    }
    let mut operation = AsyncOperation::start(data, stop);
    for (idx, p) in planned.iter().enumerate() {
        if stop.load(Ordering::Acquire) {
            return;
        }
        if p.is_dir {
            if tx.send(StreamEvent::Dir(idx)).is_err() {
                return;
            }
            continue;
        }
        if tx.send(StreamEvent::StartFile(idx)).is_err() {
            return;
        }
        match stream_item(data, contents, p, tx, free_rx, stop) {
            Ok(()) => {
                if stop.load(Ordering::Acquire) || tx.send(StreamEvent::EndFile).is_err() {
                    return;
                }
            }
            Err(e) => {
                operation.failed = true;
                if stop.load(Ordering::Acquire) || tx.send(StreamEvent::FailFile(format!("{e:#}"))).is_err() {
                    return;
                }
            }
        }
    }
    // (ended before the paste is called done)
    drop(operation);
    let _ = tx.send(StreamEvent::Done);
}

/// Receives the next [`StreamEvent`] while polling `cancel` every [`CANCEL_POLL`]. Returns `None` if cancelled.
fn recv_cancellable(rx: &std::sync::mpsc::Receiver<StreamEvent>, cancel: &AtomicBool) -> Option<StreamEvent> {
    loop {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        match rx.recv_timeout(CANCEL_POLL) {
            Ok(ev) => return Some(ev),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Some(StreamEvent::Done),
        }
    }
}

/// Runs `open_data` and all COM/OLE stream reads on a dedicated STA thread while the calling thread owns destination
/// file handles, reports progress, and enforces prompt cancellation even if the COM source hangs mid-`Read` (issue #4795).
fn paste_from_sta_source<F>(
    dest: &Path,
    clash: Clash,
    progress: &mut dyn FnMut(Progress),
    cancel: &AtomicBool,
    open_data: F,
) -> anyhow::Result<Pasted>
where
    F: FnOnce() -> anyhow::Result<IDataObject> + Send + 'static,
{
    crate::fileops::refuse_look_alike(dest)?;
    let (tx, rx) = std::sync::mpsc::sync_channel::<StreamEvent>(STREAM_QUEUE);
    let (free_tx, free_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(STREAM_QUEUE + 1);
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();
    let dest_owned = dest.to_path_buf();
    let handle = std::thread::Builder::new()
        .name("rf-vfiles-paste".into())
        .spawn(move || {
            /// OLE on this STA thread for as long as the data object is used (declared before it, so it goes after it).
            struct Ole(bool);
            impl Drop for Ole {
                fn drop(&mut self) {
                    if self.0 {
                        unsafe { OleUninitialize() }
                    }
                }
            }
            let _ole = Ole(unsafe { OleInitialize(None) }.is_ok());
            match open_data() {
                Ok(data) => produce_data_object(&data, &dest_owned, clash, &tx, &free_rx, &stop_bg),
                Err(e) => {
                    let _ = tx.send(StreamEvent::Fatal(format!("{e:#}")));
                }
            }
        })
        .context("starting the virtual-file paste reader thread")?;

    let (planned, arrived) = match recv_cancellable(&rx, cancel) {
        None => {
            stop.store(true, Ordering::Release);
            drop(rx);
            return Ok(Pasted { cancelled: true, ..Default::default() });
        }
        Some(StreamEvent::Plan { planned, arrived }) => (planned, arrived),
        Some(StreamEvent::Fatal(msg)) => {
            drop(rx);
            let _ = handle.join();
            anyhow::bail!("{msg}");
        }
        Some(_) => {
            drop(rx);
            let _ = handle.join();
            anyhow::bail!("the source ended before listing files");
        }
    };
    if planned.is_empty() && clash == Clash::Skip {
        drop(rx);
        let _ = handle.join();
        return Ok(Pasted::default());
    }

    let total: u64 = planned.iter().filter(|p| !p.is_dir).filter_map(|p| p.size).sum();
    let files = planned.iter().filter(|p| !p.is_dir).count();
    let mut out = Pasted { arrived, ..Default::default() };
    let (mut done, mut finished) = (0u64, 0usize);
    let mut active: Option<ActiveFile> = None;
    let fail = |out: &mut Pasted, p: &Planned, why: String| {
        out.failed += 1;
        out.first_error.get_or_insert_with(|| {
            format!("{}: {why}", p.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
        });
    };

    loop {
        match recv_cancellable(&rx, cancel) {
            None => {
                abort_active(&mut active, &mut done);
                stop.store(true, Ordering::Release);
                out.cancelled = true;
                break;
            }
            Some(StreamEvent::Dir(idx)) => {
                let p = &planned[idx];
                if let Err(e) = std::fs::create_dir_all(&p.path) {
                    fail(&mut out, p, e.to_string());
                }
            }
            Some(StreamEvent::StartFile(idx)) => {
                abort_active(&mut active, &mut done);
                let p = &planned[idx];
                let name = p.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                progress(Progress { bytes: (done, total), files: (finished, files), current: Some(&name) });
                if cancel.load(Ordering::Relaxed) {
                    stop.store(true, Ordering::Release);
                    out.cancelled = true;
                    break;
                }
                let replacing = p.replace && p.path.is_file();
                let target = p.path.clone();
                let write_path = if replacing { part_path(&p.path) } else { p.path.clone() };
                let made = write_path
                    .parent()
                    .map_or(Ok(()), std::fs::create_dir_all)
                    .and_then(|()| std::fs::OpenOptions::new().write(true).create_new(true).open(&write_path));
                match made {
                    Ok(file) => {
                        active = Some(ActiveFile { idx, path: write_path, target, replacing, modified: p.modified, before: done, file });
                    }
                    Err(e) => {
                        fail(&mut out, p, e.to_string());
                    }
                }
            }
            Some(StreamEvent::Chunk(bytes)) => {
                let mut write_failed = false;
                if let Some(a) = active.as_mut() {
                    if let Err(e) = a.file.write_all(&bytes) {
                        let idx = a.idx;
                        abort_active(&mut active, &mut done);
                        fail(&mut out, &planned[idx], e.to_string());
                        write_failed = true;
                    } else {
                        done += bytes.len() as u64;
                        progress(Progress { bytes: (done, total), files: (finished, files), current: None });
                    }
                }
                if bytes.capacity() == STREAM_CHUNK {
                    let _ = free_tx.try_send(bytes);
                }
                if !write_failed && active.is_some() && cancel.load(Ordering::Relaxed) {
                    abort_active(&mut active, &mut done);
                    stop.store(true, Ordering::Release);
                    out.cancelled = true;
                    break;
                }
            }
            Some(StreamEvent::EndFile) => {
                if let Some(a) = active.take() {
                    if let Some(why) = nothing_came(planned[a.idx].size, done - a.before) {
                        drop(a.file);
                        let _ = std::fs::remove_file(&a.path);
                        fail(&mut out, &planned[a.idx], why);
                        continue;
                    }
                    if let Some(t) = a.modified.and_then(system_time) {
                        let _ = a.file.set_modified(t);
                    }
                    drop(a.file);
                    if a.replacing
                        && let Err(e) = std::fs::rename(&a.path, &a.target)
                    {
                        let _ = std::fs::remove_file(&a.path);
                        fail(&mut out, &planned[a.idx], e.to_string());
                        continue;
                    }
                    finished += 1;
                }
            }
            Some(StreamEvent::FailFile(why)) => {
                if let Some(a) = active.take() {
                    drop(a.file);
                    let _ = std::fs::remove_file(&a.path);
                    done = a.before;
                    fail(&mut out, &planned[a.idx], why);
                }
            }
            Some(StreamEvent::Fatal(msg)) => {
                abort_active(&mut active, &mut done);
                drop(rx);
                let _ = handle.join();
                anyhow::bail!("{msg}");
            }
            Some(StreamEvent::Done) | Some(StreamEvent::Plan { .. }) => {
                abort_active(&mut active, &mut done);
                break;
            }
        }
    }

    drop(rx);
    if !out.cancelled {
        // On normal completion the STA reader already finished and released COM. When cancelled we detach it so a
        // stalled remote `IStream::Read` cannot keep the caller or destination file blocked.
        let _ = handle.join();
    }
    progress(Progress { bytes: (done, total), files: (finished, files), current: None });
    // (what never came to be is not reported as having arrived)
    out.arrived.retain(|p| p.symlink_metadata().is_ok());
    Ok(out)
}

/// Pastes the clipboard's virtual files under `dest`; `clash`: what to do about names that are there already. On a thread of the
/// caller's that is an STA or has no COM yet (see the module docs); it blocks while the source fetches.
pub fn paste_clipboard_with(dest: &Path, clash: Clash, progress: &mut dyn FnMut(Progress), cancel: &AtomicBool) -> anyhow::Result<Pasted> {
    paste_from_sta_source(dest, clash, progress, cancel, || {
        unsafe { OleGetClipboard() }.context("the clipboard's data object")
    })
}

// ------------------------------------------------------------------ drops

// WHY (issue 128, a browser's image dragged to a folder; and on Discord: "When I attempt to drag from Outlook attachments into the
// folder, it doesn't work"). Such a drag carries the same two formats as such a paste and no paths, and the window's drop target
// took paths only. The drop target asks [`drag_paths`] instead (registered by the app with the GPUI fork's
// `dnd_hint::set_virtual_reader`): the files are written into a folder of their own under %TEMP%\rustyfiles-drop at the drop, and
// the drop goes on as a drop of those files, so every place that takes files (a folder, a tab, the sidebar, the dock) takes these.
// The source's data object is only valid during the drop, so they are written then, before the drop handlers run.

/// The folder the drag that is over a window now will be written into: named at its first ask, made at its drop.
static DROP_DIR: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// Where dropped virtual files are written, a folder per drop.
pub fn drops_root() -> PathBuf {
    std::env::temp_dir().join("rustyfiles-drop")
}

/// A drop's folder that has been there this long is removed at a later drop (a copy out of it has long finished).
const DROP_KEEP: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

fn sweep_old_drops(root: &Path, keep: std::time::Duration) {
    let Ok(rd) = std::fs::read_dir(root) else { return };
    for e in rd.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > keep);
        if old {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

fn new_drop_dir(root: &Path) -> PathBuf {
    use std::sync::atomic::AtomicU32;
    static N: AtomicU32 = AtomicU32::new(0);
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    root.join(format!("{}-{stamp}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)))
}

/// The source's list of virtual files, when it offers one.
fn listed(data: &IDataObject) -> Option<Vec<Item>> {
    listed_result(data).ok()
}

// WHY (issue 5774: an attachment dragged out of the new Outlook was not taken, File Explorer takes it). Such a drag comes from a
// web view and has its paths in `CF_HDROP` like any other, but the file is downloaded only when asked for: the list is refused
// while the button is held, and after the drop it is still refused until the target says it will take it the asynchronous way
// (`IDataObjectAsyncCapability::StartOperation`). The drop target read it at once both times and got nothing.

/// The source of a drag that makes its files at the drop, when `data` is one.
fn delayed_source(data: &IDataObject) -> Option<IDataObjectAsyncCapability> {
    let later: IDataObjectAsyncCapability = data.cast().ok()?;
    let f = hdrop_format();
    // SAFETY: COM calls on the drag's live data object
    unsafe { (data.QueryGetData(&f).0 == 0 && later.GetAsyncMode().is_ok_and(|a| a.as_bool())).then_some(later) }
}

fn hdrop_format() -> FORMATETC {
    FORMATETC { cfFormat: CF_HDROP.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 }
}

/// The files of such a drag. While it is over a window their names are not known yet: one stand-in path under `root`, so that the
/// drop is taken. At the drop (`fetch`) the source makes the files (this waits for its download) and names them.
fn delayed_paths(data: &IDataObject, later: &IDataObjectAsyncCapability, fetch: bool, root: &Path) -> Option<Vec<PathBuf>> {
    if !fetch {
        return Some(vec![root.join("attachment")]);
    }
    // SAFETY: COM calls on the drag's live data object; the medium says its union holds a global block with a `DROPFILES`
    unsafe {
        if let Err(e) = later.StartOperation(None) {
            log::warn!("a drop of files made at the drop: {e}");
            return None;
        }
        let got = ask(data, CF_HDROP.0, -1, TYMED_HGLOBAL.0 as u32).map(|m| crate::clipboard::file_paths(HDROP(m.0.u.hGlobal.0), u32::MAX));
        // (kept before the source hears that all is well: it may take its files away at that word, issue 590)
        let got = got.map(|paths| keep_under(paths, &std::env::temp_dir(), root));
        let result = got.as_ref().map_or_else(|e| e.code(), |_| windows::core::HRESULT(0));
        let _ = later.EndOperation(result, None, DROPEFFECT_COPY.0);
        got.inspect_err(|e| log::warn!("a drop of files made at the drop: {e}")).ok().filter(|paths| !paths.is_empty())
    }
}

/// The paths of a drag of virtual files under `root`: with `fetch` false the paths its files will have (nothing is written), with
/// `fetch` true the files are written and their real paths given. `None`: the drag lists no virtual file, or none could be written.
pub fn drag_paths_under(data: &IDataObject, fetch: bool, root: &Path) -> Option<Vec<PathBuf>> {
    // (first: a web page's drag also lists a ".url" shortcut to itself as a virtual file, which is not what was dragged)
    if let Some(later) = delayed_source(data) {
        return delayed_paths(data, &later, fetch, root);
    }
    let items = listed(data)?;
    let mut slot = DROP_DIR.lock().unwrap_or_else(|e| e.into_inner());
    if !fetch {
        let dir = slot.get_or_insert_with(|| new_drop_dir(root)).clone();
        let (_, tops) = plan(&items, &dir, &|_| false);
        return (!tops.is_empty()).then_some(tops);
    }
    let dir = slot.take().unwrap_or_else(|| new_drop_dir(root));
    drop(slot);
    sweep_old_drops(root, DROP_KEEP);
    std::fs::create_dir_all(&dir).ok()?;
    let pasted = write_all(data, &dir, &mut |_| {}, &AtomicBool::new(false));
    match pasted {
        Ok(p) => {
            if p.failed > 0 {
                log::warn!("a drop of virtual files: {} could not be read ({})", p.failed, p.first_error.unwrap_or_default());
            }
            if p.arrived.is_empty() {
                let _ = std::fs::remove_dir(&dir);
                return None;
            }
            Some(p.arrived)
        }
        Err(e) => {
            log::warn!("a drop of virtual files: {e:#}");
            let _ = std::fs::remove_dir(&dir);
            None
        }
    }
}

// WHY (issue 590): Nitro PDF drags pages as PDF files it makes in %TEMP% and takes away again once the drag is over (one page
// was kept, two or more were not). The copy of dropped files runs after the drop has returned, and then they were gone: "The system
// cannot find the file specified". At the drop (the GPUI fork's `dnd_hint::set_drop_keeper`, while the source still waits) such
// files get a second name of ours, a hard link in the drops' folder on the same volume: instant whatever their size, no copy of the
// data, and the data stays when the source removes its own name. Only drags from other programs (one of ours may be a move inside
// %TEMP%, which a link would turn into a copy) and only items in the temporary folder (where programs make such files).

/// At most this many files and folders are linked for one dropped folder; a bigger one is dropped as it is.
const KEEP_MAX_ENTRIES: u32 = 20_000;

/// The paths a drop goes on with: an item of another program's in the temporary folder is given a hard-linked copy of its own in the
/// drops' folder, which the source cannot take away. Anything else, and anything that cannot be linked, is left as it was.
pub fn keep_dropped(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    if crate::dnd::our_drag_running() {
        return paths;
    }
    keep_under(paths, &std::env::temp_dir(), &drops_root())
}

fn keep_under(paths: Vec<PathBuf>, temp: &Path, root: &Path) -> Vec<PathBuf> {
    let lower = |p: &Path| p.to_string_lossy().trim_end_matches('\\').to_lowercase();
    let (temp_l, root_l) = (format!("{}\\", lower(temp)), format!("{}\\", lower(root)));
    let inside = |p: &Path| {
        let l = lower(p);
        l.starts_with(&temp_l) && !l.starts_with(&root_l) && l != root_l.trim_end_matches('\\')
    };
    if !paths.iter().any(|p| inside(p)) {
        return paths;
    }
    // Only empty folders: there is no data to keep, and FileZilla and WinSCP drag exactly such a folder. FileZilla's copy hook compares
    // the full path of what is copied with the folder it made, so one of ours was not its own and nothing was downloaded (issue 5064).
    if paths.iter().all(|p| std::fs::read_dir(p).is_ok_and(|mut entries| entries.next().is_none())) {
        return paths;
    }
    let dir = new_drop_dir(root);
    if std::fs::create_dir_all(&dir).is_err() {
        return paths;
    }
    sweep_old_drops(root, DROP_KEEP);
    let kept: Vec<PathBuf> = paths
        .into_iter()
        .enumerate()
        .map(|(n, p)| {
            let Some(name) = p.file_name().filter(|_| inside(&p)) else { return p };
            let mut to = dir.join(name);
            // (two of one name out of two folders: the second has a folder of its own, or its failure took the first away)
            if std::fs::symlink_metadata(&to).is_ok() {
                let own = dir.join(format!("{n}~"));
                if std::fs::create_dir(&own).is_err() {
                    return p;
                }
                to = own.join(name);
            }
            let mut budget = KEEP_MAX_ENTRIES;
            match link_tree(&p, &to, &mut budget) {
                Ok(()) => to,
                Err(e) => {
                    log::info!("drop: {} is dropped as it is ({e})", p.display());
                    let _ = std::fs::remove_dir_all(&to);
                    let _ = std::fs::remove_file(&to);
                    p
                }
            }
        })
        .collect();
    let _ = std::fs::remove_dir(&dir);
    kept
}

/// `to` made as a copy of `from` whose files are hard links to `from`'s (folders are made, their content linked one by one).
fn link_tree(from: &Path, to: &Path, budget: &mut u32) -> std::io::Result<()> {
    *budget = budget.checked_sub(1).ok_or_else(|| std::io::Error::other("too many items"))?;
    let meta = std::fs::symlink_metadata(from)?;
    if meta.file_type().is_symlink() {
        return Err(std::io::Error::other("a link"));
    }
    if meta.is_dir() {
        std::fs::create_dir(to)?;
        for e in std::fs::read_dir(from)? {
            let e = e?;
            link_tree(&e.path(), &to.join(e.file_name()), budget)?;
        }
        Ok(())
    } else {
        std::fs::hard_link(from, to)
    }
}

/// [`drag_paths_under`] the drops' folder, for the GPUI fork's drop target: `data` is the drag's `IDataObject`, borrowed.
pub fn drag_paths(data: *mut c_void, fetch: bool) -> Option<Vec<PathBuf>> {
    // SAFETY: the drop target hands over its data object for the length of the call
    let data = unsafe { IDataObject::from_raw_borrowed(&data) }?;
    drag_paths_under(data, fetch, &drops_root())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue 590: a dropped file in the temporary folder is kept under a name of ours, and stays when the source takes it away.
    #[test]
    fn a_dropped_temp_file_is_kept_when_its_source_removes_it() {
        let base = std::env::temp_dir().join(format!("rf-keep-{}", std::process::id()));
        let (temp, root, elsewhere) = (base.join("temp"), base.join("temp").join("rustyfiles-drop"), base.join("elsewhere"));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(temp.join("pages")).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(temp.join("page 2.pdf"), b"two").unwrap();
        std::fs::write(temp.join("pages").join("page 4.pdf"), b"four").unwrap();
        std::fs::write(elsewhere.join("mine.txt"), b"mine").unwrap();
        let ours = root.join("old").join("x.txt");
        std::fs::create_dir_all(ours.parent().unwrap()).unwrap();
        std::fs::write(&ours, b"x").unwrap();

        let given = vec![temp.join("page 2.pdf"), temp.join("pages"), elsewhere.join("mine.txt"), ours.clone()];
        let kept = keep_under(given.clone(), &temp, &root);
        // the temporary ones have new paths in the drops' folder, the others are as they were
        assert!(kept[0].starts_with(&root) && kept[0].file_name() == given[0].file_name(), "{:?}", kept[0]);
        assert!(kept[1].starts_with(&root) && kept[1].is_dir());
        assert_eq!(kept[2], given[2]);
        assert_eq!(kept[3], ours, "already ours");
        // the source takes its files away: ours are still there, with the same content
        std::fs::remove_file(&given[0]).unwrap();
        std::fs::remove_dir_all(&given[1]).unwrap();
        assert_eq!(std::fs::read(&kept[0]).unwrap(), b"two");
        assert_eq!(std::fs::read(kept[1].join("page 4.pdf")).unwrap(), b"four");
        // two of one name out of two folders: both are kept, each with its own content
        let twins = [temp.join("a").join("same.txt"), temp.join("b").join("same.txt")];
        for (i, t) in twins.iter().enumerate() {
            std::fs::create_dir_all(t.parent().unwrap()).unwrap();
            std::fs::write(t, i.to_string()).unwrap();
        }
        let kept = keep_under(twins.to_vec(), &temp, &root);
        assert!(kept[0] != kept[1] && kept.iter().all(|k| k.starts_with(&root) && k.file_name() == twins[0].file_name()), "{kept:?}");
        assert_eq!((std::fs::read(&kept[0]).unwrap(), std::fs::read(&kept[1]).unwrap()), (b"0".to_vec(), b"1".to_vec()));
        // nothing in the temporary folder: the very same list back, no folder made
        let same = vec![elsewhere.join("mine.txt")];
        assert_eq!(keep_under(same.clone(), &temp, &root), same);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Issue 5064: FileZilla's empty stand-in folder keeps its own path, which its copy hook looks for; beside a file it is kept as before.
    #[test]
    fn an_empty_stand_in_folder_keeps_its_own_path() {
        let base = std::env::temp_dir().join(format!("rf-keep-empty-{}", std::process::id()));
        let (temp, root) = (base.join("temp"), base.join("temp").join("rustyfiles-drop"));
        let _ = std::fs::remove_dir_all(&base);
        let (stand_in, page) = (temp.join("fz3-17"), temp.join("page.pdf"));
        std::fs::create_dir_all(&stand_in).unwrap();
        std::fs::write(&page, b"x").unwrap();
        assert_eq!(keep_under(vec![stand_in.clone()], &temp, &root), [stand_in.clone()]);
        assert!(!root.exists(), "no folder made for it");
        assert!(keep_under(vec![stand_in, page], &temp, &root).iter().all(|p| p.starts_with(&root)));
        let _ = std::fs::remove_dir_all(&base);
    }
    use std::mem::ManuallyDrop;
    use windows::Win32::Foundation::{DV_E_FORMATETC, DV_E_LINDEX, E_NOTIMPL, E_OUTOFMEMORY, OLE_E_ADVISENOTSUPPORTED, S_OK};
    use windows::Win32::System::Com::{IAdviseSink, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, STGMEDIUM_0, STREAM_SEEK_END};
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc};
    use windows::Win32::UI::Shell::{IDataObjectAsyncCapability_Impl, SHCreateMemStream};
    use windows::core::{BOOL, Ref, implement};

    /// (name, size told, a folder, time told)
    type Told<'a> = (&'a str, Option<u64>, bool, Option<u64>);

    /// A `FILEGROUPDESCRIPTORW` as a source would build it.
    fn group(items: &[Told]) -> Vec<u8> {
        let mut out = (items.len() as u32).to_le_bytes().to_vec();
        for (name, size, dir, time) in items {
            let mut d = vec![0u8; DESCRIPTOR];
            let mut flags = 0u32;
            if *dir {
                flags |= FD_ATTRIBUTES;
                d[36..40].copy_from_slice(&ATTRIBUTE_DIRECTORY.to_le_bytes());
            }
            if let Some(s) = size {
                flags |= FD_FILESIZE;
                d[64..68].copy_from_slice(&((*s >> 32) as u32).to_le_bytes());
                d[68..72].copy_from_slice(&(*s as u32).to_le_bytes());
            }
            if let Some(t) = time {
                flags |= FD_WRITESTIME;
                d[56..60].copy_from_slice(&(*t as u32).to_le_bytes());
                d[60..64].copy_from_slice(&((*t >> 32) as u32).to_le_bytes());
            }
            d[0..4].copy_from_slice(&flags.to_le_bytes());
            for (i, u) in name.encode_utf16().take(259).enumerate() {
                d[72 + 2 * i..74 + 2 * i].copy_from_slice(&u.to_le_bytes());
            }
            out.extend(d);
        }
        out
    }

    #[test]
    fn the_sources_list_is_read_item_by_item() {
        let bytes = group(&[("rapor.pdf", Some(5_000_000_000), false, Some(133_000_000_000_000_000)), ("Klasör", None, true, None), (r"Klasör\not.txt", Some(0), false, None), ("adsız", None, false, None)]);
        assert_eq!(bytes.len(), 4 + 4 * DESCRIPTOR);
        let items = parse_group(&bytes);
        assert_eq!(items.len(), 4);
        assert_eq!(items[0], Item { name: "rapor.pdf".into(), is_dir: false, size: Some(5_000_000_000), modified: Some(133_000_000_000_000_000) });
        assert_eq!(items[1], Item { name: "Klasör".into(), is_dir: true, size: None, modified: None });
        assert_eq!(items[2], Item { name: r"Klasör\not.txt".into(), is_dir: false, size: Some(0), modified: None });
        assert_eq!(items[3].size, None, "a size that was not told is not zero");
        // a count that says more than there is: what is there; no bytes, a short block, a count alone: nothing
        let mut lying = bytes.clone();
        lying[0..4].copy_from_slice(&1000u32.to_le_bytes());
        assert_eq!(parse_group(&lying).len(), 4);
        assert_eq!(parse_group(&bytes[..4 + DESCRIPTOR + 10]).len(), 1);
        assert!(parse_group(&[]).is_empty());
        assert!(parse_group(&[1, 0]).is_empty());
        assert!(parse_group(&u32::MAX.to_le_bytes()).is_empty());
    }

    /// A `FILEGROUPDESCRIPTORA` as a source would build it (issue 5524).
    fn group_ansi(items: &[Told]) -> Vec<u8> {
        let mut out = (items.len() as u32).to_le_bytes().to_vec();
        for (name, size, dir, time) in items {
            let mut d = vec![0u8; DESCRIPTOR_ANSI];
            let mut flags = 0u32;
            if *dir {
                flags |= FD_ATTRIBUTES;
                d[36..40].copy_from_slice(&ATTRIBUTE_DIRECTORY.to_le_bytes());
            }
            if let Some(s) = size {
                flags |= FD_FILESIZE;
                d[64..68].copy_from_slice(&((*s >> 32) as u32).to_le_bytes());
                d[68..72].copy_from_slice(&(*s as u32).to_le_bytes());
            }
            if let Some(t) = time {
                flags |= FD_WRITESTIME;
                d[56..60].copy_from_slice(&(*t as u32).to_le_bytes());
                d[60..64].copy_from_slice(&((*t >> 32) as u32).to_le_bytes());
            }
            d[0..4].copy_from_slice(&flags.to_le_bytes());
            d[72..72 + name.len().min(259)].copy_from_slice(&name.as_bytes()[..name.len().min(259)]);
            out.extend(d);
        }
        out
    }

    /// Issue 5524: a tool that offers only the ANSI list still pastes its files.
    #[test]
    fn an_ansi_list_is_read_and_its_files_are_written() {
        let told: [Told; 2] = [("rapor.pdf", Some(5), false, Some(133_000_000_000_000_000)), ("Klasor", None, true, None)];
        let bytes = group_ansi(&told);
        assert_eq!(bytes.len(), 4 + 2 * DESCRIPTOR_ANSI);
        let items = parse_group_ansi(&bytes);
        assert_eq!(items[0], Item { name: "rapor.pdf".into(), is_dir: false, size: Some(5), modified: Some(133_000_000_000_000_000) });
        assert!(items[1].is_dir);
        assert!(parse_group_ansi(&[]).is_empty());

        let dir = scratch("ansi");
        let data: IDataObject = Source { formats: formats(), ansi: true, group: bytes, files: vec![Some(b"hello".to_vec()), None], streams: false, storages: false }.into();
        let got = write_all(&data, &dir, &mut |_| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!((got.failed, got.arrived.len()), (0, 2), "{:?}", got.first_error);
        assert_eq!(std::fs::read(dir.join("rapor.pdf")).unwrap(), b"hello");
        assert!(dir.join("Klasor").is_dir());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What OTi's SmartData offers (issue 5524): a folder, then the file in it, and contents for the second only. The folder is one
    /// even without the attribute: another entry is under it.
    #[test]
    fn a_folder_entry_and_the_file_in_it_are_written() {
        for (n, folder) in [true, false].into_iter().enumerate() {
            let dir = scratch(&format!("oti-{n}"));
            let told: [Told; 2] = [("PasteFile\x7f", None, folder, None), ("PasteFile\x7f\\\x7f", Some(3), false, None)];
            let files = vec![None, Some(b"one".to_vec())];
            let data: IDataObject = Source { formats: formats(), ansi: true, group: group_ansi(&told), files, streams: true, storages: false }.into();
            let got = write_all(&data, &dir, &mut |_| {}, &AtomicBool::new(false)).unwrap();
            assert_eq!(got.failed, 0, "attribute {folder}: {:?}", got.first_error);
            assert_eq!(got.arrived, vec![dir.join("PasteFile\x7f")], "attribute {folder}");
            assert_eq!(std::fs::read(dir.join("PasteFile\x7f").join("\x7f")).unwrap(), b"one");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// Issue 5524: an item that another is under is a folder, at any depth and whatever the case.
    #[test]
    fn an_item_with_others_under_it_is_planned_as_a_folder() {
        let item = |name: &str| Item { name: name.into(), is_dir: false, size: None, modified: None };
        let dest = Path::new(r"D:\hedef");
        let (planned, tops) = plan(&[item("A"), item(r"a\B"), item(r"a\b\c.txt"), item("d")], dest, &|_| false);
        assert_eq!(planned.iter().map(|p| p.is_dir).collect::<Vec<_>>(), [true, true, false, false]);
        assert_eq!(planned[2].path, dest.join(r"A\b\c.txt"), "under the folder's name, not beside it");
        assert_eq!(tops, [dest.join("A"), dest.join("d")]);
    }

    #[test]
    fn a_name_from_the_source_never_leaves_the_folder_and_is_a_name_a_file_can_have() {
        let rel = |s: &str| safe_rel(s).map(|p| p.to_string_lossy().into_owned());
        assert_eq!(rel("a.txt").as_deref(), Some("a.txt"));
        assert_eq!(rel(r"klasör\alt\a.txt").as_deref(), Some(r"klasör\alt\a.txt"));
        assert_eq!(rel("klasör/alt/a.txt").as_deref(), Some(r"klasör\alt\a.txt"));
        // climbing out: not written at all
        assert_eq!(rel(r"..\evil.txt"), None);
        assert_eq!(rel(r"a\..\..\evil.txt"), None);
        assert_eq!(rel(" .. /x"), None);
        // a drive, a root, a share: what is left is under the folder
        assert_eq!(rel(r"C:\Windows\x.dll").as_deref(), Some(r"C_\Windows\x.dll"));
        assert_eq!(rel(r"\\server\share\x").as_deref(), Some(r"server\share\x"));
        assert_eq!(rel(r"\x").as_deref(), Some("x"));
        // characters a name cannot have, an alternate stream, dots and spaces at the end
        assert_eq!(rel("a<b>c|d?e*f\"g.txt").as_deref(), Some("a_b_c_d_e_f_g.txt"));
        assert_eq!(rel("x.txt:gizli").as_deref(), Some("x.txt_gizli"));
        assert_eq!(rel("ad. . ").as_deref(), Some("ad"));
        assert_eq!(rel("a\tb").as_deref(), Some("a_b"));
        // a device's name is no file
        assert_eq!(rel("NUL").as_deref(), Some("_NUL"));
        assert_eq!(rel("con.txt").as_deref(), Some("_con.txt"));
        assert_eq!(rel(r"x\COM1").as_deref(), Some(r"x\_COM1"));
        assert_eq!(rel("COM0").as_deref(), Some("_COM0"));
        assert_eq!(rel("console.txt").as_deref(), Some("console.txt"));
        // nothing usable
        for none in ["", ".", r"\", "...", "  ", r".\."] {
            assert_eq!(rel(none), None, "{none:?}");
        }
    }

    #[test]
    fn nothing_that_is_there_is_written_over_and_a_folder_stays_together() {
        let item = |name: &str, dir: bool| Item { name: name.into(), is_dir: dir, size: None, modified: None };
        let dest = Path::new(r"D:\hedef");
        let on_disk = |p: &Path| [r"D:\hedef\a.txt", r"D:\hedef\a (2).txt", r"D:\hedef\Proje", r"D:\hedef\v1.2"].iter().any(|t| p == Path::new(t));
        let items = [
            item("a.txt", false),
            item("b.txt", false),
            item("Proje", true),
            item(r"Proje\src\main.rs", false),
            item(r"proje\README.md", false),
            item("a.txt", false),
            item(r"..\dışarı.txt", false),
            item(r"v1.2\x", false),
            item("B.TXT", false),
        ];
        let (planned, tops) = plan(&items, dest, &on_disk);
        let at = |i: usize| planned.iter().find(|p| p.index == i).map(|p| p.path.to_string_lossy().into_owned());
        assert_eq!(at(0).as_deref(), Some(r"D:\hedef\a (3).txt"), "two are taken on the disk");
        assert_eq!(at(1).as_deref(), Some(r"D:\hedef\b.txt"));
        assert_eq!(at(2).as_deref(), Some(r"D:\hedef\Proje (2)"), "the folder that is there is not merged into");
        assert_eq!(at(3).as_deref(), Some(r"D:\hedef\Proje (2)\src\main.rs"));
        assert_eq!(at(4).as_deref(), Some(r"D:\hedef\Proje (2)\README.md"), "the same folder, whatever the case");
        assert_eq!(at(5).as_deref(), Some(r"D:\hedef\a (4).txt"), "a second file of the same name in one list is a second file");
        assert_eq!(at(6), None, "the one that tries to climb out is not planned");
        assert_eq!(at(7).as_deref(), Some(r"D:\hedef\v1.2 (2)\x"), "a folder's dot is not an extension");
        assert_eq!(at(8).as_deref(), Some(r"D:\hedef\B (2).TXT"), "taken by this very paste");
        assert!(planned[2].is_dir && !planned[3].is_dir);
        let tops: Vec<String> = tops.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(tops, ["a (3).txt", "b.txt", "Proje (2)", "a (4).txt", "v1.2 (2)", "B (2).TXT"]);
    }

    #[test]
    fn a_filetime_is_a_time() {
        assert_eq!(system_time(116_444_736_000_000_000), Some(std::time::UNIX_EPOCH));
        assert_eq!(system_time(116_444_736_000_000_000 + 15_000_000), Some(std::time::UNIX_EPOCH + std::time::Duration::from_millis(1500)));
        assert_eq!(system_time(5), None, "before 1970: no time is set");
    }

    // ---------------------------------------------------------------- a source of our own (never the clipboard: it is the user's)

    #[implement(IDataObject)]
    struct Source {
        formats: (u16, u16),
        /// Offer the list only in its ANSI form (issue 5524).
        ansi: bool,
        group: Vec<u8>,
        /// The contents by index; `None`: the source fails for that one.
        files: Vec<Option<Vec<u8>>>,
        /// Hand files over as streams (else as global blocks).
        streams: bool,
        /// Hand files over as structured storages holding one stream "body" with the bytes (an Outlook mail).
        storages: bool,
    }

    fn global_medium(bytes: &[u8]) -> windows::core::Result<STGMEDIUM> {
        unsafe {
            // (a block is never shorter than one byte, as a real source's is never exactly as long as the file)
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len() + 16)?;
            let p = GlobalLock(h) as *mut u8;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
            std::ptr::write_bytes(p.add(bytes.len()), 0xEE, 16);
            let _ = GlobalUnlock(h);
            Ok(STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: h }, pUnkForRelease: ManuallyDrop::new(None) })
        }
    }

    #[allow(non_snake_case)]
    impl IDataObject_Impl for Source_Impl {
        fn GetData(&self, f: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
            let f = unsafe { &*f };
            if f.cfFormat == if self.ansi { ansi_format() } else { self.formats.0 } {
                return global_medium(&self.group);
            }
            if f.cfFormat != self.formats.1 {
                return Err(DV_E_FORMATETC.into());
            }
            let bytes = self.files.get(f.lindex as usize).and_then(|b| b.as_ref()).ok_or(windows::core::Error::from(DV_E_LINDEX))?;
            if self.storages && f.tymed & TYMED_ISTORAGE.0 as u32 != 0 {
                use windows::Win32::System::Com::StructuredStorage::{CreateILockBytesOnHGlobal, StgCreateDocfileOnILockBytes};
                let st = unsafe {
                    let lb = CreateILockBytesOnHGlobal(None, true)?;
                    let st = StgCreateDocfileOnILockBytes(&lb, STGM_CREATE | STGM_READWRITE | STGM_SHARE_EXCLUSIVE, 0)?;
                    let body = st.CreateStream(windows::core::w!("body"), STGM_CREATE | STGM_READWRITE | STGM_SHARE_EXCLUSIVE, 0, 0)?;
                    body.Write(bytes.as_ptr() as *const c_void, bytes.len() as u32, None).ok()?;
                    st.Commit(0)?;
                    st
                };
                return Ok(STGMEDIUM { tymed: TYMED_ISTORAGE.0 as u32, u: STGMEDIUM_0 { pstg: ManuallyDrop::new(Some(st)) }, pUnkForRelease: ManuallyDrop::new(None) });
            }
            if self.streams && f.tymed & TYMED_ISTREAM.0 as u32 != 0 {
                let s = unsafe { SHCreateMemStream(Some(bytes)) }.ok_or(windows::core::Error::from(E_OUTOFMEMORY))?;
                // handed over at its END, as some sources do: the reader goes back to the start
                unsafe { s.Seek(0, STREAM_SEEK_END, None)? };
                return Ok(STGMEDIUM { tymed: TYMED_ISTREAM.0 as u32, u: STGMEDIUM_0 { pstm: ManuallyDrop::new(Some(s)) }, pUnkForRelease: ManuallyDrop::new(None) });
            }
            global_medium(bytes)
        }
        fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn QueryGetData(&self, f: *const FORMATETC) -> HRESULT {
            let f = unsafe { &*f };
            if f.cfFormat == if self.ansi { ansi_format() } else { self.formats.0 } || f.cfFormat == self.formats.1 { S_OK } else { DV_E_FORMATETC }
        }
        fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, _: *mut FORMATETC) -> HRESULT {
            E_NOTIMPL
        }
        fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn EnumFormatEtc(&self, _: u32) -> windows::core::Result<IEnumFORMATETC> {
            Err(E_NOTIMPL.into())
        }
        fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> windows::core::Result<u32> {
            Err(OLE_E_ADVISENOTSUPPORTED.into())
        }
        fn DUnadvise(&self, _: u32) -> windows::core::Result<()> {
            Err(OLE_E_ADVISENOTSUPPORTED.into())
        }
        fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
            Err(OLE_E_ADVISENOTSUPPORTED.into())
        }
    }

    fn source(told: &[Told], files: Vec<Option<Vec<u8>>>, streams: bool) -> IDataObject {
        Source { formats: formats(), ansi: false, group: group(told), files, streams, storages: false }.into()
    }

    /// Issue 4580: a mail Outlook drags out comes as a structured storage, and is written as the compound file (`.msg`) it is.
    #[test]
    fn a_sources_storage_becomes_a_compound_file() {
        use windows::Win32::System::Com::StructuredStorage::StgOpenStorage;
        use windows::Win32::System::Com::{STGM_READ, STGM_SHARE_DENY_WRITE};
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let dir = scratch("storage");
        let told: [Told; 1] = [("Teklif - Aralık.msg", None, false, None)];
        let mail = b"Subject: teklif\r\n\r\nmerhaba".repeat(500);
        let data: IDataObject = Source { formats: formats(), ansi: false, group: group(&told), files: vec![Some(mail.clone())], streams: false, storages: true }.into();
        let got = write_all(&data, &dir, &mut |_| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!((got.failed, got.arrived.len()), (0, 1), "{:?}", got.first_error);
        let path = dir.join("Teklif - Aralık.msg");
        let read_back = unsafe {
            let st = StgOpenStorage(&windows::core::HSTRING::from(path.as_os_str()), None, STGM_READ | STGM_SHARE_DENY_WRITE, None, 0).unwrap();
            let body = st.OpenStream(windows::core::w!("body"), None, STGM_READ | STGM_SHARE_EXCLUSIVE, 0).unwrap();
            let mut buf = vec![0u8; mail.len() + 64];
            let mut n = 0u32;
            body.Read(buf.as_mut_ptr() as *mut c_void, buf.len() as u32, Some(&mut n)).ok().unwrap();
            buf.truncate(n as usize);
            buf
        };
        assert_eq!(read_back, mail, "the mail's stream comes back from the written compound file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder of the test's own under the temp folder, emptied first.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rf-vfiles-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn big() -> Vec<u8> {
        // (longer than the reading buffer, so that a stream is read in more than one piece)
        (0..2_500_000u32).map(|i| (i % 251) as u8).collect()
    }

    fn paste_into(dir: &Path, streams: bool) {
        std::fs::write(dir.join("not.txt"), b"eski").unwrap();
        let when = 116_444_736_000_000_000 + 1_700_000_000 * 10_000_000;
        let told: [Told; 6] = [
            ("not.txt", Some(5), false, Some(when)),
            ("Proje", None, true, None),
            (r"Proje\src\büyük.bin", Some(2_500_000), false, None),
            ("boş.txt", Some(0), false, None),
            (r"..\dışarı.txt", Some(3), false, None),
            ("bozuk.dat", Some(9), false, None),
        ];
        let files = vec![Some(b"yeni!".to_vec()), None, Some(big()), Some(Vec::new()), Some(b"xxx".to_vec()), None];
        let data = source(&told, files, streams);
        let mut last = (0u64, 0u64, 0usize, 0usize);
        let mut names = Vec::new();
        let got = write_all(
            &data,
            dir,
            &mut |p| {
                assert!(p.bytes.0 >= last.0, "the bytes written never go back while files arrive");
                last = (p.bytes.0, p.bytes.1, p.files.0, p.files.1);
                names.extend(p.current.map(str::to_string));
            },
            &AtomicBool::new(false),
        )
        .unwrap();
        // the file that was there is as it was; the new one stands beside it, with the time the source told
        assert_eq!(std::fs::read(dir.join("not.txt")).unwrap(), b"eski");
        assert_eq!(std::fs::read(dir.join("not (2).txt")).unwrap(), b"yeni!");
        let modified = std::fs::metadata(dir.join("not (2).txt")).unwrap().modified().unwrap();
        assert_eq!(modified, std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000));
        assert_eq!(std::fs::read(dir.join(r"Proje\src\büyük.bin")).unwrap(), big());
        assert_eq!(std::fs::read(dir.join("boş.txt")).unwrap(), b"", "an empty file is a file (and a block's spare bytes are not its contents)");
        // the one the source failed for is counted and not left behind; the one that climbs is nowhere
        assert_eq!(got.failed, 1);
        assert!(got.first_error.as_deref().is_some_and(|e| e.starts_with("bozuk.dat")), "{:?}", got.first_error);
        assert!(!dir.join("bozuk.dat").exists());
        assert!(!dir.parent().unwrap().join("dışarı.txt").exists());
        assert!(!got.cancelled);
        let arrived: Vec<String> = got.arrived.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(arrived, ["not (2).txt", "Proje", "boş.txt"]);
        // progress: the sizes the source told of what was planned (the failed one's too, not the climber's), three files of four
        assert_eq!(last, (5 + 2_500_000, 5 + 2_500_000 + 9, 3, 4));
        assert_eq!(names, ["not (2).txt", "büyük.bin", "boş.txt", "bozuk.dat"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Issue 673: what the user chose about a name that is there: left out (with what is under it), or replaced (a folder written
    /// into); and the names to ask about.
    #[test]
    fn a_name_that_is_there_is_skipped_or_replaced_as_chosen() {
        let item = |name: &str, dir: bool| Item { name: name.into(), is_dir: dir, size: None, modified: None };
        let dest = Path::new(r"D:\hedef");
        let on_disk = |p: &Path| [r"D:\hedef\test.txt", r"D:\hedef\Proje"].iter().any(|t| p == Path::new(t));
        let items = [item("test.txt", false), item("new.txt", false), item("Proje", true), item(r"Proje\a.rs", false)];
        assert_eq!(clashes(&items, dest, &on_disk), ["test.txt", "Proje"]);
        let paths = |c: Clash| plan_with(&items, dest, &on_disk, c).0.iter().map(|p| p.path.to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(paths(Clash::Skip), [r"D:\hedef\new.txt"]);
        assert_eq!(paths(Clash::Replace), [r"D:\hedef\test.txt", r"D:\hedef\new.txt", r"D:\hedef\Proje", r"D:\hedef\Proje\a.rs"]);
        assert!(plan_with(&items, dest, &on_disk, Clash::Replace).0.iter().all(|p| p.replace));
        let (_, tops) = plan_with(&items, dest, &on_disk, Clash::Replace);
        assert_eq!(tops.len(), 3, "each top once");
    }

    #[test]
    fn pasting_a_folder_keeps_attachments_that_share_a_name_inside_it() {
        let dir = scratch("nested-names");
        std::fs::create_dir_all(dir.join(r"Notes\Inbox")).unwrap();
        std::fs::write(dir.join(r"Notes\Inbox\report (4).txt"), b"old").unwrap();
        let told: [Told; 6] = [
            (r"Notes\Inbox\report.txt", Some(3), false, None),
            (r"notes\inbox\REPORT.TXT", Some(3), false, None),
            (r"Notes\Inbox\report (2).txt", Some(3), false, None),
            (r"Notes\Inbox\report (3).txt\child", Some(3), false, None),
            (r"Notes\Inbox\report.txt", Some(3), false, None),
            (r"Notes\Other\report.txt", Some(3), false, None),
        ];
        let files = [b"one", b"two", b"tri", b"sub", b"end", b"alt"];
        let paste = |dest: &Path, clash| {
            let data = source(&told, files.map(|s| Some(s.to_vec())).into(), true);
            write_all_with(&data, dest, clash, &mut |_| {}, &AtomicBool::new(false)).unwrap()
        };
        let fresh = dir.join("fresh");
        std::fs::create_dir(&fresh).unwrap();
        assert!(paste(&dir, Clash::Skip).arrived.is_empty());
        for (dest, clash, folder) in [(&dir, Clash::KeepBoth, "Notes (2)"), (&fresh, Clash::Skip, "Notes")] {
            let result = paste(dest, clash);
            assert_eq!(result.failed, 0, "{:?}", result.first_error);
            let top = dest.join(folder);
            assert_eq!(result.arrived, [top.clone()]);
            for (name, bytes) in [r"Inbox\report.txt", r"Inbox\REPORT (4).TXT", r"Inbox\report (2).txt", r"Inbox\report (3).txt\child", r"Inbox\report (5).txt", r"Other\report.txt"].into_iter().zip(files) {
                assert_eq!(std::fs::read(top.join(name)).unwrap(), *bytes);
            }
        }
        assert_eq!(std::fs::read(dir.join(r"Notes\Inbox\report (4).txt")).unwrap(), b"old");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn replacing_a_file_keeps_both_attachments_of_that_name() {
        let dir = std::env::temp_dir().join(format!("rf-vfiles-attachments-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("report.txt"), b"old").unwrap();
        std::fs::write(dir.join("REPORT (2).TXT"), b"other").unwrap();
        std::fs::create_dir(dir.join("Notes")).unwrap();
        std::fs::write(dir.join(r"Notes\report.txt"), b"old").unwrap();
        let told: [Told; 6] = [
            ("report.txt", Some(3), false, None),
            ("REPORT.TXT", Some(3), false, None),
            ("report (3).txt", Some(3), false, None),
            (r"report (4).txt\child", Some(3), false, None),
            (r"Notes\report.txt", Some(3), false, None),
            (r"notes\report.txt", Some(3), false, None),
        ];
        let files = [b"one", b"two", b"tri", b"sub", b"abc", b"def"].map(|bytes| Some(bytes.to_vec()));
        let data = source(&told, files.into(), true);
        let got = write_all_with(&data, &dir, Clash::Replace, &mut |_| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(got.failed, 0, "{:?}", got.first_error);
        assert_eq!(got.arrived, ["report.txt", "REPORT (5).TXT", "report (3).txt", "report (4).txt", "Notes"].map(|n| dir.join(n)));
        assert_eq!(std::fs::read(dir.join("report.txt")).unwrap(), b"one");
        assert_eq!(std::fs::read(dir.join("REPORT (2).TXT")).unwrap(), b"other");
        assert_eq!(std::fs::read(dir.join("REPORT (5).TXT")).unwrap(), b"two");
        assert_eq!(std::fs::read(dir.join("report (3).txt")).unwrap(), b"tri");
        assert_eq!(std::fs::read(dir.join(r"report (4).txt\child")).unwrap(), b"sub");
        assert_eq!(std::fs::read(dir.join(r"Notes\report.txt")).unwrap(), b"abc");
        assert_eq!(std::fs::read(dir.join(r"Notes\report (2).txt")).unwrap(), b"def");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_replaced_file_gets_the_new_contents_and_no_part_file_is_left() {
        let dir = scratch("replace");
        std::fs::write(dir.join("test.txt"), b"old").unwrap();
        let told: [Told; 1] = [("test.txt", Some(3), false, None)];
        let data = source(&told, vec![Some(b"new".to_vec())], true);
        let got = write_all_with(&data, &dir, Clash::Replace, &mut |_| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(got.failed, 0, "{:?}", got.first_error);
        assert_eq!(std::fs::read(dir.join("test.txt")).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "nothing beside it");
        // left out: the old one stays, nothing is written
        std::fs::write(dir.join("test.txt"), b"old").unwrap();
        let data = source(&told, vec![Some(b"new".to_vec())], true);
        let got = write_all_with(&data, &dir, Clash::Skip, &mut |_| {}, &AtomicBool::new(false)).unwrap();
        assert!(got.arrived.is_empty());
        assert_eq!(std::fs::read(dir.join("test.txt")).unwrap(), b"old");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replacing_a_long_attachment_keeps_its_full_name() {
        let dir = scratch("long-attachment");
        let name = format!("{}x.txt", "😀".repeat(125));
        let target = dir.join(&name);
        std::fs::write(&target, b"old").unwrap();
        let told: [Told; 1] = [(&name, Some(3), false, None)];
        let empty = source(&told, vec![Some(Vec::new())], true);
        let failed = write_all_with(&empty, &dir, Clash::Replace, &mut |_| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(failed.failed, 1);
        assert_eq!(std::fs::read(&target).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let data = source(&told, vec![Some(b"new".to_vec())], true);
        let got = write_all_with(&data, &dir, Clash::Replace, &mut |_| {}, &AtomicBool::new(false)).unwrap();
        let contents = std::fs::read(&target).unwrap();
        let count = std::fs::read_dir(&dir).unwrap().count();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(got.failed, 0, "{:?}", got.first_error);
        assert_eq!(contents, b"new");
        assert_eq!(count, 1, "no temporary file left");
    }

    #[test]
    fn a_sources_streams_become_files() {
        paste_into(&scratch("streams"), true);
    }

    #[test]
    fn a_sources_global_blocks_become_files() {
        paste_into(&scratch("blocks"), false);
    }

    #[test]
    fn a_cancelled_paste_leaves_no_half_file() {
        let dir = scratch("cancel");
        let told: [Told; 2] = [("bir.bin", Some(2_500_000), false, None), ("iki.bin", Some(2_500_000), false, None)];
        let data = source(&told, vec![Some(big()), Some(big())], true);
        let cancel = AtomicBool::new(false);
        // the user cancels while the first file is arriving
        let got = write_all(&data, &dir, &mut |p| if p.bytes.0 > 0 { cancel.store(true, Ordering::Relaxed) }, &cancel).unwrap();
        assert!(got.cancelled);
        assert_eq!(got.failed, 0);
        assert!(got.arrived.is_empty());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "neither the half file nor the one that never began");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_source_without_a_usable_list_is_an_error_and_writes_nothing() {
        let dir = scratch("empty");
        let told: [Told; 1] = [(r"..\x", Some(1), false, None)];
        assert!(write_all(&source(&told, vec![Some(vec![1])], true), &dir, &mut |_| {}, &AtomicBool::new(false)).is_err());
        assert!(write_all(&source(&[], Vec::new(), true), &dir, &mut |_| {}, &AtomicBool::new(false)).is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_drag_of_virtual_files_names_them_while_over_and_writes_them_at_the_drop() {
        let root = scratch("drag");
        // a drop's folder from long ago is swept at this drop; a recent one stays
        let old = root.join("old");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("x"), b"x").unwrap();
        {
            use std::os::windows::fs::OpenOptionsExt;
            // (a folder opens only with FILE_FLAG_BACKUP_SEMANTICS)
            let f = std::fs::OpenOptions::new().write(true).custom_flags(0x0200_0000).open(&old).unwrap();
            f.set_modified(std::time::SystemTime::now() - DROP_KEEP * 2).unwrap();
        }
        let recent = root.join("recent");
        std::fs::create_dir_all(&recent).unwrap();
        let told: [Told; 3] = [("Teklif.pdf", Some(4), false, None), ("Teklif.pdf", Some(3), false, None), ("resim.png", Some(2), false, None)];
        let data = source(&told, vec![Some(b"%PDF".to_vec()), Some(b"two".to_vec()), Some(b"PN".to_vec())], true);
        let over = drag_paths_under(&data, false, &root).unwrap();
        let names: Vec<_> = over.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        // a mail's two attachments of one name are two files
        assert_eq!(names, ["Teklif.pdf", "Teklif (2).pdf", "resim.png"]);
        assert!(over.iter().all(|p| !p.exists()), "nothing is written while the drag is only over the window");
        // asked again while over (DragEnter, then the drop's own ask): the same folder
        assert_eq!(drag_paths_under(&data, false, &root).unwrap(), over);
        let dropped = drag_paths_under(&data, true, &root).unwrap();
        assert_eq!(dropped, over, "the drop's files are where the drag said they would be");
        assert_eq!(std::fs::read(&dropped[0]).unwrap(), b"%PDF");
        assert_eq!(std::fs::read(&dropped[1]).unwrap(), b"two");
        assert!(!old.exists() && recent.exists());
        // the next drag gets a folder of its own
        let next = drag_paths_under(&data, false, &root).unwrap();
        assert_ne!(next[0].parent(), dropped[0].parent());
        // a drag that lists nothing is not taken
        assert!(drag_paths_under(&source(&[], Vec::new(), true), true, &root).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A drag like a web view's: the paths are refused until the target starts the asynchronous operation.
    #[implement(IDataObject, IDataObjectAsyncCapability)]
    struct DelayedSource {
        paths: Vec<PathBuf>,
        started: std::sync::Arc<AtomicBool>,
    }

    #[allow(non_snake_case)]
    impl IDataObject_Impl for DelayedSource_Impl {
        fn GetData(&self, f: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
            if unsafe { (*f).cfFormat } != CF_HDROP.0 || !self.started.load(Ordering::Relaxed) {
                return Err(DV_E_FORMATETC.into());
            }
            // a DROPFILES: the offset of the names (20), a point, two flags (the second: wide names), the names, two zeros
            let mut bytes = 20u32.to_le_bytes().to_vec();
            bytes.extend([0u8; 12]);
            bytes.extend(1u32.to_le_bytes());
            for path in &self.paths {
                bytes.extend(crate::wide::wide(path).into_iter().flat_map(u16::to_le_bytes));
            }
            bytes.extend([0, 0]);
            global_medium(&bytes)
        }
        fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn QueryGetData(&self, f: *const FORMATETC) -> HRESULT {
            if unsafe { (*f).cfFormat } == CF_HDROP.0 { S_OK } else { DV_E_FORMATETC }
        }
        fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, _: *mut FORMATETC) -> HRESULT {
            E_NOTIMPL
        }
        fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn EnumFormatEtc(&self, _: u32) -> windows::core::Result<IEnumFORMATETC> {
            Err(E_NOTIMPL.into())
        }
        fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> windows::core::Result<u32> {
            Err(OLE_E_ADVISENOTSUPPORTED.into())
        }
        fn DUnadvise(&self, _: u32) -> windows::core::Result<()> {
            Err(OLE_E_ADVISENOTSUPPORTED.into())
        }
        fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
            Err(OLE_E_ADVISENOTSUPPORTED.into())
        }
    }

    #[allow(non_snake_case)]
    impl IDataObjectAsyncCapability_Impl for DelayedSource_Impl {
        fn SetAsyncMode(&self, _: BOOL) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn GetAsyncMode(&self) -> windows::core::Result<BOOL> {
            Ok(true.into())
        }
        fn StartOperation(&self, _: Ref<windows::Win32::System::Com::IBindCtx>) -> windows::core::Result<()> {
            self.started.store(true, Ordering::Relaxed);
            Ok(())
        }
        fn InOperation(&self) -> windows::core::Result<BOOL> {
            Ok(self.started.load(Ordering::Relaxed).into())
        }
        fn EndOperation(&self, _: HRESULT, _: Ref<windows::Win32::System::Com::IBindCtx>, _: u32) -> windows::core::Result<()> {
            self.started.store(false, Ordering::Relaxed);
            Ok(())
        }
    }

    /// Issue 5774: an attachment of the new Outlook is taken while over, and asked for the asynchronous way at the drop.
    #[test]
    fn a_drag_whose_files_are_made_at_the_drop_is_taken_and_asked_for() {
        let started = std::sync::Arc::new(AtomicBool::new(false));
        let data: IDataObject = DelayedSource { paths: vec![r"C:\Temp\chrome_drag1\Teklif.pdf".into()], started: started.clone() }.into();
        let root = PathBuf::from(r"C:\Temp\rustyfiles-drop");
        assert_eq!(drag_paths_under(&data, false, &root), Some(vec![root.join("attachment")]));
        assert!(!started.load(Ordering::Relaxed), "nothing is asked for while the drag is only over the window");
        assert_eq!(drag_paths_under(&data, true, &root), Some(vec![PathBuf::from(r"C:\Temp\chrome_drag1\Teklif.pdf")]));
        assert!(!started.load(Ordering::Relaxed), "the operation is ended");
    }

    #[test]
    fn dropping_files_keeps_distinct_windows_names_distinct() {
        use std::os::windows::ffi::OsStringExt;
        let root = Path::new(r"Z:\example");
        let path = |units: &[u16]| root.join(std::ffi::OsString::from_wide(units)).with_extension("txt");
        let paths = vec![path(&[0xd800]), path(&[0xfffd]), path(&[0xdc00]), path(&[0xd83d, 0xde00])];
        let data: IDataObject = DelayedSource { paths: paths.clone(), started: Default::default() }.into();
        assert_eq!(drag_paths_under(&data, true, root), Some(paths));
    }

    /// An `IStream` that yields `first_chunk` on the first `Read`, then blocks on `gate` until released (simulating a
    /// stalled remote-desktop clipboard provider, issue #4795).
    #[implement(IStream)]
    struct StallingStream {
        first_chunk: Vec<u8>,
        served_first: AtomicBool,
        stalled: std::sync::Arc<AtomicBool>,
        gate: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
        /// A `Seek` ends the stream (issue 7131).
        seek_ends_it: bool,
        ended: AtomicBool,
        /// Whether the data object's asynchronous operation has been started; the stream refuses to read until it has (Sunlogin).
        operation_started: std::sync::Arc<AtomicBool>,
        /// Reads attempted before that operation was started.
        doomed_before_start: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    #[allow(non_snake_case)]
    impl windows::Win32::System::Com::ISequentialStream_Impl for StallingStream_Impl {
        fn Read(&self, pv: *mut c_void, cb: u32, pcbread: *mut u32) -> HRESULT {
            if !self.operation_started.load(Ordering::Acquire) {
                self.doomed_before_start.fetch_add(1, Ordering::Relaxed);
                return windows::Win32::Foundation::STG_E_REVERTED;
            }
            if self.ended.load(Ordering::Acquire) {
                return windows::Win32::Foundation::STG_E_REVERTED;
            }
            if !self.served_first.swap(true, Ordering::AcqRel) {
                let n = self.first_chunk.len().min(cb as usize);
                unsafe {
                    std::ptr::copy_nonoverlapping(self.first_chunk.as_ptr(), pv as *mut u8, n);
                    if !pcbread.is_null() {
                        *pcbread = n as u32;
                    }
                }
                return S_OK;
            }
            self.stalled.store(true, Ordering::Release);
            let (lock, cv) = &*self.gate;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = cv.wait(released).unwrap();
            }
            if !pcbread.is_null() {
                unsafe { *pcbread = 0 };
            }
            S_OK
        }
        fn Write(&self, _: *const c_void, _: u32, _: *mut u32) -> HRESULT {
            E_NOTIMPL
        }
    }

    #[allow(non_snake_case)]
    impl windows::Win32::System::Com::IStream_Impl for StallingStream_Impl {
        fn Seek(&self, _: i64, _: windows::Win32::System::Com::STREAM_SEEK, plibnewposition: *mut u64) -> windows::core::Result<()> {
            self.ended.store(self.seek_ends_it, Ordering::Release);
            if !plibnewposition.is_null() {
                unsafe { *plibnewposition = 0 };
            }
            Ok(())
        }
        fn SetSize(&self, _: u64) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn CopyTo(&self, _: Ref<IStream>, _: u64, _: *mut u64, _: *mut u64) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn Commit(&self, _: &windows::Win32::System::Com::STGC) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn Revert(&self) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn LockRegion(&self, _: u64, _: u64, _: &windows::Win32::System::Com::LOCKTYPE) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn Stat(&self, _: *mut STATSTG, _: &windows::Win32::System::Com::STATFLAG) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn Clone(&self) -> windows::core::Result<IStream> {
            Err(E_NOTIMPL.into())
        }
    }

    /// Data object serving normal files plus one item backed by [`StallingStream`].
    #[implement(IDataObject, IDataObjectAsyncCapability)]
    struct StallingSource {
        formats: (u16, u16),
        group: Vec<u8>,
        ready_files: Vec<Option<Vec<u8>>>,
        stall_index: usize,
        stall_chunk: Vec<u8>,
        stalled: std::sync::Arc<AtomicBool>,
        gate: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
        seek_ends_it: bool,
        operation_started: std::sync::Arc<AtomicBool>,
        doomed_before_start: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    #[allow(non_snake_case)]
    impl IDataObjectAsyncCapability_Impl for StallingSource_Impl {
        fn SetAsyncMode(&self, _: BOOL) -> windows::core::Result<()> {
            Ok(())
        }
        fn GetAsyncMode(&self) -> windows::core::Result<BOOL> {
            Ok(true.into())
        }
        fn StartOperation(&self, _: Ref<windows::Win32::System::Com::IBindCtx>) -> windows::core::Result<()> {
            self.operation_started.store(true, Ordering::Release);
            Ok(())
        }
        fn InOperation(&self) -> windows::core::Result<BOOL> {
            Ok(self.operation_started.load(Ordering::Acquire).into())
        }
        fn EndOperation(&self, _: HRESULT, _: Ref<windows::Win32::System::Com::IBindCtx>, _: u32) -> windows::core::Result<()> {
            self.operation_started.store(false, Ordering::Release);
            Ok(())
        }
    }

    #[allow(non_snake_case)]
    impl IDataObject_Impl for StallingSource_Impl {
        fn GetData(&self, f: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
            let f = unsafe { &*f };
            if f.cfFormat == self.formats.0 {
                return global_medium(&self.group);
            }
            if f.cfFormat != self.formats.1 {
                return Err(DV_E_FORMATETC.into());
            }
            let idx = f.lindex as usize;
            if idx == self.stall_index {
                let s: IStream = StallingStream {
                    first_chunk: self.stall_chunk.clone(),
                    served_first: AtomicBool::new(false),
                    stalled: self.stalled.clone(),
                    gate: self.gate.clone(),
                    seek_ends_it: self.seek_ends_it,
                    ended: AtomicBool::new(false),
                    operation_started: self.operation_started.clone(),
                    doomed_before_start: self.doomed_before_start.clone(),
                }
                .into();
                return Ok(STGMEDIUM {
                    tymed: TYMED_ISTREAM.0 as u32,
                    u: STGMEDIUM_0 { pstm: ManuallyDrop::new(Some(s)) },
                    pUnkForRelease: ManuallyDrop::new(None),
                });
            }
            let bytes = self.ready_files.get(idx).and_then(|b| b.as_ref()).ok_or(windows::core::Error::from(DV_E_LINDEX))?;
            let s = unsafe { SHCreateMemStream(Some(bytes)) }.ok_or(windows::core::Error::from(E_OUTOFMEMORY))?;
            Ok(STGMEDIUM {
                tymed: TYMED_ISTREAM.0 as u32,
                u: STGMEDIUM_0 { pstm: ManuallyDrop::new(Some(s)) },
                pUnkForRelease: ManuallyDrop::new(None),
            })
        }
        fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn QueryGetData(&self, f: *const FORMATETC) -> HRESULT {
            let f = unsafe { &*f };
            if f.cfFormat == self.formats.0 || f.cfFormat == self.formats.1 { S_OK } else { DV_E_FORMATETC }
        }
        fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, _: *mut FORMATETC) -> HRESULT {
            E_NOTIMPL
        }
        fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn EnumFormatEtc(&self, _: u32) -> windows::core::Result<IEnumFORMATETC> {
            Err(E_NOTIMPL.into())
        }
        fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> windows::core::Result<u32> {
            Err(OLE_E_ADVISENOTSUPPORTED.into())
        }
        fn DUnadvise(&self, _: u32) -> windows::core::Result<()> {
            Err(OLE_E_ADVISENOTSUPPORTED.into())
        }
        fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
            Err(OLE_E_ADVISENOTSUPPORTED.into())
        }
    }

    /// Issue 7131: a source whose stream ends when it is put back to its start still pastes, by the second way.
    #[test]
    fn a_source_that_fails_before_its_first_byte_is_asked_a_second_way() {
        let dir = scratch("second-way");
        let got = paste_from_sta_source(&dir, Clash::KeepBoth, &mut |_| {}, &AtomicBool::new(false), move || {
            let told: [Told; 2] = [("remote.txt", Some(5), false, None), ("plain.txt", Some(5), false, None)];
            let src: IDataObject = StallingSource {
                formats: formats(),
                group: group(&told),
                ready_files: vec![None, Some(b"plain".to_vec())],
                stall_index: 0,
                stall_chunk: b"hello".to_vec(),
                stalled: Default::default(),
                gate: std::sync::Arc::new((std::sync::Mutex::new(true), std::sync::Condvar::new())),
                seek_ends_it: true,
                operation_started: Default::default(),
                doomed_before_start: Default::default(),
            }
            .into();
            Ok(src)
        })
        .unwrap();
        assert_eq!((got.failed, got.first_error), (0, None));
        assert_eq!(std::fs::read(dir.join("remote.txt")).unwrap(), b"hello");
        assert_eq!(std::fs::read(dir.join("plain.txt")).unwrap(), b"plain");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Sunlogin (issue 7131) holds its first read for a minute and fails unless the asynchronous operation has been started.
    /// It must be started before the first read: a retry afterwards still leaves the paste a minute late.
    #[test]
    fn a_source_that_waits_for_the_operation_is_not_read_before_it_starts() {
        let dir = scratch("async-first");
        let started: std::sync::Arc<AtomicBool> = Default::default();
        let doomed: std::sync::Arc<std::sync::atomic::AtomicUsize> = Default::default();
        let (source_started, source_doomed) = (started.clone(), doomed.clone());
        let got = paste_from_sta_source(&dir, Clash::KeepBoth, &mut |_| {}, &AtomicBool::new(false), move || {
            // (the second file: the operation must not have ended after the first)
            let told: [Told; 2] = [("first.pdf", Some(3), false, None), ("remote.pdf", Some(5), false, None)];
            let src: IDataObject = StallingSource {
                formats: formats(),
                group: group(&told),
                ready_files: vec![Some(b"one".to_vec()), None],
                stall_index: 1,
                stall_chunk: b"hello".to_vec(),
                stalled: Default::default(),
                gate: std::sync::Arc::new((std::sync::Mutex::new(true), std::sync::Condvar::new())),
                seek_ends_it: false,
                operation_started: source_started,
                doomed_before_start: source_doomed,
            }
            .into();
            Ok(src)
        })
        .unwrap();
        assert_eq!((got.failed, got.first_error), (0, None));
        assert_eq!(std::fs::read(dir.join("remote.pdf")).unwrap(), b"hello");
        assert_eq!(doomed.load(Ordering::Relaxed), 0, "a read was tried before the asynchronous operation was started");
        assert!(!started.load(Ordering::Acquire), "the asynchronous operation was not ended");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Issue #4795: cancelling a virtual clipboard paste while `IStream::Read` is permanently blocked must return
    /// promptly, close the destination file handle, delete the partial file, and keep already-finished files intact.
    #[test]
    fn a_stalled_stream_read_still_cancels_and_releases_the_partial_file() {
        let dir = scratch("stalled-cancel");
        let stalled = std::sync::Arc::new(AtomicBool::new(false));
        let gate = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        // (cancelled only once the first file is done: on a busy PC the stall came before it was written)
        let first_done = std::sync::Arc::new(AtomicBool::new(false));
        let first_wait = first_done.clone();
        let stalled_wait = stalled.clone();
        let cancel_trigger = cancel.clone();
        let canceller = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !(stalled_wait.load(Ordering::Acquire) && first_wait.load(Ordering::Acquire)) && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(stalled_wait.load(Ordering::Acquire), "mock stream never entered its stalled Read");
            cancel_trigger.store(true, Ordering::Relaxed);
        });

        let stalled_src = stalled.clone();
        let gate_src = gate.clone();
        let started = std::time::Instant::now();
        let got = paste_from_sta_source(&dir, Clash::KeepBoth, &mut |p| first_done.store(p.files.0 >= 1, Ordering::Release), &cancel, move || {
            let told: [Told; 2] = [("done.txt", Some(8), false, None), ("stalled.pptx", Some(200_000), false, None)];
            let src: IDataObject = StallingSource {
                formats: formats(),
                group: group(&told),
                ready_files: vec![Some(b"finished".to_vec()), None],
                stall_index: 1,
                stall_chunk: vec![0x5Au8; 16 * 1024],
                stalled: stalled_src,
                gate: gate_src,
                seek_ends_it: false,
                operation_started: Default::default(),
                doomed_before_start: Default::default(),
            }
            .into();
            Ok(src)
        })
        .unwrap();
        let elapsed = started.elapsed();
        canceller.join().unwrap();

        assert!(got.cancelled, "stalled paste should report cancelled");
        assert_eq!(got.failed, 0, "{:?}", got.first_error);
        assert!(elapsed < std::time::Duration::from_secs(3), "cancel took too long: {elapsed:?}");
        assert_eq!(got.arrived, vec![dir.join("done.txt")]);
        assert_eq!(std::fs::read(dir.join("done.txt")).unwrap(), b"finished");
        assert!(!dir.join("stalled.pptx").exists(), "partial destination file must be removed on cancel");
        // Verify no open handle keeps the path locked on Windows.
        std::fs::write(dir.join("stalled.pptx"), b"unlocked").unwrap();
        assert_eq!(std::fs::read(dir.join("stalled.pptx")).unwrap(), b"unlocked");

        // Release the blocked mock stream so the abandoned STA thread exits cleanly.
        {
            let (lock, cv) = &*gate;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Issue #4795 with `Clash::Replace`: cancelling while replacing an existing file stalls must leave the original
    /// file intact and delete the temporary `.rfpart` file with no leftover lock.
    #[test]
    fn a_stalled_replace_cancel_keeps_the_original_file_and_removes_the_part_file() {
        let dir = scratch("stalled-replace");
        let target = dir.join("deck.pptx");
        std::fs::write(&target, b"original-deck").unwrap();

        let stalled = std::sync::Arc::new(AtomicBool::new(false));
        let gate = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let stalled_wait = stalled.clone();
        let cancel_trigger = cancel.clone();
        let canceller = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !stalled_wait.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(stalled_wait.load(Ordering::Acquire));
            cancel_trigger.store(true, Ordering::Relaxed);
        });

        let stalled_src = stalled.clone();
        let gate_src = gate.clone();
        let got = paste_from_sta_source(&dir, Clash::Replace, &mut |_| {}, &cancel, move || {
            let told: [Told; 1] = [("deck.pptx", Some(100_000), false, None)];
            let src: IDataObject = StallingSource {
                formats: formats(),
                group: group(&told),
                ready_files: vec![None],
                stall_index: 0,
                stall_chunk: vec![0xAAu8; 8 * 1024],
                stalled: stalled_src,
                gate: gate_src,
                seek_ends_it: false,
                operation_started: Default::default(),
                doomed_before_start: Default::default(),
            }
            .into();
            Ok(src)
        })
        .unwrap();
        canceller.join().unwrap();

        assert!(got.cancelled);
        assert_eq!(got.failed, 0);
        assert_eq!(std::fs::read(&target).unwrap(), b"original-deck");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no .rfpart file may remain");

        {
            let (lock, cv) = &*gate;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
