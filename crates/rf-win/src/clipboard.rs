//! Explorer-compatible file clipboard: CF_HDROP + "Preferred DropEffect".

use std::path::PathBuf;

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, POINT};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable,
    OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::CF_HDROP;
use windows::Win32::UI::Shell::{DROPFILES, DragQueryFileW, HDROP};
use windows::core::w;

use crate::fileops::Transfer;
use crate::wide::wide;

const DROPEFFECT_COPY: u32 = 1;
const DROPEFFECT_MOVE: u32 = 2;
const DROPEFFECT_LINK: u32 = 4;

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

/// Puts files on the clipboard for copy or cut. `owner` must be a real window (any thread).
pub fn set_files(owner: HWND, paths: &[PathBuf], kind: Transfer) -> anyhow::Result<()> {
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
        let first = wide(&paths[0]);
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
            let w = wide(p);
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

pub fn has_files() -> bool {
    unsafe { IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok() }
}

/// Is there something Paste can bring into a folder: files with paths, or files that live only in another program (a remote
/// desktop session, a tool that carries the clipboard between PCs: `crate::vfiles`)?
pub fn can_paste() -> bool {
    has_files() || crate::vfiles::clipboard_has() || has_picture_or_text()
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
    unsafe { RegisterClipboardFormatW(w!("PNG")) }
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
    // (a plain 40-byte header with bit fields carries its three masks after it; a V4/V5 header holds them inside)
    let start = size + if compression == 3 && size == 40 { 12 } else { 0 } + colors_used.min(256) * 4;
    let stride = (w * bits).div_ceil(32) * 4;
    let px = dib.get(start..start.checked_add(stride.checked_mul(h)?)?)?;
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

/// Reads files + intended operation (cut → Move) from the clipboard.
pub fn get_files(owner: HWND) -> anyhow::Result<Option<(Vec<PathBuf>, Transfer)>> {
    if !has_files() {
        return Ok(None);
    }
    let _g = open(owner)?;
    unsafe {
        let h = GetClipboardData(CF_HDROP.0 as u32)?;
        let hdrop = HDROP(h.0);
        let n = DragQueryFileW(hdrop, u32::MAX, None);
        let mut out = Vec::with_capacity(n as usize);
        for i in 0..n {
            let len = DragQueryFileW(hdrop, i, None) as usize;
            let mut buf = vec![0u16; len + 1];
            DragQueryFileW(hdrop, i, Some(&mut buf));
            out.push(PathBuf::from(String::from_utf16_lossy(&buf[..len])));
        }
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
    use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER};
    use windows::Win32::System::Ole::CF_DIB;
    anyhow::ensure!(rgba.len() == (w * h * 4) as usize, "picture size");
    let header = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w as i32,
        // positive height: rows bottom-up, what every reader of CF_DIB expects
        biHeight: h as i32,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: w * h * 4,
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
