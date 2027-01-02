//! Explorer-compatible file clipboard, with native shell data for multi-file copy.

use std::mem::ManuallyDrop;
use std::path::PathBuf;

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, POINT};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable,
    OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{CF_HDROP, OleFlushClipboard, OleSetClipboard, ReleaseStgMedium};
use windows::Win32::UI::Shell::{DROPFILES, DragQueryFileW, HDROP};
use windows::core::{HRESULT, Interface, w};

use crate::fileops::Transfer;
use crate::wide::wide;

const DROPEFFECT_COPY: u32 = 1;
const DROPEFFECT_MOVE: u32 = 2;
const DROPEFFECT_LINK: u32 = 4;

thread_local! {
    static SHELL_COPY: std::cell::RefCell<Option<IDataObject>> = const { std::cell::RefCell::new(None) };
}

pub(crate) struct Guard;
impl Drop for Guard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

pub(crate) fn open(owner: HWND) -> anyhow::Result<Guard> {
    // The clipboard can be briefly locked by another app; retry a few times.
    for _ in 0..10 {
        if unsafe { OpenClipboard(Some(owner)) }.is_ok() {
            return Ok(Guard);
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    anyhow::bail!(crate::tr::tr("pano açılamadı"))
}

pub(crate) unsafe fn alloc(bytes: &[u8]) -> anyhow::Result<HGLOBAL> {
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
        let p = GlobalLock(h) as *mut u8;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(h);
        Ok(h)
    }
}

/// Empties the clipboard (so a paste can't pick up what was there before).
pub fn clear(owner: HWND) -> anyhow::Result<()> {
    clear_with_sequence(owner).map(|_| ())
}

/// A private copy needs the sequence before another application can write.
pub fn clear_with_sequence(owner: HWND) -> anyhow::Result<u32> {
    let _g = open(owner)?;
    unsafe { EmptyClipboard()? };
    Ok(sequence())
}

/// Changes every time the clipboard's content changes.
pub fn sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// Before the content, so that no failure leaves the content there without it. The clipboard is open and empty.
unsafe fn put_exclude(exclude: Option<u32>) -> anyhow::Result<()> {
    if let Some(fmt) = exclude {
        unsafe { SetClipboardData(fmt, Some(HANDLE(alloc(&0u32.to_le_bytes())?.0)))? };
    }
    Ok(())
}

/// Puts files on the clipboard for copy or cut. Call on a shell STA with a real owner window.
pub fn set_files(owner: HWND, paths: &[PathBuf], kind: Transfer) -> anyhow::Result<()> {
    // CorelDRAW can paste the whole selection from the shell data object. FileNameW only names
    // one item, so retain the raw file list as a fallback if the shell can't publish the selection.
    if kind == Transfer::Copy && paths.len() > 1 && crate::sta::is_clipboard_owner(owner) && copy_shell_selection(paths).is_ok() {
        return Ok(());
    }
    write_files(owner, paths, kind, None)
}

/// The file list itself. `exclude`: the format that keeps other histories from recording it, put there in the same opening as the
/// list, because a program that watches the clipboard may read it as soon as it is closed.
pub(crate) fn write_files(owner: HWND, paths: &[PathBuf], kind: Transfer, exclude: Option<u32>) -> anyhow::Result<()> {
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
        for c in wide(p) {
            bytes.extend_from_slice(&c.to_le_bytes());
        }
    }
    bytes.extend_from_slice(&[0, 0]);
    let effect = match kind {
        // (as Explorer's own copy: copy, and a shortcut is allowed, which is what "Paste shortcut" asks for)
        Transfer::Copy => DROPEFFECT_COPY | DROPEFFECT_LINK,
        Transfer::Move => DROPEFFECT_MOVE,
    };
    let _g = open(owner)?;
    unsafe {
        EmptyClipboard()?;
        put_exclude(exclude)?;
        let h = alloc(&bytes)?;
        SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(h.0)))?;
        let fmt = RegisterClipboardFormatW(w!("Preferred DropEffect"));
        let h2 = alloc(&effect.to_le_bytes())?;
        SetClipboardData(fmt, Some(HANDLE(h2.0)))?;
        // CorelDRAW needs the shell's single-file Unicode name to enable Paste.
        if kind == Transfer::Copy && paths.len() == 1 {
            let fmt = RegisterClipboardFormatW(w!("FileNameW"));
            // Reuse the UTF-16 path, omitting the header and the file list's extra NUL.
            let filename = &bytes[std::mem::size_of::<DROPFILES>()..bytes.len() - 2];
            if fmt != 0 && let Ok(name) = alloc(filename)
                && SetClipboardData(fmt, Some(HANDLE(name.0))).is_err()
            {
                let _ = GlobalFree(Some(name));
            }
        }
        // Without the item list Explorer's menus only offer a plain Paste: no "Paste shortcut" on the desktop or in a folder.
        // (best effort: a clipboard without it still pastes files)
        if let Some(cida) = shell_id_list(paths) {
            let fmt = RegisterClipboardFormatW(w!("Shell IDList Array"));
            if let Ok(h3) = alloc(&cida) {
                let _ = SetClipboardData(fmt, Some(HANDLE(h3.0)));
            }
        }
    }
    Ok(())
}

fn copy_shell_selection(paths: &[PathBuf]) -> anyhow::Result<()> {
    let data = crate::dnd::data_object(paths)?;
    let drop_format = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    unsafe {
        data.QueryGetData(&drop_format).ok()?;
        let effect_format = RegisterClipboardFormatW(w!("Preferred DropEffect"));
        anyhow::ensure!(effect_format != 0, "could not register Preferred DropEffect");
        let format = FORMATETC { cfFormat: effect_format as u16, ..drop_format };
        let mut medium = STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: alloc(&(DROPEFFECT_COPY | DROPEFFECT_LINK).to_le_bytes())? },
            pUnkForRelease: ManuallyDrop::new(None),
        };
        if let Err(error) = data.SetData(&format, &medium, true) {
            ReleaseStgMedium(&mut medium);
            return Err(error.into());
        }
        OleSetClipboard(&data)?;
    }
    // Render the selection while the clipboard STA is still pumping messages. The exit
    // path can retry if another app has temporarily opened the clipboard.
    let pending = !flush_shell_copy(&data);
    SHELL_COPY.with(|copy| copy.replace(pending.then_some(data)));
    Ok(())
}

fn flush_shell_copy(data: &IDataObject) -> bool {
    use windows::Win32::Foundation::{CLIPBRD_E_CANT_OPEN, S_OK};
    // The windows crate converts S_FALSE into Ok(()); only S_OK means it is ours.
    windows::core::link!("ole32.dll" "system" fn OleIsCurrentClipboard(data: *mut std::ffi::c_void) -> HRESULT);
    for _ in 0..10 {
        // SAFETY: The object is still alive on the STA that published it.
        if unsafe { OleIsCurrentClipboard(data.as_raw()) } != S_OK {
            return false;
        }
        match unsafe { OleFlushClipboard() } {
            Ok(()) => return true,
            Err(error) if error.code() == CLIPBRD_E_CANT_OPEN => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(_) => return false,
        }
    }
    false
}

/// Keep the native file selection pasteable after the source process exits (PR #5239).
pub fn flush_on_exit() {
    let (done, wait) = std::sync::mpsc::channel();
    crate::sta::run_clipboard_if_started(move |_| {
        if let Some(data) = SHELL_COPY.with(|copy| copy.take()) {
            flush_shell_copy(&data);
        }
        let _ = done.send(());
    });
    // A stalled shell handler must not keep the process alive indefinitely.
    let _ = wait.recv_timeout(std::time::Duration::from_secs(2));
}

/// The "Shell IDList Array" (CIDA) of `paths`: the folder they share as an absolute item id list, then each item's own id.
/// `None` when they do not share a folder or one of them cannot be named to the shell.
fn shell_id_list(paths: &[PathBuf]) -> Option<Vec<u8>> {
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{ILClone, ILFindLastID, ILFree, ILGetSize, ILRemoveLastID, SHParseDisplayName};
    use windows::core::PCWSTR;

    let parent = paths.first()?.parent()?.to_path_buf();
    if paths.iter().any(|p| p.parent() != Some(parent.as_path())) {
        return None;
    }
    unsafe fn bytes_of(pidl: *const ITEMIDLIST) -> Vec<u8> {
        unsafe { std::slice::from_raw_parts(pidl as *const u8, ILGetSize(Some(pidl)) as usize).to_vec() }
    }
    unsafe {
        let mut folder: *mut ITEMIDLIST = std::ptr::null_mut();
        let first = crate::wide::shell_name(&paths[0]);
        SHParseDisplayName(PCWSTR(first.as_ptr()), None, &mut folder, 0, None).ok()?;
        if folder.is_null() {
            return None;
        }
        let mut parts: Vec<Vec<u8>> = Vec::new();
        // the parent: the first item's list without its last id
        let up = ILClone(folder);
        let mut ok = !up.is_null();
        if ok {
            let _ = ILRemoveLastID(Some(up));
            parts.push(bytes_of(up));
            ILFree(Some(up));
        }
        ILFree(Some(folder));
        if !ok {
            return None;
        }
        for p in paths {
            let w = crate::wide::shell_name(p);
            let mut item: *mut ITEMIDLIST = std::ptr::null_mut();
            if SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut item, 0, None).is_err() || item.is_null() {
                ok = false;
                break;
            }
            parts.push(bytes_of(ILFindLastID(item)));
            ILFree(Some(item));
        }
        if !ok {
            return None;
        }
        // CIDA: the count of items, then the offsets of the parent and of each item, then the lists
        let n = paths.len() as u32;
        let head = 4 + 4 * (n + 1);
        let mut out = Vec::new();
        out.extend_from_slice(&n.to_le_bytes());
        let mut at = head;
        for part in &parts {
            out.extend_from_slice(&at.to_le_bytes());
            at += part.len() as u32;
        }
        for part in &parts {
            out.extend_from_slice(part);
        }
        Some(out)
    }
}

/// Caches `has_files()` and `can_paste()` keyed by `GetClipboardSequenceNumber()` (bypassed when `seq == 0`).
/// Layout: high 32 bits = clipboard sequence number, low 4 bits = known/value flags.
static PASTE_CACHE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const CACHE_HAS_FILES_KNOWN: u64 = 1 << 0;
const CACHE_HAS_FILES_VAL: u64 = 1 << 1;
const CACHE_CAN_PASTE_KNOWN: u64 = 1 << 2;
const CACHE_CAN_PASTE_VAL: u64 = 1 << 3;

fn paste_cache_get(seq: u32, known_bit: u64, val_bit: u64) -> Option<bool> {
    if seq == 0 {
        return None;
    }
    let packed = PASTE_CACHE.load(std::sync::atomic::Ordering::Relaxed);
    if (packed >> 32) as u32 == seq && (packed & known_bit) != 0 {
        Some((packed & val_bit) != 0)
    } else {
        None
    }
}

fn paste_cache_set(seq: u32, known_bit: u64, val_bit: u64, value: bool) {
    if seq == 0 {
        return;
    }
    let prev = PASTE_CACHE.load(std::sync::atomic::Ordering::Relaxed);
    let base = if (prev >> 32) as u32 == seq { prev & 0xFFFF_FFFF } else { 0 };
    let next = (u64::from(seq) << 32) | ((base & !val_bit) | known_bit | if value { val_bit } else { 0 });
    PASTE_CACHE.store(next, std::sync::atomic::Ordering::Relaxed);
}

pub fn has_files() -> bool {
    let seq = sequence();
    if let Some(cached) = paste_cache_get(seq, CACHE_HAS_FILES_KNOWN, CACHE_HAS_FILES_VAL) {
        return cached;
    }
    let val = unsafe { IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok() };
    if seq != 0 && sequence() == seq {
        paste_cache_set(seq, CACHE_HAS_FILES_KNOWN, CACHE_HAS_FILES_VAL, val);
    }
    val
}

/// Is there something Paste can bring into a folder: files with paths, or files that live only in another program (a remote
/// desktop session, a tool that carries the clipboard between PCs: `crate::vfiles`)?
pub fn can_paste() -> bool {
    let seq = sequence();
    if let Some(cached) = paste_cache_get(seq, CACHE_CAN_PASTE_KNOWN, CACHE_CAN_PASTE_VAL) {
        return cached;
    }
    let val = has_files() || crate::vfiles::clipboard_has() || has_picture_or_text();
    if seq != 0 && sequence() == seq {
        paste_cache_set(seq, CACHE_CAN_PASTE_KNOWN, CACHE_CAN_PASTE_VAL, val);
    }
    val
}

/// What a clipboard without files can still give a folder: a picture or text, which Paste writes as a new file.
pub enum Content {
    /// A picture that came as PNG: the file's own bytes.
    Png(Vec<u8>),
    /// A picture that came as a bitmap (CF_DIB / CF_DIBV5), as `w * h * 4` RGBA bytes, top row first.
    Rgba { w: u32, h: u32, rgba: Vec<u8> },
    Text(String),
}

pub(crate) fn png_format() -> u32 {
    static FMT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let cached = FMT.load(std::sync::atomic::Ordering::Relaxed);
    if cached != 0 {
        return cached;
    }
    let fmt = unsafe { RegisterClipboardFormatW(w!("PNG")) };
    if fmt != 0 {
        FMT.store(fmt, std::sync::atomic::Ordering::Relaxed);
    }
    fmt
}

pub fn has_picture_or_text() -> bool {
    use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_UNICODETEXT};
    unsafe {
        [png_format(), CF_DIB.0 as u32, CF_DIBV5.0 as u32, CF_UNICODETEXT.0 as u32].into_iter().any(|f| IsClipboardFormatAvailable(f).is_ok())
    }
}

/// Reads text, or else a picture (PNG first, else a bitmap), from the clipboard, for a paste that has no files (issue 151). Text comes
/// first, as it did: Word and Excel put a picture of what was copied next to its text, and cells pasted into a folder are wanted as
/// text, not as a screenshot of them. Call it on
/// the clipboard thread (`sta::run`): GetClipboardData can wait for the program that copied (delayed rendering).
pub fn get_content(owner: HWND) -> anyhow::Result<Option<Content>> {
    use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_UNICODETEXT};
    unsafe fn bytes_of(h: HANDLE) -> Vec<u8> {
        unsafe {
            let hg = HGLOBAL(h.0);
            let n = GlobalSize(hg);
            let p = GlobalLock(hg) as *const u8;
            if p.is_null() {
                return Vec::new();
            }
            let v = std::slice::from_raw_parts(p, n).to_vec();
            let _ = GlobalUnlock(hg);
            v
        }
    }
    if !has_picture_or_text() {
        return Ok(None);
    }
    let _g = open(owner)?;
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_ok()
            && let Ok(h) = GetClipboardData(CF_UNICODETEXT.0 as u32)
        {
            let b = bytes_of(h);
            let units: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
            let text = String::from_utf16_lossy(&units);
            if !text.trim().is_empty() {
                return Ok(Some(Content::Text(text)));
            }
        }
        if IsClipboardFormatAvailable(png_format()).is_ok()
            && let Ok(h) = GetClipboardData(png_format())
        {
            let png = bytes_of(h);
            if !png.is_empty() {
                return Ok(Some(Content::Png(png)));
            }
        }
        for f in [CF_DIBV5.0 as u32, CF_DIB.0 as u32] {
            if IsClipboardFormatAvailable(f).is_ok()
                && let Ok(h) = GetClipboardData(f)
                && let Some((w, h, rgba)) = dib_to_rgba(&bytes_of(h))
            {
                return Ok(Some(Content::Rgba { w, h, rgba }));
            }
        }
    }
    Ok(None)
}

/// A clipboard bitmap (a CF_DIB / CF_DIBV5 block: the info header, then the pixels) as RGBA, top row first. Handles 24 and 32 bits
/// (what apps put there), bottom-up or top-down; `None` for anything else or a block that is too short. A 32-bit bitmap whose alpha is
/// zero everywhere has no real alpha (most programs leave it so): it is made opaque, or the picture would come out invisible.
pub fn dib_to_rgba(dib: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let u32_at = |i: usize| dib.get(i..i + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    let size = u32_at(0)? as usize;
    let width = u32_at(4)? as i32;
    let height = u32_at(8)? as i32;
    let bits = u16::from_le_bytes(dib.get(14..16)?.try_into().unwrap()) as usize;
    let compression = u32_at(16)?;
    let colors_used = u32_at(32)? as usize;
    if size < 40 || width <= 0 || height == 0 || !matches!(bits, 24 | 32) || !matches!(compression, 0 | 3) {
        return None;
    }
    let (w, h, top_down) = (width as usize, height.unsigned_abs() as usize, height < 0);
    if w.checked_mul(h)? > (1 << 28) {
        return None;
    }
    let stride = (w * bits).div_ceil(32) * 4;
    let len = stride.checked_mul(h)?;
    // (a plain 40-byte header with bit fields carries its three masks after it; a V4/V5 header holds them inside. The CF_DIBV5
    // Windows makes from a CF_BITMAP or a CF_DIB has them after its header too, and they came out as a red, a green and a blue
    // pixel with the picture moved three to the side)
    let masks_after = compression == 3 && (size == 40 || (dib.get(size..size + 12) == dib.get(40..52) && dib.len() >= size + 12 + len));
    let start = size + if masks_after { 12 } else { 0 } + colors_used.min(256) * 4;
    let px = dib.get(start..start.checked_add(len)?)?;
    let mut rgba = Vec::with_capacity(w * h * 4);
    for row in 0..h {
        let src = if top_down { row } else { h - 1 - row };
        let line = &px[src * stride..src * stride + stride];
        if bits == 32 {
            rgba.extend(line[..w * 4].chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], p[3]]));
        } else {
            rgba.extend(line[..w * 3].chunks_exact(3).flat_map(|p| [p[2], p[1], p[0], 255]));
        }
    }
    if bits == 32 && rgba.chunks_exact(4).all(|p| p[3] == 0) {
        rgba.chunks_exact_mut(4).for_each(|p| p[3] = 255);
    }
    Some((w as u32, h as u32, rgba))
}

/// The paths in a Windows file list. A name can contain an unpaired surrogate. Replacing it with
/// the Unicode replacement character can pick a different file.
///
/// # Safety
/// The caller must keep the file list alive while it is read.
pub(crate) unsafe fn file_paths(drop: HDROP, limit: u32) -> Vec<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    unsafe {
        let count = DragQueryFileW(drop, u32::MAX, None).min(limit);
        (0..count).map(|i| {
            let mut buf = vec![0u16; DragQueryFileW(drop, i, None) as usize + 1];
            let len = DragQueryFileW(drop, i, Some(&mut buf)) as usize;
            PathBuf::from(OsString::from_wide(&buf[..len]))
        }).collect()
    }
}

/// Reads files + intended operation (cut → Move) from the clipboard.
pub fn get_files(owner: HWND) -> anyhow::Result<Option<(Vec<PathBuf>, Transfer)>> {
    if !has_files() {
        return Ok(None);
    }
    let _g = open(owner)?;
    unsafe {
        let h = GetClipboardData(CF_HDROP.0 as u32)?;
        let out = file_paths(HDROP(h.0), u32::MAX);
        let fmt = RegisterClipboardFormatW(w!("Preferred DropEffect"));
        let mut kind = Transfer::Copy;
        if let Ok(he) = GetClipboardData(fmt) {
            let hg = HGLOBAL(he.0);
            if GlobalSize(hg) >= 4 {
                let p = GlobalLock(hg) as *const u32;
                if !p.is_null() {
                    if *p & DROPEFFECT_MOVE != 0 {
                        kind = Transfer::Move;
                    }
                    let _ = GlobalUnlock(hg);
                }
            }
        }
        // Cloud cuts live only in the application. A CF_HDROP from another
        // program must never be taken for permission to move a remote file.
        if out.iter().any(|p| rf_core::hyperdrive::is_cloud(p)) { return Ok(None); }
        Ok(Some((out, kind)))
    }
}

/// Puts a picture on the clipboard: as a bitmap (CF_DIB, every app) and as PNG (the format
/// Discord, browsers and Office paste with transparency). `rgba` is `w * h * 4` bytes, top row
/// first; `png` is the same picture encoded.
pub fn set_image(owner: HWND, w: u32, h: u32, rgba: &[u8], png: &[u8]) -> anyhow::Result<()> {
    write_image(owner, w, h, rgba, png, None)
}

/// [`set_image`], with `exclude` as in [`write_files`].
pub(crate) fn write_image(owner: HWND, w: u32, h: u32, rgba: &[u8], png: &[u8], exclude: Option<u32>) -> anyhow::Result<()> {
    use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER};
    use windows::Win32::System::Ole::CF_DIB;
    let size = w.checked_mul(h).and_then(|n| n.checked_mul(4));
    anyhow::ensure!(size.is_some_and(|n| rgba.len() == n as usize) && w <= i32::MAX as u32 && h <= i32::MAX as u32, "picture size");
    let header = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w as i32,
        // positive height: rows bottom-up, what every reader of CF_DIB expects
        biHeight: h as i32,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: size.unwrap_or(0),
        ..Default::default()
    };
    let mut dib = Vec::with_capacity(std::mem::size_of::<BITMAPINFOHEADER>() + rgba.len());
    dib.extend_from_slice(unsafe { std::slice::from_raw_parts(&header as *const _ as *const u8, std::mem::size_of::<BITMAPINFOHEADER>()) });
    for row in (0..h as usize).rev() {
        for px in rgba[row * w as usize * 4..(row + 1) * w as usize * 4].chunks_exact(4) {
            dib.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
    }
    let _g = open(owner)?;
    unsafe {
        EmptyClipboard()?;
        put_exclude(exclude)?;
        SetClipboardData(CF_DIB.0 as u32, Some(HANDLE(alloc(&dib)?.0)))?;
        let fmt = RegisterClipboardFormatW(w!("PNG"));
        SetClipboardData(fmt, Some(HANDLE(alloc(png)?.0)))?;
    }
    Ok(())
}

#[cfg(test)]
mod dib_tests {
    use super::*;

    fn header(w: i32, h: i32, bits: u16) -> Vec<u8> {
        let mut v = vec![0u8; 40];
        v[0..4].copy_from_slice(&40u32.to_le_bytes());
        v[4..8].copy_from_slice(&w.to_le_bytes());
        v[8..12].copy_from_slice(&h.to_le_bytes());
        v[12..14].copy_from_slice(&1u16.to_le_bytes());
        v[14..16].copy_from_slice(&bits.to_le_bytes());
        v
    }

    #[test]
    fn a_bottom_up_24_bit_bitmap_comes_out_top_row_first_with_its_row_padding() {
        // 1 pixel wide, 2 high: each row is 3 bytes + 1 of padding. The bottom row (blue) is stored first.
        let mut d = header(1, 2, 24);
        d.extend_from_slice(&[255, 0, 0, 0]);
        d.extend_from_slice(&[0, 0, 255, 0]);
        let (w, h, rgba) = dib_to_rgba(&d).unwrap();
        assert_eq!((w, h), (1, 2));
        assert_eq!(rgba, vec![255, 0, 0, 255, 0, 0, 255, 255]);
    }

    #[test]
    fn a_top_down_32_bit_bitmap_keeps_its_alpha_or_becomes_opaque_when_it_has_none() {
        let mut d = header(2, -1, 32);
        d.extend_from_slice(&[1, 2, 3, 128, 4, 5, 6, 0]);
        assert_eq!(dib_to_rgba(&d).unwrap().2, vec![3, 2, 1, 128, 6, 5, 4, 0]);
        let mut d = header(2, -1, 32);
        d.extend_from_slice(&[1, 2, 3, 0, 4, 5, 6, 0]);
        assert_eq!(dib_to_rgba(&d).unwrap().2, vec![3, 2, 1, 255, 6, 5, 4, 255]);
    }

    #[test]
    fn a_bitmap_as_windows_converts_it_is_not_shifted_by_its_masks() {
        // What Windows 11 hands out as CF_DIBV5 for a copied CF_BITMAP: a 124-byte header with bit fields,
        // the three masks once more, then the pixels. A program that writes CF_DIBV5 itself leaves the second masks out.
        let masks = [0x00FF_0000u32, 0x0000_FF00, 0x0000_00FF].map(u32::to_le_bytes).concat();
        let mut head = header(4, 1, 32);
        head.resize(124, 0);
        head[0..4].copy_from_slice(&124u32.to_le_bytes());
        head[16..20].copy_from_slice(&3u32.to_le_bytes());
        head[40..52].copy_from_slice(&masks);
        let pixels = [10, 20, 30, 0, 11, 21, 31, 0, 12, 22, 32, 0, 13, 23, 33, 0];
        let same = vec![30, 20, 10, 255, 31, 21, 11, 255, 32, 22, 12, 255, 33, 23, 13, 255];
        let windows = [head.as_slice(), &masks, &pixels].concat();
        assert_eq!(dib_to_rgba(&windows).unwrap().2, same);
        let program = [head.as_slice(), &pixels].concat();
        assert_eq!(dib_to_rgba(&program).unwrap().2, same);
    }

    #[test]
    fn a_short_or_unsupported_block_is_none() {
        let mut d = header(2, 2, 32);
        d.extend_from_slice(&[0; 8]);
        assert!(dib_to_rgba(&d).is_none());
        assert!(dib_to_rgba(&header(2, 2, 8)).is_none());
        assert!(dib_to_rgba(&[0; 10]).is_none());
    }
}

#[cfg(test)]
mod cida_tests {
    use super::*;

    #[test]
    fn item_list_names_the_folder_then_each_item() {
        let dir = std::env::temp_dir();
        let (a, b) = (dir.join("rf_cida_a.txt"), dir.join("rf_cida_b.txt"));
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        let cida = shell_id_list(&[a.clone(), b.clone()]).expect("two files of one folder");
        let u = |i: usize| u32::from_le_bytes(cida[i..i + 4].try_into().unwrap());
        assert_eq!(u(0), 2);
        assert_eq!(u(4) as usize, 16, "the folder's list follows the three offsets");
        assert!(u(8) > u(4) && u(12) > u(8) && (u(12) as usize) < cida.len());
        // files of different folders cannot share a list
        assert!(shell_id_list(&[a.clone(), dir.parent().unwrap().join("x.txt")]).is_none());
        let _ = (std::fs::remove_file(a), std::fs::remove_file(b));
    }
}

#[cfg(test)]
mod paste_cache_tests {
    use super::*;

    #[test]
    fn paste_cache_hits_same_seq_invalidates_on_change_and_bypasses_zero() {
        PASTE_CACHE.store(0, std::sync::atomic::Ordering::Relaxed);
        // seq == 0 is never cached or returned as a hit
        paste_cache_set(0, CACHE_HAS_FILES_KNOWN, CACHE_HAS_FILES_VAL, true);
        assert_eq!(paste_cache_get(0, CACHE_HAS_FILES_KNOWN, CACHE_HAS_FILES_VAL), None);

        // Caching has_files and can_paste independently under the same sequence number
        paste_cache_set(42, CACHE_HAS_FILES_KNOWN, CACHE_HAS_FILES_VAL, false);
        assert_eq!(paste_cache_get(42, CACHE_HAS_FILES_KNOWN, CACHE_HAS_FILES_VAL), Some(false));
        assert_eq!(paste_cache_get(42, CACHE_CAN_PASTE_KNOWN, CACHE_CAN_PASTE_VAL), None);

        paste_cache_set(42, CACHE_CAN_PASTE_KNOWN, CACHE_CAN_PASTE_VAL, true);
        assert_eq!(paste_cache_get(42, CACHE_HAS_FILES_KNOWN, CACHE_HAS_FILES_VAL), Some(false));
        assert_eq!(paste_cache_get(42, CACHE_CAN_PASTE_KNOWN, CACHE_CAN_PASTE_VAL), Some(true));

        // New sequence number misses until populated
        assert_eq!(paste_cache_get(43, CACHE_HAS_FILES_KNOWN, CACHE_HAS_FILES_VAL), None);
        assert_eq!(paste_cache_get(43, CACHE_CAN_PASTE_KNOWN, CACHE_CAN_PASTE_VAL), None);

        paste_cache_set(43, CACHE_HAS_FILES_KNOWN, CACHE_HAS_FILES_VAL, true);
        assert_eq!(paste_cache_get(43, CACHE_HAS_FILES_KNOWN, CACHE_HAS_FILES_VAL), Some(true));
        assert_eq!(paste_cache_get(43, CACHE_CAN_PASTE_KNOWN, CACHE_CAN_PASTE_VAL), None);
        PASTE_CACHE.store(0, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(test)]
mod exclude_tests {
    use super::*;
    use windows::Win32::System::Ole::CF_DIB;
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE};

    const CHILD: &str = "RF_TEST_OWN_CLIPBOARD";

    /// Every window station has a clipboard of its own. The test runs again as a child in the invisible station Windows gives to
    /// programs without a desktop, so the clipboard of the person at the computer (station `WinSta0`) is never opened.
    #[test]
    fn files_and_pictures_are_marked_in_the_opening_that_writes_them() {
        if std::env::var_os(CHILD).is_none() {
            let name = "clipboard::exclude_tests::files_and_pictures_are_marked_in_the_opening_that_writes_them";
            let out = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", name, "--nocapture"]).env(CHILD, "1").output().unwrap();
            let said = String::from_utf8_lossy(&out.stdout);
            // (a filter that finds no test ends well too, so what it says counts)
            assert!(out.status.success() && said.contains("all looked at"), "{said}{}", String::from_utf8_lossy(&out.stderr));
            return;
        }
        windows::core::link!("user32.dll" "system" fn CreateWindowStationW(name: *const u16, flags: u32, access: u32, attributes: *const std::ffi::c_void) -> *mut std::ffi::c_void);
        windows::core::link!("user32.dll" "system" fn SetProcessWindowStation(station: *mut std::ffi::c_void) -> i32);
        windows::core::link!("user32.dll" "system" fn GetUserObjectInformationW(object: *mut std::ffi::c_void, index: i32, info: *mut std::ffi::c_void, length: u32, needed: *mut u32) -> i32);
        windows::core::link!("user32.dll" "system" fn CreateDesktopW(name: *const u16, device: *const u16, mode: *const std::ffi::c_void, flags: u32, access: u32, attributes: *const std::ffi::c_void) -> *mut std::ffi::c_void);
        windows::core::link!("user32.dll" "system" fn SetThreadDesktop(desktop: *mut std::ffi::c_void) -> i32);
        const ALL: u32 = 0x1000_0000;
        // SAFETY: plain calls with valid or null arguments; the two handles live as long as this child process.
        let h = unsafe {
            let station = CreateWindowStationW(std::ptr::null(), 0, ALL, std::ptr::null());
            assert!(!station.is_null() && SetProcessWindowStation(station) != 0, "no other window station: {}", windows::core::Error::from_thread());
            let (mut name, mut needed) = ([0u16; 128], 0);
            assert!(GetUserObjectInformationW(station, 2 /* UOI_NAME */, name.as_mut_ptr().cast(), 256, &mut needed) != 0, "the station has no name");
            let name = String::from_utf16_lossy(&name).trim_end_matches('\0').to_owned();
            assert!(!name.eq_ignore_ascii_case("WinSta0"), "this is the clipboard of the person at the computer");
            let desktop = CreateDesktopW(w!("rf-test").0, std::ptr::null(), std::ptr::null(), 0, ALL, std::ptr::null());
            assert!(!desktop.is_null() && SetThreadDesktop(desktop) != 0, "no desktop of its own: {}", windows::core::Error::from_thread());
            CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None).expect("a message-only window")
        };
        // (a number from the range for private formats: no name has to be registered)
        let mark = 0x0234;
        let there = |f: u32| unsafe { IsClipboardFormatAvailable(f) }.is_ok();
        let (dib, files) = (u32::from(CF_DIB.0), u32::from(CF_HDROP.0));

        write_image(h, 1, 1, &[1, 2, 3, 255], b"png", Some(mark)).unwrap();
        assert!(there(dib) && there(mark), "a picture and its mark");
        set_image(h, 1, 1, &[1, 2, 3, 255], b"png").unwrap();
        assert!(there(dib) && !there(mark), "a picture the user copies is not marked");

        write_files(h, &[PathBuf::from("C:\\a.txt")], Transfer::Copy, Some(mark)).unwrap();
        assert!(there(files) && there(mark), "files and their mark");
        set_files(h, &[PathBuf::from("C:\\a.txt")], Transfer::Copy).unwrap();
        assert!(there(files) && !there(mark), "files the user copies are not marked");
        // (the station outlives this process when another program uses it)
        clear(h).unwrap();
        unsafe { DestroyWindow(h) }.unwrap();
        println!("all looked at");
    }
}
