//! Rotating images 90° like Files' "Rotate left / right".
//!
//! * JPEG and HEIC: only the EXIF orientation
//!   tag changes — lossless, instant, honored by Explorer, Photos, browsers and our own
//!   thumbnails (they come from the shell).
//! * PNG, BMP, TIFF, GIF (single frame): the pixels are rotated through WIC and written
//!   back in the same container format (lossless for those formats), via a temp file that
//!   replaces the original only once it is complete. What else the file holds (color profile,
//!   description, author, a PNG's texts) goes with them; a picture that Windows cannot write
//!   back as it is (layers, 32-bit colors, extra channels) is refused and left alone.
//!
//! Blocking + COM: call off the UI thread.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Foundation::GENERIC_WRITE;
use windows::Win32::Foundation::{WINCODEC_ERR_BADIMAGE, WINCODEC_ERR_PROPERTYNOTFOUND};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatHeif, GUID_ContainerFormatPng, GUID_ContainerFormatTiff,
    GUID_WICPixelFormat32bppBGRA, GUID_WICPixelFormat32bppPBGRA, GUID_WICPixelFormat32bppPRGBA, GUID_WICPixelFormat32bppRGBA,
    GUID_WICPixelFormat64bppPRGBA, GUID_WICPixelFormat64bppRGBA, IWICBitmapFrameDecode, IWICImagingFactory,
    IWICMetadataBlockReader, IWICMetadataBlockWriter, WICBitmapCacheOnLoad, WICBitmapEncoderNoCache, WICBitmapTransformRotate90,
    WICBitmapTransformRotate270, WICDecodeMetadataCacheOnLoad, WICRect, WICTiffCompressionZIP,
};
use windows::Win32::Storage::EnhancedStorage::PKEY_Photo_Orientation;
use windows::Win32::Storage::FileSystem::{REPLACEFILE_IGNORE_MERGE_ERRORS, ReplaceFileW};
use windows::Win32::System::Com::StructuredStorage::{PROPBAG2, PROPVARIANT};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::PropertiesSystem::{GPS_READWRITE, IPropertyStore, SHGetPropertyStoreFromParsingName};
use windows::core::{Interface, PCWSTR, PWSTR};

use crate::shell::ensure_com;
use crate::wide::{long_path, wide};

/// Formats we can rotate. Windows reads WebP and icons but has no encoder for either, so a turned one could not be written back.
pub fn can_rotate(p: &Path) -> bool {
    p.file_name().is_some_and(can_rotate_name)
}

/// [`can_rotate`] told by the file name alone, without building the path or
/// lowercasing the extension: the command bar asks it on every frame.
pub fn can_rotate_name(name: &std::ffi::OsStr) -> bool {
    Path::new(name).extension().is_some_and(|e| {
        ["jpg", "jpeg", "jfif", "jpe", "png", "bmp", "tif", "tiff", "gif", "heic"].iter().any(|known| e.eq_ignore_ascii_case(known))
    })
}

fn uses_orientation_tag(p: &Path) -> bool {
    let e = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    matches!(e.as_str(), "jpg" | "jpeg" | "jfif" | "jpe" | "heic")
}

/// Next EXIF orientation after a 90° turn (mirrored variants included).
pub fn next_orientation(cur: u16, clockwise: bool) -> u16 {
    // 1 → 6 → 3 → 8 → 1 (plain); 2 → 7 → 4 → 5 → 2 (mirrored)
    const CW: [(u16, u16); 8] = [(1, 6), (6, 3), (3, 8), (8, 1), (2, 7), (7, 4), (4, 5), (5, 2)];
    let cur = if (1..=8).contains(&cur) { cur } else { 1 };
    if clockwise {
        CW.iter().find(|(a, _)| *a == cur).map_or(6, |(_, b)| *b)
    } else {
        CW.iter().find(|(_, b)| *b == cur).map_or(8, |(a, _)| *a)
    }
}

/// Whether the error is Windows' "it is being used by another process" (sharing or lock violation): a thumbnail maker, a property
/// handler or a preview often holds a picture for a while after it was last touched, and lets go by itself. The caller waits and asks
/// again (off the UI thread), rather than telling the user the picture could not be turned.
pub fn is_busy(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<windows::core::Error>().is_some_and(|w| crate::fileops::in_use(w.code()))
            || c.downcast_ref::<std::io::Error>().is_some_and(|w| matches!(w.raw_os_error(), Some(32 | 33)))
    })
}

fn still_open() -> &'static str {
    crate::tr::tr("Resim başka bir programda açık. Dosya olduğu gibi bırakıldı")
}

/// Turns are done one at a time. Windows' property handler rewrites the whole picture to commit an EXIF tag, and while it does, the file
/// cannot be touched again: two turns in a row used to collide ("being used by another process"). A second turn now waits for the first
/// to finish and then applies, in order.
static ROTATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Rotates one image by 90° (clockwise or counter-clockwise) in one go; `is_busy` says when to try again.
///
/// Blocking: call off the UI thread.
pub fn rotate(path: &Path, clockwise: bool) -> anyhow::Result<()> {
    anyhow::ensure!(can_rotate(path), crate::tr::tr("Bu dosya türü döndürülemez"));
    crate::fileops::refuse_look_alike(path)?;
    let _one_at_a_time = ROTATE.lock().unwrap_or_else(|e| e.into_inner());
    ensure_com();
    if uses_orientation_tag(path) {
        // The tag says how the picture is to be shown, and it is two bytes inside the file: writing them is a turn. Windows' property
        // handler, for what this does not read, rewrites the whole picture: a 7 MB JPEG took seconds, and was held all the while.
        // WHY never the pixels when the tag cannot be written: both formats are lossy. A HEIC that another program had open was
        // compressed anew, with less quality and without its other data, and put in place of the photo without a word.
        let turned = patch_orientation_tag(path, clockwise).and_then(|done| if done { Ok(()) } else { rotate_by_tag(path, clockwise) });
        return turned.map_err(|e| if is_busy(&e) { e.context(still_open()) } else { e });
    }
    rotate_pixels(path, clockwise)
}

/// Writes the EXIF orientation tag in place: it stands as one 2-byte field of the first EXIF segment, so a turn is two bytes written at an
/// offset — the file is opened, written and closed in a millisecond or two, and nothing is re-encoded or renamed.
///
/// `Ok(false)`: no orientation tag to write (none at all, or a shape this does not read); the caller then goes the old ways.
fn patch_orientation_tag(path: &Path, clockwise: bool) -> anyhow::Result<bool> {
    use std::io::{Read, Seek, SeekFrom, Write};

    let mut f = std::fs::File::options().read(true).write(true).open(path)?;
    let len = f.metadata()?.len() as usize;
    // (an EXIF segment stands right after the start of the picture; half a megabyte is more than any header)
    let head_len = len.min(512 * 1024);
    let mut buf = vec![0u8; head_len];
    f.read_exact(&mut buf)?;
    if buf.len() < 4 || buf[0] != 0xFF || buf[1] != 0xD8 {
        return Ok(false);
    }
    // (Photoshop and Lightroom write the orientation a second time, as XMP: both have to change, which Windows' handler does)
    if buf.windows(16).any(|w| w == b"tiff:Orientation") {
        return Ok(false);
    }
    let be16 = |b: &[u8], i: usize| u16::from_be_bytes([b[i], b[i + 1]]);
    // segment by segment, as ITU T.81 lays them out, until the scans begin
    let mut i = 2usize;
    while i + 4 <= buf.len() {
        if buf[i] != 0xFF {
            return Ok(false);
        }
        let marker = buf[i + 1];
        // (fill bytes, the start of picture, and the restart markers stand alone)
        if marker == 0xFF || marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            i += 2;
            continue;
        }
        // the scans come last: the EXIF segment comes before them
        if marker == 0xDA || marker == 0xD9 {
            return Ok(false);
        }
        let seg = be16(&buf, i + 2) as usize;
        if seg < 2 || i + 2 + seg > buf.len() {
            return Ok(false);
        }
        let payload = i + 4;
        if marker == 0xE1 && seg >= 8 && buf[payload..payload + 6] == *b"Exif\0\0" {
            let tiff = payload + 6;
            if tiff + 8 > buf.len() {
                return Ok(false);
            }
            let le = match &buf[tiff..tiff + 2] {
                b"II" => true,
                b"MM" => false,
                _ => return Ok(false),
            };
            let rd16 = |o: usize| {
                if le {
                    u16::from_le_bytes([buf[o], buf[o + 1]])
                } else {
                    be16(&buf, o)
                }
            };
            let rd32 = |o: usize| {
                let b = [buf[o], buf[o + 1], buf[o + 2], buf[o + 3]];
                if le {
                    u32::from_le_bytes(b)
                } else {
                    u32::from_be_bytes(b)
                }
            };
            if rd16(tiff + 2) != 42 {
                return Ok(false);
            }
            let ifd = tiff + rd32(tiff + 4) as usize;
            if ifd + 2 > buf.len() {
                return Ok(false);
            }
            let count = rd16(ifd) as usize;
            for k in 0..count {
                let e = ifd + 2 + k * 12;
                if e + 12 > buf.len() {
                    return Ok(false);
                }
                // (0x0112 Orientation, type 3 SHORT, one value: the value is the first two bytes of the entry's value field)
                if rd16(e) == 0x0112 && rd16(e + 2) == 3 && rd32(e + 4) >= 1 {
                    let at = e + 8;
                    let next = next_orientation(rd16(at), clockwise);
                    let bytes = if le { next.to_le_bytes() } else { next.to_be_bytes() };
                    f.seek(SeekFrom::Start(at as u64))?;
                    f.write_all(&bytes)?;
                    f.flush()?;
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        i += 2 + seg;
    }
    Ok(false)
}

fn rotate_by_tag(path: &Path, clockwise: bool) -> anyhow::Result<()> {
    let w = wide(path);
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreFromParsingName(PCWSTR(w.as_ptr()), None, GPS_READWRITE)
            .map_err(|e| anyhow::Error::new(e).context("property store (GPS_READWRITE)"))?;
        let cur = store.GetValue(&PKEY_Photo_Orientation).ok().and_then(|v| u16::try_from(&v).ok()).unwrap_or(1);
        let next = next_orientation(cur, clockwise);
        store
            .SetValue(&PKEY_Photo_Orientation, &PROPVARIANT::from(next))
            .map_err(|e| anyhow::Error::new(e).context("orientation value"))?;
        store.Commit().map_err(|e| anyhow::Error::new(e).context("orientation commit"))?;
    }
    Ok(())
}

/// Why a picture is left as it is: Windows would write back something else.
fn not_as_it_is() -> anyhow::Error {
    anyhow::anyhow!(crate::tr::tr("Windows bu resmin renklerini ya da ek kanallarını olduğu gibi yazamıyor. Dosya olduğu gibi bırakıldı"))
}

/// One value of the frame's metadata, by its WIC name. `None`: it is not there; `Some(None)`: it is, and is not one number. What is
/// there and cannot be read is an error: layers too big for the memory are not "no layers".
fn metadata(frame: &IWICBitmapFrameDecode, name: &str) -> windows::core::Result<Option<Option<u16>>> {
    let name = wide(Path::new(name));
    let mut v = PROPVARIANT::default();
    match unsafe { frame.GetMetadataQueryReader()?.GetMetadataByName(PCWSTR(name.as_ptr()), &mut v) } {
        Ok(()) => Ok(Some(u16::try_from(&v).ok())),
        Err(e) if e.code() == WINCODEC_ERR_PROPERTYNOTFOUND => Ok(None),
        Err(e) => Err(e),
    }
}

fn several_pictures() -> &'static str {
    crate::tr::tr("Çok kareli (animasyonlu) resimler döndürülemez")
}

/// The tags of a TIFF that say how its pixels were stored: the pictures inside it, and JPEG's tables, places and color scaling. The
/// encoder writes its own for the rest (compression, strips, tiles, planes, bit order), but copies these, and the new file has neither.
fn old_storage_tags() -> impl Iterator<Item = u16> {
    [330, 347].into_iter().chain(512..=521).chain(529..=532)
}

/// Whether Windows writes this TIFF back with all it has: its encoder leaves out Photoshop's layers and every channel after the
/// fourth, turns Lab into RGB, and says nothing. The answer is what the fourth channel of an RGB picture is (tag 338): the encoder
/// writes the channel as it was but always calls it plain transparency, see [`set_extra_channel`].
fn tiff_can_be_kept(frame: &IWICBitmapFrameDecode) -> anyhow::Result<Option<u16>> {
    let tag = |tag: u16| metadata(frame, &format!("/ifd/{{ushort={tag}}}"));
    anyhow::ensure!(tag(37724)?.is_none(), crate::tr::tr("Bu resmin döndürülünce kaybolacak Photoshop katmanları var. Dosya olduğu gibi bırakıldı"));
    // (262: how the colors are written, 2 is RGB, 8 to 10 are Lab; 277: the channels; 338: what the extra one is, 0 a channel of its
    // own (Photoshop's alpha channel), 1 transparency the colors are already multiplied by, 2 plain transparency)
    let colors = tag(262)?.flatten();
    let lab = matches!(colors, Some(8..=10));
    let channels = tag(277)?.flatten().unwrap_or(1);
    let extra = tag(338)?;
    let extra_kept = match extra {
        None => true,
        Some(Some(2)) if channels == 2 => true,
        Some(Some(0..=2)) => channels == 4 && colors == Some(2),
        Some(_) => false,
    };
    // (gray with transparency comes back as RGB: the profile of a gray picture, 34675, does not fit that)
    let gray_profile = channels == 2 && tag(34675)?.is_some();
    if lab || channels > 4 || gray_profile || !extra_kept {
        return Err(not_as_it_is());
    }
    // (330: pictures inside this one, which Windows leaves out. Smaller copies of it, tag 254 with its first bit set, may go)
    if tag(330)?.is_some() {
        let kind = metadata(frame, "/ifd/{ushort=330}/{ushort=254}")?.flatten().unwrap_or(0);
        anyhow::ensure!(kind & 1 == 1, several_pictures());
    }
    Ok(extra.flatten().filter(|_| channels == 4))
}

/// Says in the TIFF at `path`, as Windows' encoder wrote it, what its fourth channel is.
fn set_extra_channel(path: &Path, extra: u16) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind, Read, Seek, SeekFrom, Write};
    let mut file = std::fs::File::options().read(true).write(true).open(path)?;
    let mut head = [0u8; 8];
    file.read_exact(&mut head)?;
    let [b'I', b'I', b'*', 0, directory @ ..] = head else { return Err(Error::from(ErrorKind::InvalidData)) };
    file.seek(SeekFrom::Start(u32::from_le_bytes(directory).into()))?;
    let mut count = [0u8; 2];
    file.read_exact(&mut count)?;
    for _ in 0..u16::from_le_bytes(count) {
        // (tag, type, how many values: 8 bytes, then the value)
        let mut entry = [0u8; 12];
        file.read_exact(&mut entry)?;
        if entry[..8] == [0x52, 0x01, 3, 0, 1, 0, 0, 0] {
            file.seek(SeekFrom::Current(-4))?;
            return file.write_all(&extra.to_le_bytes());
        }
    }
    Err(Error::from(ErrorKind::InvalidData))
}

/// The same pixels under the name of plain transparency, for those whose colors are already multiplied by it: the TIFF encoder has
/// no name for them, and would compute other colors.
fn without_premultiplied(format: windows::core::GUID) -> Option<(windows::core::GUID, u32)> {
    match format {
        f if f == GUID_WICPixelFormat32bppPBGRA => Some((GUID_WICPixelFormat32bppBGRA, 4)),
        f if f == GUID_WICPixelFormat32bppPRGBA => Some((GUID_WICPixelFormat32bppRGBA, 4)),
        f if f == GUID_WICPixelFormat64bppPRGBA => Some((GUID_WICPixelFormat64bppRGBA, 8)),
        _ => None,
    }
}

/// A PNG's chunks: the name, and the whole chunk (length, name, data, checksum). `None`: no PNG, or a damaged one.
fn png_chunks(png: &[u8]) -> Option<Vec<([u8; 4], &[u8])>> {
    let mut rest = png.strip_prefix(PNG_SIGNATURE)?;
    let mut chunks = Vec::new();
    loop {
        let len = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize;
        let name: [u8; 4] = rest.get(4..8)?.try_into().ok()?;
        let (chunk, after) = rest.split_at_checked(len.checked_add(12)?)?;
        chunks.push((name, chunk));
        if &name == b"IEND" {
            return Some(chunks);
        }
        rest = after;
    }
}

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// The turned PNG `new` (as the encoder wrote it) with what `old` holds beside the pixels, byte for byte and in its order, in place
/// of what the encoder made up (it adds an sRGB mark and a resolution of its own).
///
/// WHY not WIC's own copy of the metadata, as for TIFF: it rewrites a text it does not know as XMP.
fn png_with_parts(old: &[u8], new: &[u8]) -> anyhow::Result<Vec<u8>> {
    let damaged = || anyhow::Error::from(windows::core::Error::from_hresult(WINCODEC_ERR_BADIMAGE));
    let (old, new) = (png_chunks(old).ok_or_else(damaged)?, png_chunks(new).ok_or_else(damaged)?);
    // (IHDR's data starts at 8: width, height, bits, color type)
    let colors = |chunks: &[([u8; 4], &[u8])]| chunks.first().and_then(|(_, ihdr)| Some((*ihdr.get(16)?, *ihdr.get(17)?)));
    let (was, is) = (colors(&old).ok_or_else(damaged)?, colors(&new).ok_or_else(damaged)?);
    let has = |name: &[u8; 4]| old.iter().any(|(n, _)| n == name);
    // (gray with transparency comes back as RGB or with a palette: the profile of a gray picture does not fit those)
    if has(b"iCCP") && (was.1 & 2 == 0) != (is.1 & 2 == 0) {
        return Err(not_as_it_is());
    }
    let kept = |name: &[u8; 4]| match name {
        b"IHDR" | b"PLTE" | b"tRNS" | b"IDAT" | b"IEND" => false,
        b"cHRM" | b"gAMA" | b"iCCP" | b"sRGB" | b"cICP" | b"mDCV" | b"cLLI" | b"sPLT" | b"tIME" => true,
        b"sBIT" | b"bKGD" => was == is,
        // (the PNG specification: a small fourth letter is a chunk that may be copied to a changed picture)
        _ => name[3].is_ascii_lowercase(),
    };
    let first = |name: &[u8; 4]| old.iter().position(|(n, _)| n == name);
    let pixels = first(b"IDAT").ok_or_else(damaged)?;
    let palette = first(b"PLTE").unwrap_or(pixels).min(pixels);

    let mut out = PNG_SIGNATURE.to_vec();
    let put_old = |out: &mut Vec<u8>, part: std::ops::Range<usize>| {
        for (name, chunk) in &old[part] {
            if name == b"pHYs" && chunk.len() == 21 {
                // the resolution across is the one down now: x (4 bytes), y (4), unit, then the checksum of name and data
                let mut turned = chunk.to_vec();
                turned[8..12].copy_from_slice(&chunk[12..16]);
                turned[12..16].copy_from_slice(&chunk[8..12]);
                let sum = crc32fast::hash(&turned[4..17]);
                turned[17..].copy_from_slice(&sum.to_be_bytes());
                out.extend_from_slice(&turned);
            } else if kept(name) {
                out.extend_from_slice(chunk);
            }
        }
    };
    let put_new = |out: &mut Vec<u8>, names: &[&[u8; 4]]| new.iter().filter(|(n, _)| names.contains(&n)).for_each(|(_, chunk)| out.extend_from_slice(chunk));
    put_new(&mut out, &[b"IHDR"]);
    put_old(&mut out, 0..palette);
    put_new(&mut out, &[b"PLTE", b"tRNS"]);
    put_old(&mut out, palette..pixels);
    put_new(&mut out, &[b"IDAT"]);
    put_old(&mut out, pixels..old.len());
    put_new(&mut out, &[b"IEND"]);
    Ok(out)
}

/// Width and height of the picture at `path`, as Windows reads it.
fn size_on_disk(path: &Path) -> anyhow::Result<(u32, u32)> {
    let name = long_path(path);
    let (mut w, mut h) = (0, 0);
    unsafe {
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let dec = f.CreateDecoderFromFilename(PCWSTR(name.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnLoad)?;
        dec.GetFrame(0)?.GetSize(&mut w, &mut h)?;
    }
    Ok((w, h))
}

/// A failed swap can leave the only copy of a picture beside the original (#5327).
/// Reserve a new name each time, short enough even when the picture's own name is at the limit.
fn rotation_file(path: &Path) -> std::io::Result<PathBuf> {
    for n in 1u64.. {
        let tmp = path.with_file_name(format!(".rf-rotate-{}-{n}.tmp", std::process::id()));
        match std::fs::File::create_new(&tmp) {
            Ok(_) => return Ok(tmp),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists || tmp.is_dir() => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!("the loop over names only ends by returning")
}

/// WHY more than the pixels: only they were written back, so a turn lost the color profile (the colors changed on screen), the
/// description and author, a PNG's texts (an AI picture's prompt or workflow) and a TIFF's Photoshop layers, with no way back.
fn rotate_pixels(path: &Path, clockwise: bool) -> anyhow::Result<()> {
    let tmp = rotation_file(path)?;
    let res = (|| -> anyhow::Result<(Vec<u8>, Option<u16>, (u32, u32))> {
        unsafe {
            let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            // (the `\\?\` form here and below: past 260 characters a plain path is not found, and the temporary name is longer still)
            let src = long_path(path);
            let dec = f.CreateDecoderFromFilename(PCWSTR(src.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnLoad)?;
            anyhow::ensure!(dec.GetFrameCount()? == 1, several_pictures());
            let container = dec.GetContainerFormat()?;
            let frame = dec.GetFrame(0)?;
            let (png, tiff) = (container == GUID_ContainerFormatPng, container == GUID_ContainerFormatTiff);
            let old_png = if png { std::fs::read(path)? } else { Vec::new() };
            // (WIC sees the first picture of an animated PNG only)
            anyhow::ensure!(!png_chunks(&old_png).is_some_and(|c| c.iter().any(|(n, _)| n == b"acTL")), several_pictures());
            let extra = if tiff { tiff_can_be_kept(&frame)? } else { None };
            // The orientation these two keep is applied to the turned pixels. A mirrored one turns them the other way.
            let mirrored = (png || tiff) && matches!(metadata(&frame, "System.Photo.Orientation"), Ok(Some(Some(2 | 4 | 5 | 7))));
            let clockwise = clockwise != mirrored;
            // The picture is decoded into memory once before it is turned (issue 1420: a 25 MB PNG took tens of minutes). Turned by
            // 90 degrees, the rotator asks its source for columns, and a PNG decoder can only go forward through its rows: each strip
            // decoded the picture again from the top, so the time grew far faster than the picture (measured: 1000x750 5.5 s,
            // 2000x1500 43 s, 3000x2250 146 s). From memory any part is at hand at once.
            let pixels = f.CreateBitmapFromSource(&frame, WICBitmapCacheOnLoad)?;
            let rot = f.CreateBitmapFlipRotator()?;
            rot.Initialize(&pixels, if clockwise { WICBitmapTransformRotate90 } else { WICBitmapTransformRotate270 })?;
            let (mut w, mut h) = (0u32, 0u32);
            rot.GetSize(&mut w, &mut h)?;
            let format = frame.GetPixelFormat()?;
            let premultiplied = without_premultiplied(format).filter(|_| extra == Some(1));
            let format = premultiplied.map_or(format, |(plain, _)| plain);
            let (mut dx, mut dy) = (0f64, 0f64);
            let _ = frame.GetResolution(&mut dx, &mut dy);

            let stream = f.CreateStream()?;
            let tw = long_path(&tmp);
            stream.InitializeFromFilename(PCWSTR(tw.as_ptr()), GENERIC_WRITE.0)?;
            let enc = f.CreateEncoder(&container, std::ptr::null())?;
            enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let mut fe = None;
            let mut props = None;
            enc.CreateNewFrame(&mut fe, &mut props)?;
            let fe = fe.ok_or_else(|| anyhow::anyhow!("encoder frame"))?;
            // WHY ZIP when the fourth channel is one of its own: the encoder's LZW comes with a predictor, and the reader DirectLook
            // shows a TIFF with (the image crate, tiff 0.11.3) counts that by three samples a pixel instead of four. ZIP has none
            // here. This can go once that reader is right.
            if extra == Some(0) && let Some(props) = &props {
                let mut name = wide(Path::new("TiffCompressionMethod"));
                let option = PROPBAG2 { pstrName: PWSTR(name.as_mut_ptr()), ..Default::default() };
                props.Write(1, &option, &VARIANT::from(WICTiffCompressionZIP.0 as u8))?;
            }
            fe.Initialize(props.as_ref())?;
            if tiff {
                fe.cast::<IWICMetadataBlockWriter>()?.InitializeFromBlockReader(&frame.cast::<IWICMetadataBlockReader>()?)?;
                let tags = fe.GetMetadataQueryWriter()?;
                for tag in old_storage_tags() {
                    let name = wide(Path::new(&format!("/ifd/{{ushort={tag}}}")));
                    match tags.RemoveMetadataByName(PCWSTR(name.as_ptr())) {
                        Err(e) if e.code() != WINCODEC_ERR_PROPERTYNOTFOUND => return Err(e.into()),
                        _ => {}
                    }
                }
            }
            fe.SetSize(w, h)?;
            if dx > 0. && dy > 0. {
                let _ = fe.SetResolution(dy, dx);
            }
            // (the encoder answers with the nearest format it has: a 32-bit TIFF came back with 16 bits. HEIC, only here when its
            // orientation cannot be written, is compressed anew anyway)
            let mut fmt = format;
            fe.SetPixelFormat(&mut fmt)?;
            if fmt != format && container != GUID_ContainerFormatHeif {
                return Err(not_as_it_is());
            }
            if let Some((_, bytes)) = premultiplied {
                // (a row at a time: WriteSource would see the two names and convert)
                let mut row = vec![0u8; w as usize * bytes as usize];
                for y in 0..h as i32 {
                    let at = WICRect { X: 0, Y: y, Width: w as i32, Height: 1 };
                    rot.CopyPixels(&at, w * bytes, &mut row)?;
                    fe.WritePixels(1, w * bytes, &row)?;
                }
            } else {
                fe.WriteSource(&rot, std::ptr::null())?;
            }
            fe.Commit()?;
            enc.Commit()?;
            Ok((old_png, extra, (w, h)))
        }
    })()
    .and_then(|(old_png, extra, size)| {
        // (everything was released above: the new file can be read)
        let changed = !old_png.is_empty() || extra.is_some();
        if !old_png.is_empty() {
            let whole = png_with_parts(&old_png, &std::fs::read(&tmp)?)?;
            std::fs::write(&tmp, whole)?;
        }
        if let Some(extra) = extra {
            set_extra_channel(&tmp, extra)?;
        }
        // (what was changed by hand has to open again before it takes the place of the original)
        if changed && size_on_disk(&tmp)? != size {
            return Err(windows::core::Error::from_hresult(WINCODEC_ERR_BADIMAGE).into());
        }
        Ok(())
    });
    if let Err(e) = res {
        // Only this turn's unfinished file. A finished picture is handled by swap_in below.
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    // everything was released above: swap the finished file in (keeps attributes / ACLs)
    swap_in(path, &tmp, |path, tmp| {
        let (pw, tw) = (long_path(path), long_path(tmp));
        unsafe { ReplaceFileW(PCWSTR(pw.as_ptr()), PCWSTR(tw.as_ptr()), PCWSTR::null(), REPLACEFILE_IGNORE_MERGE_ERRORS, None, None) }
    })
}

/// Puts the finished `tmp` in the place of `path`. `replace` is the Windows call, a parameter so that a test can make it fail.
fn swap_in(path: &Path, tmp: &Path, replace: impl FnOnce(&Path, &Path) -> windows::core::Result<()>) -> anyhow::Result<()> {
    if let Err(e) = replace(path, tmp) {
        // ReplaceFileW can fail after the original is gone (ERROR_UNABLE_TO_MOVE_REPLACEMENT): the finished file is then the only
        // copy of the picture, so it is deleted only when the original is known to be there
        match path.try_exists() {
            Ok(true) => {
                let _ = std::fs::remove_file(tmp);
                // (the Windows error stays the source, so "still in use" can be told apart and waited out)
                if crate::fileops::in_use(e.code()) {
                    return Err(anyhow::Error::new(e).context(still_open()));
                }
                anyhow::bail!(crate::tr::tr("Resim değiştirilemedi: {error}").replace("{error}", &e.to_string()));
            }
            Ok(false) if std::fs::rename(tmp, path).is_ok() => {}
            _ => {
                // Windows' text goes to the log only: for this failure it says that the original kept its name
                log::warn!("rotate: the rotated picture stays in {}: {e}", tmp.display());
                anyhow::bail!(
                    crate::tr::tr("Resim değiştirilemedi. Döndürülmüş resim burada: {path}").replace("{path}", &tmp.display().to_string())
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{ERROR_UNABLE_TO_MOVE_REPLACEMENT, ERROR_UNABLE_TO_REMOVE_REPLACED};
    use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;

    #[test]
    fn only_formats_that_can_be_written_are_offered() {
        for yes in ["a.jpg", "a.JPEG", "a.png", "a.bmp", "a.tif", "a.gif", "a.heic"] {
            assert!(can_rotate(Path::new(yes)), "{yes}");
        }
        for no in ["a.webp", "a.ico", "a.txt", "a"] {
            assert!(!can_rotate(Path::new(no)), "{no}");
        }
    }

    #[test]
    fn orientation_cycle() {
        let mut o = 1;
        for _ in 0..4 {
            o = next_orientation(o, true);
        }
        assert_eq!(o, 1);
        assert_eq!(next_orientation(1, true), 6);
        assert_eq!(next_orientation(1, false), 8);
        assert_eq!(next_orientation(next_orientation(5, true), false), 5);
    }

    /// A folder of its own for one test, removed when the test ends, a failed one included.
    struct TestDir(PathBuf);

    impl TestDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("rf-rotate-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// ReplaceFileW can fail with the original already gone (ERROR_UNABLE_TO_MOVE_REPLACEMENT): the rotated file is then the
    /// only copy of the picture and has to end up under its name.
    #[test]
    fn failed_swap_without_original_keeps_the_picture() {
        let dir = TestDir::new("gone");
        let (p, tmp) = (dir.0.join("t.bmp"), dir.0.join("t.bmp.rf-rotate.tmp"));
        std::fs::write(&p, b"original").unwrap();
        std::fs::write(&tmp, b"rotated").unwrap();
        let res = swap_in(&p, &tmp, |path, _| {
            std::fs::remove_file(path).unwrap();
            Err(ERROR_UNABLE_TO_MOVE_REPLACEMENT.to_hresult().into())
        });
        assert_eq!(std::fs::read(&p).ok().as_deref(), Some(&b"rotated"[..]), "the picture is lost");
        assert!(res.is_ok());
        assert!(!tmp.exists());
    }

    /// Any other failure leaves the original as it was, and no temporary file beside it.
    #[test]
    fn failed_swap_with_original_cleans_up() {
        let dir = TestDir::new("kept");
        let (p, tmp) = (dir.0.join("t.bmp"), dir.0.join("t.bmp.rf-rotate.tmp"));
        std::fs::write(&p, b"original").unwrap();
        std::fs::write(&tmp, b"rotated").unwrap();
        let res = swap_in(&p, &tmp, |_, _| Err(ERROR_UNABLE_TO_REMOVE_REPLACED.to_hresult().into()));
        assert!(res.is_err());
        assert_eq!(std::fs::read(&p).unwrap(), b"original");
        assert!(!tmp.exists());
    }

    /// When the rotated file cannot take the name either, it stays, and the error says where the picture is. Windows' own text is
    /// left out: for this failure it says that the original kept its name.
    #[test]
    fn failed_swap_and_rename_say_where_the_picture_is() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = TestDir::new("held");
        let (p, tmp) = (dir.0.join("t.bmp"), dir.0.join("t.bmp.rf-rotate.tmp"));
        std::fs::write(&p, b"original").unwrap();
        std::fs::write(&tmp, b"rotated").unwrap();
        // held open without FILE_SHARE_DELETE: it can be read, but not renamed
        let held = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0).open(&tmp).unwrap();
        let cause = windows::core::Error::from(ERROR_UNABLE_TO_MOVE_REPLACEMENT.to_hresult());
        let res = swap_in(&p, &tmp, |path, _| {
            std::fs::remove_file(path).unwrap();
            Err(cause.clone())
        });
        drop(held);
        let msg = res.unwrap_err().to_string();
        assert_eq!(std::fs::read(&tmp).unwrap(), b"rotated");
        assert!(msg.contains(&tmp.display().to_string()), "{msg}");
        assert!(!msg.contains(&cause.to_string()), "{msg}");
    }

    /// A swap that failed can leave the picture only in the temporary file: rotating the missing original again must not delete it.
    #[test]
    fn rotating_a_missing_original_keeps_the_temporary_file() {
        let dir = TestDir::new("retry");
        let (p, tmp) = (dir.0.join("t.bmp"), dir.0.join("t.bmp.rf-rotate.tmp"));
        std::fs::write(&tmp, b"rotated").unwrap();
        assert!(rotate(&p, true).is_err());
        assert_eq!(std::fs::read(&tmp).ok().as_deref(), Some(&b"rotated"[..]), "the picture is lost");
    }

    #[test]
    fn turning_a_picture_again_keeps_the_copy_saved_after_a_failed_swap() {
        let dir = TestDir::new("kept");
        let p = dir.0.join("t.bmp");
        let saved = dir.0.join("t.bmp.rf-rotate.tmp");
        let other = dir.0.join(format!(".rf-rotate-{}-1.tmp", std::process::id()));
        std::fs::write(&saved, b"earlier picture").unwrap();
        std::fs::write(&other, b"another turn").unwrap();
        std::fs::write(&p, b"not a picture").unwrap();
        assert!(rotate(&p, true).is_err());
        assert_eq!(std::fs::read(&saved).unwrap(), b"earlier picture");
        image::RgbImage::new(3, 2).save(&p).unwrap();
        rotate(&p, true).unwrap();
        assert_eq!(image::image_dimensions(&p).unwrap(), (2, 3));
        assert_eq!(std::fs::read(&saved).unwrap(), b"earlier picture");
        assert_eq!(std::fs::read(&other).unwrap(), b"another turn");
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 3);
    }

    /// A JPEG made with WIC: rotating changes only the orientation tag (pixels untouched).
    #[test]
    fn rotates_jpeg_by_tag() {
        use windows::Win32::Graphics::Imaging::{GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR, WICBitmapCacheOnLoad};
        ensure_com();
        let dir = std::env::temp_dir().join(format!("rf-rotate-jpg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.jpg");
        unsafe {
            let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
            let bmp = f.CreateBitmap(16, 8, &GUID_WICPixelFormat24bppBGR, WICBitmapCacheOnLoad).unwrap();
            let stream = f.CreateStream().unwrap();
            let pw = wide(&p);
            stream.InitializeFromFilename(PCWSTR(pw.as_ptr()), GENERIC_WRITE.0).unwrap();
            let enc = f.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null()).unwrap();
            enc.Initialize(&stream, WICBitmapEncoderNoCache).unwrap();
            let (mut fe, mut props) = (None, None);
            enc.CreateNewFrame(&mut fe, &mut props).unwrap();
            let fe = fe.unwrap();
            fe.Initialize(props.as_ref()).unwrap();
            fe.SetSize(16, 8).unwrap();
            let mut fmt = GUID_WICPixelFormat24bppBGR;
            fe.SetPixelFormat(&mut fmt).unwrap();
            fe.WriteSource(&bmp, std::ptr::null()).unwrap();
            fe.Commit().unwrap();
            enc.Commit().unwrap();
        }
        let orient = || unsafe {
            let w = wide(&p);
            let s: IPropertyStore =
                SHGetPropertyStoreFromParsingName(PCWSTR(w.as_ptr()), None, windows::Win32::UI::Shell::PropertiesSystem::GPS_DEFAULT).unwrap();
            s.GetValue(&PKEY_Photo_Orientation).ok().and_then(|v| u16::try_from(&v).ok()).unwrap_or(1)
        };
        rotate(&p, true).unwrap();
        assert_eq!(orient(), 6);
        rotate(&p, false).unwrap();
        rotate(&p, false).unwrap();
        assert_eq!(orient(), 8);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A camera's JPEG has the tag already: the two bytes of its value change, in either byte order, and nothing else in the file.
    #[test]
    fn a_tag_that_is_there_is_written_in_place() {
        let dir = scratch("in-place");
        let p = dir.join("t.jpg");
        let mut jpg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpg).encode_image(&image::RgbImage::new(16, 8)).unwrap();
        let photo = |tiff: &[u8], more: &[u8]| {
            let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
            out.extend_from_slice(&((tiff.len() + 8) as u16).to_be_bytes());
            out.extend_from_slice(b"Exif\0\0");
            out.extend_from_slice(tiff);
            out.extend_from_slice(more);
            out.extend_from_slice(&jpg[2..]);
            out
        };
        let big = b"MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x01\0\0\0\0\0\0";
        let little = b"II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x01\0\0\0\0\0\0\0";
        for (tiff, at) in [(big, 31), (little, 30)] {
            let was = photo(tiff, &[]);
            assert_eq!(was[at], 1);
            std::fs::write(&p, &was).unwrap();
            assert!(patch_orientation_tag(&p, true).unwrap());
            let now = std::fs::read(&p).unwrap();
            let changed: Vec<_> = (0..was.len()).filter(|&i| was[i] != now[i]).collect();
            assert_eq!((now.len(), changed, now[at]), (was.len(), vec![at], 6));
            rotate(&p, false).unwrap();
            assert!(std::fs::read(&p).unwrap() == was, "turned back, it is the same file");
        }
        // a second place for the orientation, no tag at all, a cut file, an entry past the end: not written here
        let mut xmp = vec![0xFF, 0xE1, 0, 18];
        xmp.extend_from_slice(b"tiff:Orientation");
        let mut far = big.to_vec();
        far[4..8].copy_from_slice(&[0xFF; 4]);
        for left in [photo(big, &xmp), jpg.clone(), photo(big, &[])[..20].to_vec(), photo(&far, &[]), Vec::new()] {
            std::fs::write(&p, &left).unwrap();
            assert!(!patch_orientation_tag(&p, true).unwrap());
            assert!(std::fs::read(&p).unwrap() == left);
        }
        // held by a program that forbids writing: said so, and worth another try
        std::fs::write(&p, photo(big, &[])).unwrap();
        use std::os::windows::fs::OpenOptionsExt;
        let held = std::fs::File::options().read(true).share_mode(1).open(&p).unwrap();
        assert!(is_busy(&rotate(&p, true).unwrap_err()));
        drop(held);
        rotate(&p, true).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A program that only reads a photo, and lets others delete it, keeps the tag from being written but not the file from being
    /// replaced. (The content is a BMP: Windows decodes by content, and no HEIC codec is needed to see that nothing is written anew.)
    #[test]
    fn a_heic_in_use_is_left_alone() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("rf-rotate-heic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.heic");
        image::RgbImage::new(3, 2).save_with_format(&p, image::ImageFormat::Bmp).unwrap();
        let was = std::fs::read(&p).unwrap();
        // (5: others may read and delete)
        let held = std::fs::File::options().read(true).share_mode(5).open(&p).unwrap();
        assert!(rotate(&p, true).is_err());
        drop(held);
        assert!(std::fs::read(&p).unwrap() == was);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rf-rotate-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn chunk(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut c = (data.len() as u32).to_be_bytes().to_vec();
        c.extend_from_slice(name);
        c.extend_from_slice(data);
        c.extend_from_slice(&crc32fast::hash(&c[4..]).to_be_bytes());
        c
    }

    /// `picture` as a PNG with `before` between its header and the rest, and `after` before its end.
    fn png(picture: &image::DynamicImage, before: &[Vec<u8>], after: &[Vec<u8>]) -> Vec<u8> {
        let mut plain = std::io::Cursor::new(Vec::new());
        picture.write_to(&mut plain, image::ImageFormat::Png).unwrap();
        let plain = plain.into_inner();
        // (signature 8 and IHDR 25 bytes; IEND 12)
        [&plain[..33], &before.concat(), &plain[33..plain.len() - 12], &after.concat(), &plain[plain.len() - 12..]].concat()
    }

    fn picture() -> image::DynamicImage {
        image::RgbImage::from_fn(5, 3, |x, y| image::Rgb([x as u8 * 50, y as u8 * 80, 7])).into()
    }

    #[test]
    fn a_turned_png_keeps_what_it_holds_beside_the_pixels() {
        let dir = scratch("png-parts");
        let p = dir.join("t.png");
        let resolution = |x: u32, y: u32| chunk(b"pHYs", &[&x.to_be_bytes()[..], &y.to_be_bytes(), &[1]].concat());
        // (a workflow of an AI picture can be megabytes)
        let workflow = chunk(b"tEXt", &[&b"workflow\0"[..], &vec![b'w'; 3 << 20]].concat());
        let parts = [chunk(b"iCCP", b"wide\0\0profile"), chunk(b"cHRM", &[1; 32]), workflow, chunk(b"iTXt", b"Author\0\0\0\0\0me"), chunk(b"prVt", b"own")];
        let late = [chunk(b"tIME", &[7, 234, 11, 3, 10, 0, 0]), chunk(b"zTXt", b"Note\0\0z")];
        let unsafe_to_copy = chunk(b"iDOT", &[0; 28]);
        let before = [&parts[..], &[resolution(300, 150), unsafe_to_copy]].concat();
        let first = png(&picture(), &before, &late);
        std::fs::write(&p, &first).unwrap();

        rotate(&p, true).unwrap();
        let turned = std::fs::read(&p).unwrap();
        let names = |png: &[u8]| png_chunks(png).unwrap().iter().map(|(n, _)| String::from_utf8_lossy(n).into_owned()).collect::<Vec<_>>();
        assert_eq!(names(&turned), ["IHDR", "iCCP", "cHRM", "tEXt", "iTXt", "prVt", "pHYs", "IDAT", "tIME", "zTXt", "IEND"]);
        let has = |png: &[u8], part: &[u8]| png_chunks(png).unwrap().iter().any(|(_, c)| *c == part);
        assert!(parts.iter().chain(&late).all(|part| has(&turned, part)));
        assert!(has(&turned, &resolution(150, 300)));
        assert_eq!(image::open(&p).unwrap(), picture().rotate90());

        for _ in 0..3 {
            rotate(&p, true).unwrap();
        }
        assert_eq!(image::open(&p).unwrap(), picture());
        assert!(has(&std::fs::read(&p).unwrap(), &resolution(300, 150)));
        assert_eq!(names(&std::fs::read(&p).unwrap()), names(&turned));
        // nothing is made up for a picture that has nothing
        std::fs::write(&p, png(&picture(), &[], &[])).unwrap();
        rotate(&p, false).unwrap();
        assert_eq!(names(&std::fs::read(&p).unwrap()), ["IHDR", "IDAT", "IEND"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every kind of PNG that could be turned still can, with the same pixels.
    #[test]
    fn every_kind_of_png_turns_with_its_pixels() {
        use png::{BitDepth::*, ColorType::*};
        let dir = scratch("png-kinds");
        let p = dir.join("t.png");
        for (color, depth, channels) in [
            (Grayscale, One, 1), (Grayscale, Two, 1), (Grayscale, Four, 1), (Grayscale, Eight, 1), (Grayscale, Sixteen, 1),
            (Indexed, One, 1), (Indexed, Two, 1), (Indexed, Four, 1), (Indexed, Eight, 1),
            (GrayscaleAlpha, Eight, 2), (GrayscaleAlpha, Sixteen, 2), (Rgb, Eight, 3), (Rgb, Sixteen, 3), (Rgba, Eight, 4), (Rgba, Sixteen, 4),
        ] {
            let (w, h) = (9usize, 4usize);
            let row = (w * channels * depth as usize).div_ceil(8);
            let mut e = png::Encoder::new(std::fs::File::create(&p).unwrap(), w as u32, h as u32);
            e.set_color(color);
            e.set_depth(depth);
            if color == Indexed {
                let colors = 1usize << (depth as usize).min(8);
                e.set_palette((0..colors * 3).map(|i| (i * 7) as u8).collect::<Vec<_>>());
                e.set_trns(vec![0, 128]);
            }
            let data: Vec<u8> = (0..row * h).map(|i| (i * 37 + 11) as u8).collect();
            e.write_header().unwrap().write_image_data(&data).unwrap();
            let was = image::open(&p).unwrap().to_rgba16();
            rotate(&p, true).unwrap_or_else(|e| panic!("{color:?} {depth:?}: {e}"));
            assert_eq!(image::open(&p).unwrap().to_rgba16(), image::imageops::rotate90(&was), "{color:?} {depth:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_picture_that_would_lose_something_is_left_alone() {
        let dir = scratch("left-alone");
        let gray = image::DynamicImage::from(image::GrayAlphaImage::from_pixel(3, 2, image::LumaA([9, 8])));
        let rgb = [1u8; 5 * 3 * 3];
        let whole = png(&picture(), &[], &[]);
        for (name, bytes) in [
            ("animated.png", png(&picture(), &[chunk(b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0])], &[])),
            ("gray-profile.png", png(&gray, &[chunk(b"iCCP", b"gray\0\0profile")], &[])),
            ("cut-off.png", whole[..whole.len() - 20].to_vec()),
            ("layers.tif", tiff(3, 8, &rgb, &[(37724, 7, b"Adobe Photoshop Document Data Block\0".to_vec())])),
            ("float.tif", tiff(3, 32, &[0; 5 * 3 * 12], &[(339, 3, [3u16, 3, 3].iter().flat_map(|v| v.to_le_bytes()).collect())])),
            ("gray-mask.tif", tiff(2, 8, &[1; 5 * 3 * 2], &[(338, 3, vec![0, 0])])),
            ("masks.tif", tiff(5, 8, &[1; 5 * 3 * 5], &[(338, 3, vec![0, 0, 0, 0])])),
            ("lab.tif", tiff(3, 8, &rgb, &[(262, 3, vec![8, 0])])),
            ("gray-profile.tif", tiff(2, 8, &[1; 5 * 3 * 2], &[(338, 3, vec![2, 0]), (34675, 7, b"the color profile ".to_vec())])),
            ("another-picture.tif", with_inner_picture(0)),
            ("cut-off.tif", tiff(3, 8, &rgb, &[])[..60].to_vec()),
        ] {
            let p = dir.join(name);
            std::fs::write(&p, &bytes).unwrap();
            assert!(rotate(&p, true).is_err(), "{name}");
            assert!(std::fs::read(&p).unwrap() == bytes, "{name}");
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 11, "no .rf-rotate.tmp stays");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A 5×3 TIFF, not compressed: RGB (gray with one channel) of `bits` a channel, and `more` tags as (tag, type, value).
    fn tiff(channels: u16, bits: u16, pixels: &[u8], more: &[(u16, u16, Vec<u8>)]) -> Vec<u8> {
        let short = |v: u16| v.to_le_bytes().to_vec();
        let long = |v: usize| (v as u32).to_le_bytes().to_vec();
        let mut tags = std::collections::BTreeMap::from([
            (256, (3, short(5))), (257, (3, short(3))), (258, (3, short(bits).repeat(channels as usize))), (259, (3, short(1))),
            (262, (3, short(if channels < 3 { 1 } else { 2 }))), (273, (4, long(8))), (277, (3, short(channels))), (278, (3, short(3))),
            (279, (4, long(pixels.len()))),
        ]);
        tags.extend(more.iter().map(|(tag, kind, value)| (*tag, (*kind, value.clone()))));
        let directory = 8 + pixels.len().next_multiple_of(2);
        let mut out = [&b"II*\0"[..], &long(directory), pixels].concat();
        out.resize(directory, 0);
        out.extend_from_slice(&short(tags.len() as u16));
        let mut far = Vec::new();
        let values = directory + 2 + tags.len() * 12 + 4;
        for (tag, (kind, value)) in &tags {
            let size = match kind { 3 => 2, 4 => 4, _ => 1 };
            out.extend_from_slice(&[short(*tag), short(*kind), long(value.len() / size)].concat());
            let mut here = value.clone();
            if value.len() > 4 {
                here = long(values + far.len());
                far.extend_from_slice(value);
                far.resize(far.len().next_multiple_of(2), 0);
            }
            here.resize(4, 0);
            out.extend_from_slice(&here);
        }
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&far);
        out
    }

    /// A 5×3 TIFF with a 1×1 picture inside it, of the kind (tag 254) `kind`.
    fn with_inner_picture(kind: u16) -> Vec<u8> {
        let tags = [(254, kind), (256, 1), (257, 1), (258, 8), (259, 1), (262, 1), (273, 8), (277, 1), (278, 1), (279, 1)];
        let entries = tags.iter().flat_map(|(tag, value)| [*tag, 3, 1, 0, *value, 0]).flat_map(u16::to_le_bytes);
        // (the pixels are followed by the inner picture's directory: how many tags, the tags, no next one)
        let pixels: Vec<u8> = (0..45).chain([0]).chain([10, 0]).chain(entries).chain([0; 4]).collect();
        tiff(3, 8, &pixels, &[(279, 4, vec![45, 0, 0, 0]), (330, 4, vec![8 + 46, 0, 0, 0])])
    }

    /// The new file has its own way to store the pixels: nothing that describes the old one stays.
    #[test]
    fn a_tiff_stored_in_another_way_turns_with_its_pixels() {
        let dir = scratch("tiff-stored");
        let p = dir.join("t.tif");
        let long = |values: [u32; 3]| values.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
        // one bit, where a 0 is white and the bits are in the order of a fax
        let white_is_zero = tiff(1, 1, &[0b01101, 0b10010, 0b00111], &[(262, 3, vec![0, 0]), (266, 3, vec![2, 0])]);
        let bits = [[1, 0, 1, 1, 0], [0, 1, 0, 0, 1], [1, 1, 1, 0, 0]];
        let scan = image::GrayImage::from_fn(5, 3, |x, y| image::Luma([255 * (1 - bits[y as usize][x as usize])]));
        // each color on its own, one after the other
        let planes = tiff(3, 8, &(0..45).collect::<Vec<u8>>(), &[(284, 3, vec![2, 0]), (273, 4, long([8, 23, 38])), (279, 4, long([15; 3]))]);
        let in_planes = image::RgbImage::from_fn(5, 3, |x, y| image::Rgb([0, 15, 30].map(|plane| plane + (y * 5 + x) as u8)));
        let in_rows = image::RgbImage::from_raw(5, 3, (0..45).collect()).unwrap();
        let jpeg_tables = tiff(3, 8, &(0..45).collect::<Vec<u8>>(), &[(347, 7, vec![0xff, 0xd8, 0xff, 0xd9, 0, 0]), (530, 3, vec![2, 0, 2, 0])]);
        for (name, file, picture) in [
            ("scan", white_is_zero, image::DynamicImage::from(scan)),
            ("planes", planes, in_planes.into()),
            ("smaller copy inside", with_inner_picture(1), in_rows.clone().into()),
            ("jpeg tables", jpeg_tables, in_rows.into()),
        ] {
            std::fs::write(&p, file).unwrap();
            rotate(&p, true).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(image::open(&p).unwrap().to_rgb8(), picture.rotate90().to_rgb8(), "{name}");
            let new = std::fs::read(&p).unwrap();
            let directory = u32::from_le_bytes(new[4..8].try_into().unwrap()) as usize;
            let tags = new[directory + 2..].chunks(12).take(new[directory] as usize).map(|e| u16::from_le_bytes([e[0], e[1]]));
            let left: Vec<u16> = tags.filter(|t| old_storage_tags().chain([266, 322, 323, 324, 325]).any(|old| old == *t)).collect();
            assert!(left.is_empty(), "{name}: {left:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_turned_tiff_keeps_its_profile_and_descriptions() {
        let dir = scratch("tiff");
        let p = dir.join("t.tif");
        let texts: [(u16, u16, &[u8]); 5] =
            [(270, 2, b"the description\0"), (315, 2, b"the author\0"), (34675, 7, b"the color profile "), (34377, 7, b"8BIM\x0f\xa0\0\0\0\0\0\x08resource"), (65001, 2, b"a tag of a program\0")];
        // (what the fourth channel is: plain transparency, transparency already in the colors, a channel of its own)
        let extra = |what: u16| vec![(338u16, 3u16, what.to_le_bytes().to_vec())];
        let more: Vec<_> = texts.iter().map(|(t, k, v)| (*t, *k, v.to_vec())).collect();
        for (channels, bits, tags) in [(3u16, 8u16, vec![]), (1, 16, vec![]), (3, 16, vec![]), (4, 8, extra(2)), (4, 16, extra(2)), (4, 8, extra(1)),
            (4, 16, extra(1)), (4, 8, extra(0)), (4, 16, extra(0))] {
            let pixels: Vec<u8> = (0..15 * channels as usize * bits as usize / 8).map(|i| (i * 5) as u8).collect();
            std::fs::write(&p, tiff(channels, bits, &pixels, &[more.clone(), tags.clone()].concat())).unwrap();
            let was = image::open(&p).unwrap().to_rgba16();
            rotate(&p, true).unwrap();
            let read = || std::fs::read(&p).unwrap();
            let has = |file: &[u8], part: &[u8]| file.windows(part.len()).any(|w| w == part);
            let kept = |file: &[u8]| {
                texts.iter().all(|(_, _, v)| has(file, v)) && tags.iter().all(|(_, _, v)| has(file, &[&[0x52, 1, 3, 0, 1, 0, 0, 0][..], v].concat()))
            };
            assert!(kept(&read()), "{channels} channels, {bits} bits");
            assert_eq!(image::open(&p).unwrap().to_rgba16(), image::imageops::rotate90(&was), "{channels} channels, {bits} bits");
            for _ in 0..3 {
                rotate(&p, true).unwrap();
            }
            assert!(kept(&read()));
            assert_eq!(image::open(&p).unwrap().to_rgba16(), was, "{channels} channels, {bits} bits");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The preview pane turns a TIFF by its orientation too: whatever that is, a turn to the right is one to the right there.
    #[test]
    fn a_tiff_with_an_orientation_turns_the_right_way() {
        let dir = scratch("tiff-orientation");
        let p = dir.join("t.tif");
        let pixels: Vec<u8> = (0..15).flat_map(|i| [i * 16, 255 - i * 16, i * 7]).collect();
        let shown = || {
            let b = crate::pane_picture::decode(&p, 5).unwrap();
            image::RgbaImage::from_raw(b.width as u32, b.height as u32, b.data).unwrap()
        };
        for orientation in 1..=8u16 {
            std::fs::write(&p, tiff(3, 8, &pixels, &[(274, 3, orientation.to_le_bytes().to_vec())])).unwrap();
            let was = shown();
            rotate(&p, true).unwrap();
            assert_eq!(shown(), image::imageops::rotate90(&was), "orientation {orientation}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A 3×2 BMP rotated clockwise becomes 2×3 with the pixels moved, written in place.
    #[test]
    fn rotates_bmp_pixels() {
        let dir = std::env::temp_dir().join(format!("rf-rotate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.bmp");
        // 24-bit BMP, 3×2, bottom-up rows padded to 4 bytes; top-left pixel red, rest white
        let (w, h) = (3u32, 2u32);
        let row = ((w * 3 + 3) / 4) * 4;
        let mut px = vec![255u8; (row * h) as usize];
        // top row is stored last (bottom-up); first pixel BGR = red
        let top = (row * (h - 1)) as usize;
        px[top..top + 3].copy_from_slice(&[0, 0, 255]);
        let mut f = Vec::new();
        f.extend_from_slice(b"BM");
        f.extend_from_slice(&(54 + px.len() as u32).to_le_bytes());
        f.extend_from_slice(&[0; 4]);
        f.extend_from_slice(&54u32.to_le_bytes());
        f.extend_from_slice(&40u32.to_le_bytes());
        f.extend_from_slice(&(w as i32).to_le_bytes());
        f.extend_from_slice(&(h as i32).to_le_bytes());
        f.extend_from_slice(&1u16.to_le_bytes());
        f.extend_from_slice(&24u16.to_le_bytes());
        f.extend_from_slice(&[0; 24]);
        f.extend_from_slice(&px);
        std::fs::write(&p, &f).unwrap();

        rotate(&p, true).unwrap();
        let out = std::fs::read(&p).unwrap();
        let ow = i32::from_le_bytes(out[18..22].try_into().unwrap());
        let oh = i32::from_le_bytes(out[22..26].try_into().unwrap()).abs();
        assert_eq!((ow, oh), (2, 3));
        assert!(!dir.join("t.bmp.rf-rotate.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The picture's own path past 260 characters, and one short of it whose temporary file is past it.
    #[test]
    fn pictures_past_260_characters_are_turned() {
        let base = std::env::temp_dir().join(format!("rf-rotate-long-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let folder = base.join("a".repeat(120));
        let deep = folder.join("b".repeat(120));
        std::fs::create_dir_all(&deep).unwrap();
        let short_of_it = folder.join(format!("{}.png", "c".repeat(250 - folder.as_os_str().len())));
        let mut turned = Vec::new();
        for p in [deep.join("t.png"), deep.join("t.tif"), short_of_it] {
            image::RgbImage::new(3, 2).save(&p).unwrap();
            let done = rotate(&p, true).map_err(|e| format!("{e:#}"));
            turned.push((done, image::image_dimensions(&p).ok()));
        }
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(turned, [(Ok(()), Some((2, 3))), (Ok(()), Some((2, 3))), (Ok(()), Some((2, 3)))]);
    }
}
