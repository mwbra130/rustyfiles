//! Reading ONE clipboard change for the history: which formats are on it, the privacy decision from that list alone, and only then the
//! data (files, else text, else a picture). The clipboard is open for as short a time as possible and closed before returning.

use rf_core::cliphist::privacy::{self, FORMAT_CAN_INCLUDE, Present, SkipReason, Verdict};
use rf_core::cliphist::{Kept, Limits};
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    EnumClipboardFormats, GetClipboardData, GetClipboardFormatNameW, IsClipboardFormatAvailable, RegisterClipboardFormatW,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::UI::Shell::HDROP;
use windows::core::w;

use crate::clipboard::{file_paths, open, png_format};

/// Most paths one entry keeps.
const MAX_PATHS: u32 = 500;
/// A block bigger than this is never copied out of the other program's memory.
const MAX_BLOCK: usize = 8 << 20;
/// The bitmap alone may be bigger: it is kept as a PNG. A 1699×1905 screenshot is 12 MB as a bitmap and was dropped unread
/// (issue 8110, again after the PNG below); this holds a 4K and a 5K screen.
const MAX_DIB: usize = 64 << 20;

/// What one look at the clipboard found.
pub enum Outcome {
    /// Privacy said no (the reason is only for a log line that names no content).
    Skipped(SkipReason),
    /// Nothing we keep (an empty clipboard, or only formats we do not record).
    Nothing,
    Item(Kept),
}

unsafe fn block(h: HANDLE, limit: usize) -> Option<Vec<u8>> {
    unsafe {
        let hg = HGLOBAL(h.0);
        let n = GlobalSize(hg);
        if n == 0 || n > limit {
            return None;
        }
        let p = GlobalLock(hg) as *const u8;
        if p.is_null() {
            return None;
        }
        let v = std::slice::from_raw_parts(p, n).to_vec();
        let _ = GlobalUnlock(hg);
        Some(v)
    }
}

/// A screenshot can exceed the limit as a bitmap but fit as a full-size PNG (issue 8110).
fn history_bitmap(dib: Vec<u8>, limit: usize) -> Option<Kept> {
    use image::ImageEncoder;
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};

    if dib.len() <= limit {
        return Some(Kept::Image { png_or_dib: dib, is_png: false });
    }
    // The paste decoder checks that every row fits in the bounded block before allocating the pixels.
    let (w, h, rgba) = crate::clipboard::dib_to_rgba(&dib)?;
    drop(dib);
    let mut png = Vec::new();
    let encoder = PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::Sub);
    encoder.write_image(&rgba, w, h, image::ExtendedColorType::Rgba8).ok()?;
    if png.len() > limit {
        return None;
    }
    png.shrink_to_fit();
    Some(Kept::Image { png_or_dib: png, is_png: true })
}

/// The registered formats on the clipboard (names), with the clipboard open.
unsafe fn registered_names() -> Vec<String> {
    let mut out = Vec::new();
    let mut f = 0u32;
    // (a hard cap: a program that lists thousands of formats is not worth the loop)
    for _ in 0..512 {
        f = unsafe { EnumClipboardFormats(f) };
        if f == 0 {
            break;
        }
        let mut buf = [0u16; 128];
        let n = unsafe { GetClipboardFormatNameW(f, &mut buf) };
        if n > 0 {
            out.push(String::from_utf16_lossy(&buf[..n as usize]));
        }
    }
    out
}

/// Looks at the clipboard now. `own_write`: the change is our own paste (the listener knows). The decision about privacy is made from
/// the list of formats before any data is read. Fails (and the event is dropped) when the clipboard cannot be opened.
pub fn snapshot(owner: HWND, own_write: bool) -> anyhow::Result<Outcome> {
    let guard = open(owner)?;
    unsafe {
        let names = registered_names();
        let can_include = if names.iter().any(|n| n.eq_ignore_ascii_case(FORMAT_CAN_INCLUDE)) {
            let fmt = RegisterClipboardFormatW(windows::core::PCWSTR(crate::wide::wide(FORMAT_CAN_INCLUDE).as_ptr()));
            GetClipboardData(fmt).ok().and_then(|h| block(h, MAX_BLOCK)).and_then(|b| b.get(..4).map(|d| u32::from_le_bytes([d[0], d[1], d[2], d[3]])))
        } else {
            None
        };
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        if let Verdict::Skip(why) = privacy::decide(&Present { names: &refs, can_include_dword: can_include }, own_write) {
            return Ok(Outcome::Skipped(why));
        }

        // files first
        if IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok()
            && let Ok(h) = GetClipboardData(CF_HDROP.0 as u32)
        {
            let paths = file_paths(HDROP(h.0), MAX_PATHS);
            let fmt = RegisterClipboardFormatW(w!("Preferred DropEffect"));
            let move_ = GetClipboardData(fmt).ok().and_then(|h| block(h, MAX_BLOCK)).is_some_and(|b| b.len() >= 4 && u32::from_le_bytes([b[0], b[1], b[2], b[3]]) & 2 != 0);
            if !paths.is_empty() {
                return Ok(Outcome::Item(Kept::Files { paths, move_ }));
            }
        }
        // then text (it wins over a picture: Word and Excel put a picture next to the text they copy)
        if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_ok()
            && let Ok(h) = GetClipboardData(CF_UNICODETEXT.0 as u32)
            && let Some(b) = block(h, MAX_BLOCK)
        {
            let units: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
            let text = String::from_utf16_lossy(&units);
            if !text.trim().is_empty() {
                return Ok(Outcome::Item(Kept::Text(text)));
            }
        }
        // then a picture: PNG when there is one (keeps transparency), else the bitmap (Windows makes a CF_DIB from the other bitmap formats)
        let limit = Limits::default().max_image_bytes;
        if IsClipboardFormatAvailable(png_format()).is_ok()
            && let Ok(h) = GetClipboardData(png_format())
            && let Some(png) = block(h, limit)
        {
            return Ok(Outcome::Item(Kept::Image { png_or_dib: png, is_png: true }));
        }
        if IsClipboardFormatAvailable(CF_DIB.0 as u32).is_ok()
            && let Ok(h) = GetClipboardData(CF_DIB.0 as u32)
            && let Some(dib) = block(h, MAX_DIB)
        {
            // Other programs can use the clipboard while the listener encodes the picture.
            drop(guard);
            return Ok(history_bitmap(dib, limit).map_or(Outcome::Nothing, Outcome::Item));
        }
    }
    Ok(Outcome::Nothing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rf_core::cliphist::Store;

    #[test]
    fn a_large_bitmap_fits_clipboard_history_without_shrinking_the_picture() {
        let limits = Limits::default();
        let mut dib = vec![0; 40 + 1706 * 670 * 4];
        dib[0] = 40;
        dib[4..8].copy_from_slice(&1706i32.to_le_bytes());
        dib[8..12].copy_from_slice(&670i32.to_le_bytes());
        dib[12] = 1;
        dib[14] = 32;
        dib[40..44].copy_from_slice(&[1, 2, 3, 128]);
        assert!(dib.len() > limits.max_image_bytes && dib.len() <= MAX_BLOCK);
        let mut store = Store::new(limits);
        let item = history_bitmap(dib, limits.max_image_bytes).unwrap();
        let id = store.add(item, 0).unwrap();
        let Kept::Image { png_or_dib, is_png: true } = &store.get(id).unwrap().kept else { panic!("Expected a PNG") };
        let image = image::load_from_memory_with_format(png_or_dib, image::ImageFormat::Png).unwrap().to_rgba8();
        assert_eq!(image.dimensions(), (1706, 670));
        assert_eq!(image.get_pixel(0, 669).0, [3, 2, 1, 128]);
    }

    #[test]
    fn a_tall_screenshot_and_a_5k_screen_are_read_and_kept() {
        assert!(MAX_DIB > 40 + 5120 * 2880 * 4);
        let mut dib = vec![0; 40 + 1699 * 1905 * 4];
        dib[0] = 40;
        dib[4..8].copy_from_slice(&1699i32.to_le_bytes());
        dib[8..12].copy_from_slice(&1905i32.to_le_bytes());
        dib[12] = 1;
        dib[14] = 32;
        assert!(dib.len() > MAX_BLOCK && dib.len() <= MAX_DIB);
        assert!(matches!(history_bitmap(dib, Limits::default().max_image_bytes), Some(Kept::Image { is_png: true, .. })));
    }

    #[test]
    fn a_bitmap_that_fits_stays_as_it_is_and_the_png_must_fit_too() {
        let mut dib = vec![0; 44];
        dib[0] = 40;
        dib[4] = 1;
        dib[8] = 1;
        dib[12] = 1;
        dib[14] = 32;
        assert_eq!(history_bitmap(dib.clone(), 44), Some(Kept::Image { png_or_dib: dib.clone(), is_png: false }));
        assert!(history_bitmap(dib, 43).is_none());
    }
}
