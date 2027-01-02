//! A Photoshop file's picture (PSD, PSB) for the list's tiles and the preview pane, read from the file itself and not
//! from the shell: Windows has no thumbnail provider for Photoshop files, so without one installed (Adobe Bridge's,
//! SageThumbs …) the shell gives only the type icon.
//!
//! Two pictures are in every file Photoshop writes:
//! - the merged image (the "image data" section at the end of the file): the whole document flattened, at full size.
//!   Only the rows that are needed are read: with RLE compression every row's length is listed before the data, so a
//!   row can be found without reading the ones before it, and a 2 GB poster costs a few MB of reads for a 1280 px picture.
//!   Rows that lie close together come a megabyte at a time: one by one, a 4K picture took 2160 reads and most of the wait.
//!   It is not there when the file was saved without "Maximize compatibility" (then it is blank): resource 1057 says so.
//! - a small JPEG thumbnail (resource 1036, at most 160 px), used when the merged image can't be read (no real merged
//!   data, a colour mode or depth not handled here).
//!
//! Layout as in Adobe's "Photoshop File Formats Specification" (PSB: version 2, 8-byte section lengths and 4-byte row
//! lengths). Not drawn: alpha (the merged image is already matted on white, as Photoshop shows it), Lab, indexed,
//! bitmap, 32-bit; those take the JPEG thumbnail.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use image::RgbaImage;

use crate::thumbs::Bgra;

mod matrix;

/// How much of the merged image is read at a time while the rows needed lie close together.
const PIECE: usize = 1 << 20;
/// How far apart (bytes, on average) they may lie for that. Farther apart, as in a huge poster, each is read by itself.
const CLOSE: u64 = 128 << 10;
/// Most bytes of the image resources section read (they hold the thumbnail; a few hundred KB in practice, more with
/// big ICC profiles or paths).
const RESOURCES_MAX: u64 = 64 << 20;
/// Largest width × height accepted (PSB allows 300 000 × 300 000).
const PIXELS_MAX: u64 = 300_000 * 300_000;
/// Largest width and height each (the PSB format's own limit). Every buffer below is sized from the header's numbers before
/// any data is read, so a header of a few bytes asking for more ended the whole program (reported privately).
const SIDE_MAX: u32 = 300_000;
/// Most channels a file may have (Photoshop's own limit).
const CHANNELS_MAX: u16 = 56;

pub fn handles(path: &Path) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    matches!(ext.as_str(), "psd" | "psb" | "pdd")
}

/// The file's picture, its long side at most `size` (never enlarged); `None` when it has none that can be read.
pub fn thumbnail(path: &Path, size: u32) -> Option<Bgra> {
    let file = File::open(path).ok()?;
    let img = read(file, size.max(16))?;
    Some(crate::look::decode::bgra_within(img, size.max(16)))
}

struct Header {
    psb: bool,
    channels: u16,
    height: u32,
    width: u32,
    depth: u16,
    mode: u16,
}

fn be16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn read_u32(r: &mut impl Read) -> Option<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b).ok()?;
    Some(u32::from_be_bytes(b))
}

fn read_u64(r: &mut impl Read) -> Option<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b).ok()?;
    Some(u64::from_be_bytes(b))
}

/// The file's first 26 bytes; `None` when they are not a Photoshop file's, or ask for more than the format allows.
fn header(h: &[u8; 26]) -> Option<Header> {
    if &h[0..4] != b"8BPS" {
        return None;
    }
    let version = be16(&h[4..6]);
    if version != 1 && version != 2 {
        return None;
    }
    let hd = Header { psb: version == 2, channels: be16(&h[12..14]), height: be32(&h[14..18]), width: be32(&h[18..22]), depth: be16(&h[22..24]), mode: be16(&h[24..26]) };
    let fits = hd.width != 0 && hd.height != 0 && hd.width <= SIDE_MAX && hd.height <= SIDE_MAX && hd.channels <= CHANNELS_MAX && hd.width as u64 * hd.height as u64 <= PIXELS_MAX;
    fits.then_some(hd)
}

/// Most bytes a whole picture may take as RGBA (what the image crate allows one picture).
const WHOLE_MAX: u64 = 512 << 20;

/// Windows' own print profile, for the CMYK files that carry none of their own (or one Windows cannot use): Photoshop shows those in
/// its print colours too, and without any profile green ink came out as a neon green (issue 8377).
fn print_profile() -> Option<&'static [u8]> {
    static PROFILE: std::sync::OnceLock<Option<Vec<u8>>> = std::sync::OnceLock::new();
    PROFILE
        .get_or_init(|| {
            let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
            std::fs::read(Path::new(&windows).join("System32/spool/drivers/color/RSWOP.icm")).ok()
        })
        .as_deref()
}

/// The merged image at its full size, its transparency with it, out of the whole file's bytes (DirectLook, the converter).
///
/// The `psd` crate did this before. It cut the file up by the lengths it found there without asking whether they fit, so a damaged
/// file of 34 bytes ended the program (reported privately). Here every length is checked, and the layers are not read at all.
pub fn whole(b: &[u8]) -> Option<RgbaImage> {
    let hd = header(b.first_chunk()?)?;
    let bytes = match hd.depth {
        8 => 1usize,
        16 => 2,
        _ => return None,
    };
    // the planes read, and whether the last of them is the transparency (a fourth one in an RGB file)
    let (planes, alpha) = match (hd.mode, hd.channels) {
        (1, c) if c >= 1 => (1usize, false),
        (3, 4) => (4, true),
        (3, c) if c >= 3 => (3, false),
        (4, c) if c >= 4 => (4, false),
        _ => return None,
    };
    if hd.width as u64 * hd.height as u64 * 4 > WHOLE_MAX {
        return None;
    }
    let (w, h) = (hd.width as usize, hd.height as usize);
    // past the colour mode data, the image resources, and the layers and masks
    let mut rest = &b[26..];
    let mut profile = None;
    for (part, wide) in [false, false, hd.psb].into_iter().enumerate() {
        let len = if wide { u64::from_be_bytes(*rest.first_chunk()?) } else { u32::from_be_bytes(*rest.first_chunk()?) as u64 };
        let from = if wide { 8 } else { 4 };
        let (body, after) = rest.get(from..)?.split_at_checked(usize::try_from(len).ok()?)?;
        if part == 1 && hd.mode == 4 {
            profile = resources(body).profile.filter(|icc| &icc[16..20] == b"CMYK");
        }
        rest = after;
    }
    let compression = be16(rest.first_chunk::<2>()?);
    let data = &rest[2..];
    let row_bytes = w * bytes;
    let mut lens = Vec::new();
    let mut at = 0usize;
    if compression == 1 {
        let entry = if hd.psb { 4 } else { 2 };
        // (every channel's rows are listed, the ones not read too)
        at = (hd.channels as usize).checked_mul(h)?.checked_mul(entry)?;
        let table = data.get(..at)?;
        lens = table.chunks_exact(entry).take(planes * h).map(|e| if entry == 4 { be32(e) as usize } else { be16(e) as usize }).collect();
    } else if compression != 0 || data.len() < planes * h * row_bytes {
        return None;
    }
    let mut out = vec![255u8; w * h * 4];
    let mut row = vec![0u8; row_bytes];
    for p in 0..planes {
        for y in 0..h {
            let len = if compression == 1 { lens[p * h + y] } else { row_bytes };
            let packed = data.get(at..at.checked_add(len)?)?;
            at += len;
            if compression == 1 {
                unpack_bits(packed, &mut row)?;
            } else {
                row.copy_from_slice(packed);
            }
            // (the high byte of a 16-bit sample comes first)
            for (px, v) in out[y * w * 4..(y + 1) * w * 4].chunks_exact_mut(4).zip(row.chunks_exact(bytes)) {
                px[p] = v[0];
            }
        }
    }
    // the print colours, as in [`merged`] (issue 8377): 255 is no ink in the file, 0 for Windows
    if hd.mode == 4 {
        out.iter_mut().for_each(|v| *v = 255 - *v);
        let convert = |icc: &[u8]| crate::pane_picture::profile_to_srgb(icc, hd.width, hd.height, &out, 8);
        if let Some(rgba) = profile.as_deref().and_then(convert).or_else(|| print_profile().and_then(convert)) {
            return RgbaImage::from_raw(hd.width, hd.height, rgba);
        }
        out.iter_mut().for_each(|v| *v = 255 - *v);
    }
    for px in out.chunks_exact_mut(4) {
        if planes == 1 {
            px[1] = px[0];
            px[2] = px[0];
        } else if planes == 4 && !alpha {
            // CMYK is stored inverted (255 = no ink)
            let k = px[3] as u32;
            for c in &mut px[..3] {
                *c = (*c as u32 * k / 255) as u8;
            }
            px[3] = 255;
        }
    }
    RgbaImage::from_raw(hd.width, hd.height, out)
}

fn read(file: File, size: u32) -> Option<RgbaImage> {
    let mut r = BufReader::with_capacity(64 << 10, file);
    let mut h = [0u8; 26];
    r.read_exact(&mut h).ok()?;
    let hd = header(&h)?;
    // colour mode data
    let len = read_u32(&mut r)? as i64;
    r.seek_relative(len).ok()?;
    // image resources
    let len = read_u32(&mut r)? as u64;
    let res = if len <= RESOURCES_MAX {
        let mut v = vec![0u8; len as usize];
        r.read_exact(&mut v).ok()?;
        Some(v)
    } else {
        r.seek_relative(len as i64).ok()?;
        None
    };
    let res = res.as_deref().map(resources).unwrap_or_default();
    // layer and mask information
    let len = if hd.psb { read_u64(&mut r)? } else { read_u32(&mut r)? as u64 };
    r.seek_relative(i64::try_from(len).ok()?).ok()?;
    if res.merged != Some(false) {
        let start = r.stream_position().ok()?;
        if let Some(img) = merged(r.get_mut(), start, &hd, size, res.profile.as_deref()) {
            return Some(img);
        }
    }
    res.thumbnail
}

#[derive(Default)]
struct Resources {
    /// Resource 1057's hasRealMergedData; `None` when the file has no version info.
    merged: Option<bool>,
    thumbnail: Option<RgbaImage>,
    profile: Option<Vec<u8>>,
}

fn resources(mut b: &[u8]) -> Resources {
    let mut out = Resources::default();
    let mut untagged = false;
    while b.len() >= 12 && &b[0..4] == b"8BIM" {
        let id = be16(&b[4..6]);
        // Pascal string name, padded to an even length (length byte included)
        let name_len = b[6] as usize;
        let mut at = 6 + ((name_len + 2) & !1);
        if b.len() < at + 4 {
            break;
        }
        let size = be32(&b[at..at + 4]) as usize;
        at += 4;
        let Some(data) = b.get(at..at + size) else { break };
        match id {
            1039 if (128..=4 << 20).contains(&size) && matches!(&data[16..20], b"RGB " | b"CMYK") => out.profile = Some(data.to_vec()),
            1041 => untagged = data.first() == Some(&1),
            1057 if data.len() >= 5 => out.merged = Some(data[4] != 0),
            1036 | 1033 => {
                if let Some(img) = thumbnail_resource(data, id == 1033) {
                    out.thumbnail = Some(img);
                }
            }
            _ => {}
        }
        let next = at + ((size + 1) & !1);
        b = b.get(next..).unwrap_or(&[]);
    }
    // Photoshop's "don't tag" flag overrides the profile regardless of resource order.
    if untagged {
        out.profile = None;
    }
    out
}

/// Resource 1036 (1033: the same in Photoshop 4, its JPEG in BGR order): a 28-byte header, then a JFIF JPEG.
fn thumbnail_resource(d: &[u8], bgr: bool) -> Option<RgbaImage> {
    if d.len() < 28 || be32(&d[0..4]) != 1 {
        return None;
    }
    let mut img = image::load_from_memory_with_format(&d[28..], image::ImageFormat::Jpeg).ok()?.to_rgba8();
    if bgr {
        for px in img.pixels_mut() {
            px.0.swap(0, 2);
        }
    }
    Some(img)
}

// An 8-bit step spans 257 values. Taking only the high byte biases shadows and highlights (#2171).
fn to_byte(value: u16) -> u8 {
    ((u32::from(value) + 128) / 257) as u8
}

/// The rows of the merged image, out of a piece of the file that holds several of them.
struct Rows<'a> {
    file: &'a mut File,
    /// The file's end.
    end: u64,
    /// How much is read at a time (a longer row is read whole).
    ahead: usize,
    piece: Vec<u8>,
    /// Where the piece starts in the file.
    from: u64,
}

impl Rows<'_> {
    /// `None` when the file ends before the row does.
    fn get(&mut self, at: u64, len: usize) -> Option<&[u8]> {
        if at < self.from || at.saturating_add(len as u64) > self.from + self.piece.len() as u64 {
            let left = self.end.saturating_sub(at);
            if len as u64 > left {
                return None;
            }
            self.piece.resize((self.ahead.max(len) as u64).min(left) as usize, 0);
            self.from = at;
            self.file.seek(SeekFrom::Start(at)).ok()?;
            self.file.read_exact(&mut self.piece).ok()?;
        }
        let a = (at - self.from) as usize;
        self.piece.get(a..a + len)
    }
}

/// The merged image, sampled down to about twice `size` (then resized smoothly to `size` by the caller).
fn merged(f: &mut File, start: u64, hd: &Header, size: u32, profile: Option<&[u8]>) -> Option<RgbaImage> {
    let bytes = match hd.depth {
        8 => 1usize,
        16 => 2,
        _ => return None,
    };
    let planes: usize = match (hd.mode, hd.channels) {
        (1, c) if c >= 1 => 1, // grayscale
        (3, c) if c >= 3 => 3, // RGB
        (4, c) if c >= 4 => 4, // CMYK
        _ => return None,
    };
    let (w, h) = (hd.width as usize, hd.height as usize);
    let step = (w.max(h) / (size as usize * 2)).max(1);
    // For high precision pane renders keep the original aspect ratio up to
    // the last fit. Limit extra row reads on very large and very tall files.
    let detailed = hd.mode == 3 && bytes == 2 && (320..=2048).contains(&size)
        && w.max(h) > 2048 && w.max(h) <= 8192 && profile.is_some_and(matrix::supported);
    let (ow, oh) = if detailed {
        let long = w.max(h);
        let fit = |n: usize| ((n * 2048 + long / 2) / long).max(1);
        (fit(w), fit(h))
    } else {
        (w.div_ceil(step), h.div_ceil(step))
    };
    let row_bytes = w * bytes;

    f.seek(SeekFrom::Start(start)).ok()?;
    let mut c = [0u8; 2];
    f.read_exact(&mut c).ok()?;
    let compression = be16(&c);
    let data_at = start + 2;
    let channels = hd.channels as usize;
    // (nothing read below can be longer than what is left of the file)
    let left = f.metadata().ok()?.len().saturating_sub(data_at);
    // where each (plane, row) starts and how long it is
    let rows: Box<dyn Fn(usize, usize) -> (u64, usize)> = match compression {
        0 => Box::new(move |p, y| (data_at + ((p * h + y) * row_bytes) as u64, row_bytes)),
        1 => {
            let entry = if hd.psb { 4 } else { 2 };
            let count = channels.checked_mul(h)?;
            let table_len = count.checked_mul(entry)?;
            if table_len as u64 > left {
                return None;
            }
            let mut table = vec![0u8; table_len];
            let mut br = BufReader::with_capacity(256 << 10, &mut *f);
            br.read_exact(&mut table).ok()?;
            let lens: Vec<u32> = table.chunks_exact(entry).map(|e| if entry == 4 { be32(e) } else { be16(e) as u32 }).collect();
            let mut offsets = Vec::with_capacity(planes * h);
            let mut at = data_at + table.len() as u64;
            for &l in lens.iter().take(planes * h) {
                offsets.push(at);
                at += l as u64;
            }
            Box::new(move |p, y| (offsets[p * h + y], lens[p * h + y] as usize))
        }
        _ => return None,
    };

    let profile = profile.filter(|icc| match &icc[16..20] {
        b"CMYK" => planes == 4,
        _ => planes == 3,
    });
    let wide = profile.is_some() && planes == 3 && bytes == 2;
    let mut out = vec![0u8; ow * oh * planes * if wide { 2 } else { 1 }];
    let mut row = vec![0u8; row_bytes];
    // The detailed path reads at most 4096 rows per plane. Keep the
    // smaller extra read budget for the ordinary sparse path.
    let samples = if wide && size >= 320 && h >= 2 * oh && (detailed || row_bytes * oh * planes <= 32 << 20) { 2 } else { 1 };
    let mut first = vec![0u16; ow];
    let (last, last_len) = rows(planes - 1, h - 1);
    let apart = (last + last_len as u64 - rows(0, 0).0) / (planes * oh * samples) as u64;
    let mut read = Rows { file: f, end: data_at + left, ahead: if apart <= CLOSE { PIECE } else { 0 }, piece: Vec::new(), from: 0 };
    for p in 0..planes {
        for oy in 0..oh {
            for r in 0..samples {
                let y = (2 * (oy * samples + r) + 1) * h / (2 * oh * samples);
                let (at, len) = rows(p, y);
                let stored = read.get(at, len)?;
                if compression == 0 {
                    row.copy_from_slice(stored);
                } else {
                    unpack_bits(stored, &mut row)?;
                }
                if samples == 2 && r == 0 {
                    for (x, v) in first.iter_mut().enumerate() {
                        *v = row_sample(&row, bytes, x, ow);
                    }
                }
            }
            for ox in 0..ow {
                let i = (oy * ow + ox) * planes + p;
                let mut value = row_sample(&row, bytes, ox, ow);
                if samples == 2 {
                    value = (u32::from(first[ox]) + u32::from(value)).div_ceil(2) as u16;
                }
                if wide {
                    out[i * 2..i * 2 + 2].copy_from_slice(&value.to_le_bytes());
                } else {
                    out[i] = if bytes == 2 { to_byte(value) } else { value as u8 };
                }
            }
        }
    }

    for icc in profile.into_iter().chain((planes == 4).then(print_profile).flatten()) {
        if wide && let Some(img) = matrix::convert(icc, &out, ow as u32, oh as u32) {
            if detailed && size < 2048 {
                let fit = |n: usize| ((n * size as usize + w.max(h) / 2) / w.max(h)).max(1) as u32;
                return Some(image::imageops::resize(&img, fit(w), fit(h), image::imageops::FilterType::CatmullRom));
            }
            return Some(img);
        }
        // CMYK without its profile came out far too vivid (issue 8377). The file has 255 for no ink, Windows 0.
        let ink: Vec<u8>;
        let (parts, bits) = if planes == 4 {
            ink = out.iter().map(|v| 255 - v).collect();
            (&ink, 8)
        } else {
            (&out, hd.depth)
        };
        if let Some(rgba) = crate::pane_picture::profile_to_srgb(icc, ow as u32, oh as u32, parts, bits) {
            return RgbaImage::from_raw(ow as u32, oh as u32, rgba);
        }
        // A damaged profile should give the same preview as an untagged image.
        if wide {
            for i in 0..out.len() / 2 {
                out[i] = to_byte(u16::from_le_bytes([out[2 * i], out[2 * i + 1]]));
            }
            out.truncate(out.len() / 2);
        }
    }
    let mut img = RgbaImage::new(ow as u32, oh as u32);
    for (px, s) in img.pixels_mut().zip(out.chunks_exact(planes)) {
        px.0 = match planes {
            1 => [s[0], s[0], s[0], 255],
            3 => [s[0], s[1], s[2], 255],
            // CMYK is stored inverted (255 = no ink): naive conversion without a profile
            _ => {
                let k = s[3] as u32;
                [(s[0] as u32 * k / 255) as u8, (s[1] as u32 * k / 255) as u8, (s[2] as u32 * k / 255) as u8, 255]
            }
        };
    }
    Some(img)
}

// Use the full horizontal footprint of each sample. Picking just its left edge
// aliases thin lines and biases the colours before the profile transform.
fn row_sample(row: &[u8], bytes: usize, x: usize, width: usize) -> u16 {
    let source = row.len() / bytes;
    if source == width {
        return if bytes == 1 { row[x] as u16 } else { be16(&row[2 * x..]) };
    }
    // A 16-bit column can straddle two output pixels. Split its weight
    // instead of rounding both boundaries before the profile transform.
    if bytes == 2 && source % width != 0 {
        let (a, b) = (x * source, (x + 1) * source);
        let (lo, hi) = (a / width, (b - 1) / width);
        let middle: u64 = row[(lo + 1) * 2..hi * 2].chunks_exact(2).map(|v| u64::from(be16(v))).sum();
        let sum = u64::from(be16(&row[2 * lo..])) * ((lo + 1) * width - a) as u64
            + middle * width as u64
            + u64::from(be16(&row[2 * hi..])) * (b - hi * width) as u64;
        return ((sum + source as u64 / 2) / source as u64) as u16;
    }
    let edge = |i| (i * source + width / 2) / width;
    let (start, end) = (edge(x), edge(x + 1));
    let span = &row[start * bytes..end * bytes];
    let sum: u64 = if bytes == 1 {
        span.iter().map(|&v| v as u64).sum()
    } else {
        span.chunks_exact(2).map(|v| be16(v) as u64).sum()
    };
    let count = (end - start) as u64;
    ((sum + count / 2) / count) as u16
}

/// PackBits: a header byte n, then n+1 literal bytes (n ≥ 0) or one byte repeated 1−n times (n < 0; −128 is a no-op).
fn unpack_bits(src: &[u8], dst: &mut [u8]) -> Option<()> {
    let (mut i, mut o) = (0usize, 0usize);
    while o < dst.len() && i < src.len() {
        let n = src[i] as i8;
        i += 1;
        if n >= 0 {
            let n = n as usize + 1;
            let s = src.get(i..i + n)?;
            let room = (dst.len() - o).min(n);
            dst[o..o + room].copy_from_slice(&s[..room]);
            i += n;
            o += room;
        } else if n != -128 {
            let n = (1 - n as isize) as usize;
            let v = *src.get(i)?;
            i += 1;
            let room = (dst.len() - o).min(n);
            dst[o..o + room].fill(v);
            o += room;
        }
    }
    (o == dst.len()).then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 2 x 1 file: the header, three empty sections, then `data`.
    fn small(mode: u16, channels: u16, depth: u16, data: &[u8]) -> Vec<u8> {
        let mut v = b"8BPS\0\x01\0\0\0\0\0\0".to_vec();
        v.extend(channels.to_be_bytes());
        v.extend(1u32.to_be_bytes());
        v.extend(2u32.to_be_bytes());
        v.extend(depth.to_be_bytes());
        v.extend(mode.to_be_bytes());
        v.extend([0; 12]);
        v.extend(data);
        v
    }

    #[test]
    fn a_whole_picture_is_read_plain_and_packed() {
        let px = |b: &[u8]| whole(b).map(|i| i.into_raw());
        assert_eq!(px(&small(3, 3, 8, &[0, 0, 1, 2, 3, 4, 5, 6])), Some(vec![1, 3, 5, 255, 2, 4, 6, 255]));
        assert_eq!(px(&small(3, 4, 8, &[0, 0, 1, 2, 3, 4, 5, 6, 7, 8])), Some(vec![1, 3, 5, 7, 2, 4, 6, 8]), "with transparency");
        assert_eq!(px(&small(1, 1, 16, &[0, 0, 9, 1, 8, 2])), Some(vec![9, 9, 9, 255, 8, 8, 8, 255]));
        // (bare paper, then all three coloured inks: a dark brown in print, black where there is no print profile)
        let inks = px(&small(4, 4, 8, &[0, 0, 255, 0, 255, 0, 255, 0, 255, 255])).unwrap();
        assert!(inks[..3].iter().all(|v| *v > 250) && inks[4..7].iter().all(|v| *v < 90) && inks[3] == 255 && inks[7] == 255, "{inks:?}");
        // rows of 3 bytes (two as they are) and 2 bytes (one repeated)
        assert_eq!(px(&small(3, 3, 8, &[0, 1, 0, 3, 0, 2, 0, 2, 1, 7, 8, 255, 4, 255, 5])), Some(vec![7, 4, 5, 255, 8, 4, 5, 255]));
    }

    #[test]
    fn a_damaged_file_is_no_picture_and_no_panic() {
        // 34 bytes whose second section says it is 4 GB long
        let mut huge = small(3, 3, 8, &[])[..30].to_vec();
        huge.extend(u32::MAX.to_be_bytes());
        assert_eq!(huge.len(), 34);
        assert!(whole(&huge).is_none());
        for good in [small(3, 3, 8, &[0, 0, 1, 2, 3, 4, 5, 6]), small(3, 3, 8, &[0, 1, 0, 3, 0, 2, 0, 2, 1, 7, 8, 255, 4, 255, 5])] {
            for end in 0..good.len() {
                assert!(whole(&good[..end]).is_none(), "cut at {end}");
            }
            for at in 0..good.len() {
                for v in [0, 1, 127, 128, 255] {
                    let mut bad = good.clone();
                    bad[at] = v;
                    let _ = whole(&bad);
                }
            }
        }
    }

    #[test]
    fn sampled_rows_keep_low_bytes_and_cover_the_last_column() {
        let row = [0, 30, 60, 100, 255];
        assert_eq!(row_sample(&row, 1, 0, 2), 30);
        assert_eq!(row_sample(&row, 1, 1, 2), 178);
        assert_eq!(row_sample(&[0, 255, 1, 1], 2, 0, 1), 256);
        assert_eq!(row_sample(&vec![255; 600_000], 2, 0, 1), 65535);
    }

    #[test]
    fn a_shared_16_bit_column_contributes_to_both_pixels() {
        let row = [0, 0, 255, 255, 0, 0];
        assert_eq!(row_sample(&row, 2, 0, 2), 21845);
        assert_eq!(row_sample(&row, 2, 1, 2), 21845);
        let white = vec![255; 600_000];
        assert_eq!(row_sample(&white, 2, 0, 7), 65535);
        assert_eq!(row_sample(&white, 2, 6, 7), 65535);
    }

    #[test]
    fn packbits() {
        // Apple's example: FE AA 02 80 00 2A FD AA 03 80 00 2A 22 F7 AA
        let src = [0xFE, 0xAA, 0x02, 0x80, 0x00, 0x2A, 0xFD, 0xAA, 0x03, 0x80, 0x00, 0x2A, 0x22, 0xF7, 0xAA];
        let want = [0xAA, 0xAA, 0xAA, 0x80, 0x00, 0x2A, 0xAA, 0xAA, 0xAA, 0xAA, 0x80, 0x00, 0x2A, 0x22, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA];
        let mut dst = [0u8; 24];
        assert!(unpack_bits(&src, &mut dst).is_some());
        assert_eq!(dst, want);
    }

    /// A 3 × 2 RGB PSD, RLE, rows written as literals.
    fn tiny_psd(merged_flag: Option<bool>) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(b"8BPS");
        v.extend_from_slice(&1u16.to_be_bytes());
        v.extend_from_slice(&[0; 6]);
        v.extend_from_slice(&3u16.to_be_bytes()); // channels
        v.extend_from_slice(&2u32.to_be_bytes()); // height
        v.extend_from_slice(&3u32.to_be_bytes()); // width
        v.extend_from_slice(&8u16.to_be_bytes());
        v.extend_from_slice(&3u16.to_be_bytes()); // RGB
        v.extend_from_slice(&0u32.to_be_bytes()); // colour mode data
        let mut res = Vec::new();
        if let Some(m) = merged_flag {
            res.extend_from_slice(b"8BIM");
            res.extend_from_slice(&1057u16.to_be_bytes());
            res.extend_from_slice(&[0, 0]); // empty name, padded
            res.extend_from_slice(&6u32.to_be_bytes());
            res.extend_from_slice(&[0, 0, 0, 1, m as u8, 0]);
        }
        v.extend_from_slice(&(res.len() as u32).to_be_bytes());
        v.extend_from_slice(&res);
        v.extend_from_slice(&0u32.to_be_bytes()); // layers
        v.extend_from_slice(&1u16.to_be_bytes()); // RLE
        let planes: [[[u8; 3]; 2]; 3] = [[[255, 0, 0], [10, 20, 30]], [[0, 255, 0], [40, 50, 60]], [[0, 0, 255], [70, 80, 90]]];
        for _ in 0..6 {
            v.extend_from_slice(&4u16.to_be_bytes());
        }
        for p in planes {
            for row in p {
                v.push(2);
                v.extend_from_slice(&row);
            }
        }
        v
    }

    fn decode(bytes: &[u8]) -> Option<RgbaImage> {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("rf-psd-test-{}-{n}", std::process::id()));
        std::fs::write(&dir, bytes).unwrap();
        let r = read(File::open(&dir).unwrap(), 512);
        let _ = std::fs::remove_file(&dir);
        r
    }

    #[test]
    fn a_header_asking_for_huge_buffers_is_refused() {
        // RGB, RLE, 8-bit; the header's numbers ask for tables of gigabytes, and the file holds a few dozen bytes
        for (channels, height, width) in [(65_535u16, 1_000_000u32, 1u32), (56, 300_000, 300_000), (3, 1, 4_000_000_000)] {
            let mut v = Vec::new();
            v.extend_from_slice(b"8BPS");
            v.extend_from_slice(&2u16.to_be_bytes());
            v.extend_from_slice(&[0; 6]);
            v.extend_from_slice(&channels.to_be_bytes());
            v.extend_from_slice(&height.to_be_bytes());
            v.extend_from_slice(&width.to_be_bytes());
            v.extend_from_slice(&8u16.to_be_bytes());
            v.extend_from_slice(&3u16.to_be_bytes());
            v.extend_from_slice(&[0; 4]); // colour mode data
            v.extend_from_slice(&[0; 4]); // image resources
            v.extend_from_slice(&[0; 8]); // layers (PSB: 8 bytes)
            v.extend_from_slice(&1u16.to_be_bytes()); // RLE
            v.extend_from_slice(&[0; 16]);
            assert!(decode(&v).is_none());
        }
    }

    #[test]
    fn merged_rgb_uses_the_profile_unless_marked_untagged() {
        let png = png::Decoder::new(std::io::Cursor::new(include_bytes!("../tests/data/linear16.png"))).read_info().unwrap();
        let icc = png.info().icc_profile.as_deref().unwrap();
        for (version, depth) in [(1u16, 8u16), (2, 16)] {
            for untagged in [false, true] {
                let mut res = b"8BIM\x04\x11\0\0\0\0\0\x01".to_vec();
                res.extend([untagged as u8, 0]);
                res.extend_from_slice(b"8BIM\x04\x0f\0\0");
                res.extend_from_slice(&(icc.len() as u32).to_be_bytes());
                res.extend_from_slice(icc);
                if icc.len() % 2 != 0 {
                    res.push(0);
                }
                let mut v = tiny_psd(None);
                v.truncate(30);
                v[4..6].copy_from_slice(&version.to_be_bytes());
                v[22..24].copy_from_slice(&depth.to_be_bytes());
                v.extend_from_slice(&(res.len() as u32).to_be_bytes());
                v.extend(res);
                v.extend(vec![0; if version == 2 { 8 } else { 4 }]); // layers
                v.extend([0, 0]); // uncompressed planes
                for sample in [128, 64, 32] {
                    for _ in 0..6 {
                        v.push(sample);
                        if depth == 16 {
                            v.push(0);
                        }
                    }
                }
                if depth == 16 {
                    // Same high byte, distinct low bytes. Truncating before a linear-to-sRGB
                    // transform would incorrectly produce black for both samples.
                    let first = v.len() - 36;
                    v[first..first + 6].copy_from_slice(&[0, 0, 0, 255, 255, 0]);
                }
                let img = decode(&v).unwrap();
                if depth == 16 && untagged {
                    assert_eq!(img.get_pixel(0, 0)[0], 0);
                    assert_eq!(img.get_pixel(1, 0)[0], 1);
                    assert_eq!(img.get_pixel(2, 0)[0], 254);
                }
                if depth == 16 && !untagged {
                    assert!(img.get_pixel(0, 0)[0] <= 2);
                    assert!(img.get_pixel(1, 0)[0].abs_diff(13) <= 2);
                }
                let px = img.get_pixel(2, 1).0;
                if untagged {
                    assert_eq!(px, [128, 64, 32, 255]);
                } else {
                    assert!(px[0].abs_diff(188) <= 2 && px[1].abs_diff(137) <= 2 && px[2].abs_diff(99) <= 2, "{px:?}");
                }
            }
        }
    }

    /// Issue 8377: Windows' own print profile (RSWOP.icm) in a CMYK file. Full cyan is a dull blue there, not the screen's (0, 255, 255).
    #[test]
    fn merged_cmyk_uses_the_profile() {
        let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let Ok(icc) = std::fs::read(Path::new(&windows).join("System32/spool/drivers/color/RSWOP.icm")) else { return };
        for (depth, tagged) in [(8u16, true), (16, true), (8, false)] {
            let mut res = Vec::new();
            if tagged {
                res.extend_from_slice(b"8BIM\x04\x0f\0\0");
                res.extend_from_slice(&(icc.len() as u32).to_be_bytes());
                res.extend_from_slice(&icc);
                res.resize(res.len().next_multiple_of(2), 0);
            }
            let mut v = small(4, 4, depth, &[]);
            v.truncate(30);
            v.extend((res.len() as u32).to_be_bytes());
            v.extend(res);
            v.extend([0; 6]); // no layers, uncompressed planes
            // full cyan, then bare paper (255: no ink)
            for part in [0u8, 255, 255, 255, 255, 255, 255, 255] {
                v.extend(std::iter::repeat_n(part, depth as usize / 8));
            }
            // (the thumbnail's way, then the full-size one)
            for img in [decode(&v).unwrap(), whole(&v).unwrap()] {
                let (cyan, paper) = (img.get_pixel(0, 0).0, img.get_pixel(1, 0).0);
                // (a file without a profile takes this same one)
                assert!(cyan[0] < 90 && (120..=200).contains(&cyan[1]) && cyan[2] > 180 && cyan[2] < 250, "{depth} {tagged}: {cyan:?}");
                assert!(paper[..3].iter().all(|c| *c > 235), "{depth} {tagged}: {paper:?}");
            }
        }
    }

    #[test]
    fn merged_rle_rgb() {
        let img = decode(&tiny_psd(Some(true))).unwrap();
        assert_eq!(img.dimensions(), (3, 2));
        assert_eq!(img.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(img.get_pixel(1, 0).0, [0, 255, 0, 255]);
        assert_eq!(img.get_pixel(2, 1).0, [30, 60, 90, 255]);
    }

    #[test]
    fn rows_are_the_same_read_alone_or_in_pieces() {
        let bytes: Vec<u8> = (0..5000u32).map(|i| (i * 7 % 251) as u8).collect();
        let path = std::env::temp_dir().join(format!("rf-psd-rows-{}", std::process::id()));
        std::fs::write(&path, &bytes).unwrap();
        let mut file = File::open(&path).unwrap();
        for ahead in [0, 64, 1000, 1 << 20] {
            let mut read = Rows { file: &mut file, end: 5000, ahead, piece: Vec::new(), from: 0 };
            // in order, longer than a piece, back again, empty, and up to the last byte
            for (at, len) in [(10, 40), (50, 40), (300, 1500), (20, 5), (4000, 0), (4990, 10)] {
                assert_eq!(read.get(at as u64, len), Some(&bytes[at..at + len]), "{at} {len} {ahead}");
                assert!(read.piece.len() <= ahead.max(1500));
            }
            assert!(read.get(4991, 10).is_none() && read.get(6000, 1).is_none() && read.get(u64::MAX, 1).is_none(), "past the end");
        }
        drop(file);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_cut_file_has_no_merged_picture() {
        let good = tiny_psd(Some(true));
        for end in 0..good.len() {
            assert!(decode(&good[..end]).is_none(), "cut at {end}");
        }
    }

    #[test]
    fn no_real_merged_data_and_no_thumbnail() {
        assert!(decode(&tiny_psd(Some(false))).is_none());
        assert!(decode(&tiny_psd(None)).is_some());
    }
}
