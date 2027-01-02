//! AVIF pictures kept as RGB with more than 8 bits a channel (issue 5334): HDR screenshots, mostly.
//!
//! WHY: AV1 stores such a picture as three full planes, green, blue and red, and says so with matrix coefficients 0. Windows'
//! picture codec (WIC) reads them wrongly: it returns the green plane alone, in the place of the red one, so the picture is red
//! and two thirds of it are gone. No correction of its colours can bring them back. The same AV1 extension asked through Media
//! Foundation hands over all three planes as they are, so those are read here. Everything else, HDR kept as YUV included, is
//! read well by WIC, which also fits its brightness to the screen, and stays with it.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::pane_picture::colour::{child, item_id, next_box, number, primary_properties};
use crate::thumbs::Bgra;

/// The boxes that describe the picture come to a few hundred bytes; the picture itself to some megabytes.
const MAX_META: u64 = 1 << 20;
const MAX_ITEM: usize = 256 << 20;
const MAX_PIXELS: u64 = 64 << 20;

/// What the file says about its main picture.
#[derive(Debug, PartialEq)]
struct Picture {
    width: u32,
    height: u32,
    twelve_bit: bool,
    primaries: u16,
    transfer: u16,
    full_range: bool,
    /// Where its AV1 data is: offset in the file and length.
    parts: Vec<(u64, usize)>,
}

/// The picture upright and in sRGB, or None for any file that WIC reads well (or that this cannot).
pub(crate) fn decode(path: &Path) -> Option<Bgra> {
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("avif")) {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let picture = describe(&read_meta(&mut file)?)?;
    let curve = curve(&picture)?;
    // (a temporal delimiter first: the item leaves it out, a decoder of streams expects it)
    let mut data = vec![0x12, 0];
    for &(offset, len) in &picture.parts {
        let start = data.len();
        file.seek(SeekFrom::Start(offset)).ok()?;
        // (as much as the file has: a length it does not have asks for no memory)
        if (&mut file).take(len as u64).read_to_end(&mut data).ok()? != len || data.len() - start != len {
            return None;
        }
    }
    let planes = match planes(&data, &picture) {
        Ok(planes) => planes,
        Err(why) => {
            log::warn!("RGB AVIF: {}: {why:#}", path.display());
            return None;
        }
    };
    Some(Bgra { width: picture.width, height: picture.height, data: to_srgb(&planes, &picture, &curve) })
}

/// The same, no larger than `size`: for the grid and the preview pane, which else ask the shell, and get the red picture.
pub(crate) fn thumbnail(path: &Path, size: u32) -> Option<Bgra> {
    decode(path).map(|b| within(b, size))
}

pub(super) fn within(mut b: Bgra, size: u32) -> Bgra {
    if b.width.max(b.height) <= size {
        return b;
    }
    for p in b.data.chunks_exact_mut(4) {
        p.swap(0, 2);
    }
    let whole = image::RgbaImage::from_raw(b.width, b.height, b.data).expect("four bytes a pixel");
    super::decode::bgra_within(whole, size)
}

fn read_meta(file: &mut std::fs::File) -> Option<Vec<u8>> {
    let mut at = 0u64;
    // ("ftyp" and "meta" are the first boxes of a still picture)
    for _ in 0..16 {
        file.seek(SeekFrom::Start(at)).ok()?;
        let mut head = [0; 8];
        file.read_exact(&mut head).ok()?;
        let len = u64::from(u32::from_be_bytes(head[..4].try_into().ok()?));
        if len < 8 {
            return None;
        }
        if &head[4..] == b"meta" {
            let mut meta = Vec::new();
            if len > MAX_META || file.take(len - 8).read_to_end(&mut meta).ok()? as u64 != len - 8 {
                return None;
            }
            return Some(meta.split_off(4.min(meta.len())));
        }
        at = at.checked_add(len)?;
    }
    None
}

/// Reads the boxes inside "meta". None unless the main picture is one that WIC gets wrong and this can read: a single AV1 item,
/// RGB, more than 8 bits, not turned, not cropped and without a second picture for its transparency.
fn describe(meta: &[u8]) -> Option<Picture> {
    let (id, properties) = primary_properties(meta)?;
    let (mut size, mut twelve_bit, mut colour) = (None, None, None);
    for (kind, v) in properties {
        match kind {
            b"ispe" => size = Some((number(v, 4)? as u32, number(v, 8)? as u32)),
            // (high bit depth, and three planes of the same size)
            b"av1C" if v.get(2)? & 0b0101_1100 == 0b0100_0000 => twelve_bit = Some(v[2] & 0b0010_0000 != 0),
            b"colr" if v.starts_with(b"nclx") => {
                let v = v.get(4..11)?;
                let word = |i: usize| u16::from_be_bytes([v[i], v[i + 1]]);
                if word(4) != 0 {
                    return None;
                }
                colour = Some((word(0), word(2), v[6] & 0x80 != 0));
            }
            b"irot" | b"imir" | b"clap" => return None,
            _ => {}
        }
    }
    let mut all = child(child(meta, b"iprp")?, b"ipco")?;
    while let Some((kind, _)) = next_box(&mut all) {
        if kind == b"auxC" {
            return None;
        }
    }
    let ((width, height), (primaries, transfer, full_range)) = (size?, colour?);
    if width == 0 || height == 0 || width.max(height) > 16384 || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return None;
    }
    if item_type(child(meta, b"iinf")?, id)? != b"av01" {
        return None;
    }
    let parts = item_parts(child(meta, b"iloc")?, id)?;
    Some(Picture { width, height, twelve_bit: twelve_bit?, primaries, transfer, full_range, parts })
}

fn item_type(iinf: &[u8], id: usize) -> Option<&[u8]> {
    let mut entries = iinf.get(if *iinf.first()? == 0 { 6.. } else { 8.. })?;
    while let Some((kind, v)) = next_box(&mut entries) {
        let version = *v.first()?;
        if kind == b"infe" && (2..=3).contains(&version) && item_id(v.get(4..)?, version - 2)? == id {
            return v.get(if version == 2 { 8..12 } else { 10..14 });
        }
    }
    None
}

/// The pieces of item `id`, from the "iloc" box. Only pieces that lie in the file itself.
fn item_parts(iloc: &[u8], id: usize) -> Option<Vec<(u64, usize)>> {
    struct Reader<'a>(&'a [u8]);
    impl Reader<'_> {
        fn int(&mut self, bytes: u8) -> Option<u64> {
            let (v, rest) = self.0.split_at_checked(usize::from(bytes))?;
            self.0 = rest;
            (bytes <= 8).then(|| v.iter().fold(0, |n, b| n << 8 | u64::from(*b)))
        }
    }
    let version = *iloc.first()?;
    if version > 2 {
        return None;
    }
    let (offset_len, length_len, base_len) = (iloc.get(4)? >> 4, iloc[4] & 15, iloc.get(5)? >> 4);
    let index_len = if version == 0 { 0 } else { iloc[5] & 15 };
    // (no length: a picture nowhere, and a list of billions of empty pieces that takes minutes to walk through)
    if length_len == 0 {
        return None;
    }
    let id_len = if version == 2 { 4 } else { 2 };
    let mut r = Reader(iloc.get(6..)?);
    for _ in 0..r.int(id_len)? {
        let item = r.int(id_len)?;
        let method = if version == 0 { 0 } else { r.int(2)? & 15 };
        let elsewhere = r.int(2)? != 0;
        let base = r.int(base_len)?;
        let (mut parts, mut total) = (Vec::new(), 0usize);
        for _ in 0..r.int(2)? {
            r.int(index_len)?;
            let (offset, len) = (r.int(offset_len)?, r.int(length_len)?);
            if item == id as u64 {
                total = total.checked_add(usize::try_from(len).ok()?).filter(|t| *t <= MAX_ITEM)?;
                parts.push((base.checked_add(offset)?, len as usize));
            }
        }
        if item == id as u64 {
            return (method == 0 && !elsewhere && total > 0).then_some(parts);
        }
    }
    None
}

/// Brightness (linear, 1 is white, HDR goes above it) for every value a channel can have. A table: the curve is far too slow
/// for each channel of each pixel. None for a curve not known here.
fn curve(p: &Picture) -> Option<Vec<f32>> {
    let levels = if p.twelve_bit { 4096 } else { 1024 };
    let unit = levels as f32 / 256.0;
    (0..levels)
        .map(|v| {
            let v = v as f32;
            let v = if p.full_range { v / (levels - 1) as f32 } else { ((v - 16.0 * unit) / (219.0 * unit)).clamp(0.0, 1.0) };
            Some(match p.transfer {
                16 => pq_eotf(v) * (10_000.0 / WHITE),
                1 | 6 | 14 | 15 => if v < 0.081 { v / 4.5 } else { ((v + 0.099) / 1.099).powf(1.0 / 0.45) },
                2 | 13 => if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) },
                8 => v,
                _ => return None,
            })
        })
        .collect()
}

/// `planes` holds green, blue and red of each pixel.
fn to_srgb(planes: &[[u16; 3]], p: &Picture, curve: &[f32]) -> Vec<u8> {
    let rows: [[f32; 3]; 3] = match p.primaries {
        9 => [[1.6605, -0.5876, -0.0728], [-0.1246, 1.1329, -0.0083], [-0.0182, -0.1006, 1.1187]],
        // (Display P3, and the cinema's DCI-P3 by name only: its white is another one)
        12 => [[1.2249, -0.2247, 0.0], [-0.0420, 1.0419, 0.0], [-0.0197, -0.0786, 1.0979]],
        _ => [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
    };
    // (one scale for the three channels of a pixel, from its luminance, as Windows does it for the YUV files: with the curve on
    // each channel for itself a bright yellow sky came out white)
    let scale = (p.transfer == 16).then(scale_of_luminance);
    const STEPS: usize = 1 << 14;
    let encoded: Vec<u8> = (0..=STEPS).map(|v| srgb_oetf(v as f32 / STEPS as f32)).collect();
    let mut out = Vec::with_capacity(planes.len() * 4);
    for &[g, b, r] in planes {
        let at = |v: u16| curve[usize::from(v).min(curve.len() - 1)];
        let (r, g, b) = (at(r), at(g), at(b));
        let rgb = rows.map(|m| m[0] * r + m[1] * g + m[2] * b);
        let k = scale.as_ref().map_or(1.0, |t| t[scale_index(0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2])]);
        let [r, g, b] = rgb.map(|v| encoded[((v * k).clamp(0.0, 1.0) * STEPS as f32 + 0.5) as usize]);
        out.extend([b, g, r, 255]);
    }
    out
}

/// The luminance shown as white, in nits, and the brightest one that is told from it. Not the 203 and 1000 of DirectLook's video:
/// with these two the curve comes closest to what Windows makes of the same picture kept as YUV (2.4 of 255 on average), and the
/// two kinds of file lie side by side in one folder.
const WHITE: f32 = 225.0;
const PEAK: f32 = 1500.0;

/// [`Tone`] as a factor for each luminance (1 is white), see [`scale_index`].
fn scale_of_luminance() -> Vec<f32> {
    let tone = Tone::new();
    (0..=SCALES)
        .map(|i| {
            // (the first step stands for black: it gets the factor of the next one, where the curve is still straight)
            let luminance = (i.max(1) as f32 / SCALES as f32).powi(4) * (10_000.0 / WHITE);
            tone.map(pq_oetf(luminance * WHITE / 10_000.0)) / luminance
        })
        .collect()
}

const SCALES: usize = 1 << 12;

/// Finer steps for the dark tones: the fourth root of the luminance.
fn scale_index(luminance: f32) -> usize {
    ((luminance * WHITE / 10_000.0).clamp(0.0, 1.0).sqrt().sqrt() * SCALES as f32 + 0.5) as usize
}

/// The curve of DirectLook's HDR video (ITU-R BT.2390): the dark and middle tones keep their brightness, the bright ones up to
/// `PEAK` are pressed together under `WHITE`.
struct Tone {
    white: f32,
    max_luminance: f32,
    knee: f32,
}

const M1: f32 = 0.1593017578125;
const M2: f32 = 78.84375;
const C1: f32 = 0.8359375;
const C2: f32 = 18.8515625;
const C3: f32 = 18.6875;

impl Tone {
    fn new() -> Self {
        let white = pq_oetf(PEAK / 10_000.0);
        let max_luminance = pq_oetf(WHITE / 10_000.0) / white;
        Self { white, max_luminance, knee: 1.5 * max_luminance - 0.5 }
    }

    fn map(&self, pq: f32) -> f32 {
        let (knee, encoded) = (self.knee, (pq / self.white).min(1.0));
        let t = (encoded - knee) / (1.0 - knee);
        let (t2, t3) = (t * t, t * t * t);
        let mapped = if encoded < knee {
            encoded
        } else {
            (2.0 * t3 - 3.0 * t2 + 1.0) * knee + (t3 - 2.0 * t2 + t) * (1.0 - knee) + (-2.0 * t3 + 3.0 * t2) * self.max_luminance
        };
        pq_eotf(mapped * self.white) * (10_000.0 / WHITE)
    }
}

fn pq_oetf(linear: f32) -> f32 {
    let p = linear.max(0.0).powf(M1);
    ((C1 + C2 * p) / (1.0 + C3 * p)).powf(M2)
}

fn pq_eotf(encoded: f32) -> f32 {
    let p = encoded.max(0.0).powf(1.0 / M2);
    ((p - C1).max(0.0) / (C2 - C3 * p)).powf(1.0 / M1)
}

fn srgb_oetf(linear: f32) -> u8 {
    let encoded = if linear <= 0.0031308 { linear * 12.92 } else { 1.055 * linear.powf(1.0 / 2.4) - 0.055 };
    (encoded.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Green, blue and red of every pixel, from the AV1 decoder that Windows' own extension registers for video.
fn planes(data: &[u8], p: &Picture) -> anyhow::Result<Vec<[u16; 3]>> {
    use anyhow::Context as _;
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::CoTaskMemFree;

    crate::shell::ensure_com();
    static START: std::sync::Once = std::sync::Once::new();
    // SAFETY: no pointers; it is never shut down (as in `convert_video`)
    START.call_once(|| unsafe {
        let _ = MFStartup(MF_VERSION, MFSTARTUP_FULL);
    });
    // SAFETY: every pointer given to a call outlives it; the list of decoders is taken over and freed once; a buffer is read
    // only while it is locked and only as far as the length that came with it
    unsafe {
        let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_AV1 };
        let (mut list, mut count) = (std::ptr::null_mut(), 0);
        MFTEnumEx(MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER, Some(&input), None, &mut list, &mut count)?;
        let found: Vec<Option<IMFActivate>> = if list.is_null() { Vec::new() } else { (0..count as usize).map(|i| std::ptr::read(list.add(i))).collect() };
        CoTaskMemFree(Some(list as *const _));
        let decoder: IMFTransform = found.into_iter().flatten().next().context("no AV1 decoder in Windows")?.ActivateObject()?;

        let ty = MFCreateMediaType()?;
        ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        ty.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_AV1)?;
        ty.SetUINT64(&MF_MT_FRAME_SIZE, u64::from(p.width) << 32 | u64::from(p.height))?;
        ty.SetUINT64(&MF_MT_FRAME_RATE, 1 << 32 | 1)?;
        ty.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        decoder.SetInputType(0, &ty, 0)?;
        // (any type will do until the decoder has read the stream; then it offers the ones that fit it)
        decoder.SetOutputType(0, &decoder.GetOutputAvailableType(0, 0)?, 0)?;
        decoder.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        decoder.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

        let len = u32::try_from(data.len())?;
        let buffer = MFCreateMemoryBuffer(len)?;
        let mut at = std::ptr::null_mut();
        buffer.Lock(&mut at, None, None)?;
        std::ptr::copy_nonoverlapping(data.as_ptr(), at, data.len());
        buffer.Unlock()?;
        buffer.SetCurrentLength(len)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(0)?;
        sample.SetSampleDuration(10_000_000)?;
        decoder.ProcessInput(0, &sample, 0)?;
        decoder.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;

        let wanted = if p.twelve_bit { MFVideoFormat_Y416 } else { MFVideoFormat_Y410 };
        for _ in 0..4 {
            let info = decoder.GetOutputStreamInfo(0)?;
            let ours = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 == 0;
            let empty = if ours {
                let s = MFCreateSample()?;
                s.AddBuffer(&MFCreateMemoryBuffer(info.cbSize)?)?;
                Some(s)
            } else {
                None
            };
            let mut out = [MFT_OUTPUT_DATA_BUFFER { pSample: std::mem::ManuallyDrop::new(empty), ..Default::default() }];
            let mut status = 0;
            let result = decoder.ProcessOutput(0, &mut out, &mut status);
            let [MFT_OUTPUT_DATA_BUFFER { pSample, pEvents, .. }] = out;
            let sample = std::mem::ManuallyDrop::into_inner(pSample);
            drop(std::mem::ManuallyDrop::into_inner(pEvents));
            match result {
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let fits = (0..32).map_while(|i| decoder.GetOutputAvailableType(0, i).ok()).find(|t| t.GetGUID(&MF_MT_SUBTYPE).is_ok_and(|g| g == wanted));
                    decoder.SetOutputType(0, &fits.context("the decoder does not offer the planes")?, 0)?;
                }
                Err(e) => return Err(e.into()),
                Ok(()) => {
                    let ty = decoder.GetOutputCurrentType(0)?;
                    anyhow::ensure!(ty.GetGUID(&MF_MT_SUBTYPE)? == wanted, "the decoder gave another kind of picture");
                    let size = ty.GetUINT64(&MF_MT_FRAME_SIZE)?;
                    let buffer = sample.context("no picture")?.ConvertToContiguousBuffer()?;
                    let (mut at, mut len) = (std::ptr::null_mut(), 0);
                    buffer.Lock(&mut at, None, Some(&mut len))?;
                    let planes = unpack(std::slice::from_raw_parts(at, len as usize), ((size >> 32) as u32, size as u32), p);
                    let _ = buffer.Unlock();
                    return planes.context("the picture has another size than the file says");
                }
            }
        }
        anyhow::bail!("the decoder gave no picture")
    }
}

/// Y410 is 10 bits each of blue, green and red (the places of U, Y and V) and 2 more in 32 bits; Y416 the same in four 16-bit
/// words, a smaller value in their upper bits. The rows may be longer than the picture: an odd size is rounded up.
fn unpack(data: &[u8], (row, rows): (u32, u32), p: &Picture) -> Option<Vec<[u16; 3]>> {
    let bytes = if p.twelve_bit { 8 } else { 4 };
    let stride = row as usize * bytes;
    if row < p.width || rows < p.height || data.len() < stride.checked_mul(rows as usize)? {
        return None;
    }
    let mut out = Vec::with_capacity(p.width as usize * p.height as usize);
    for line in data.chunks_exact(stride).take(p.height as usize) {
        for v in line.chunks_exact(bytes).take(p.width as usize) {
            out.push(if p.twelve_bit {
                let word = |i: usize| u16::from_le_bytes([v[i], v[i + 1]]) >> 4;
                [word(2), word(0), word(4)]
            } else {
                let v = u32::from_le_bytes([v[0], v[1], v[2], v[3]]);
                [(v >> 10 & 1023) as u16, (v & 1023) as u16, (v >> 20 & 1023) as u16]
            });
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 33 x 33 pixels, a red, a green, a blue and a white square (made for this test).
    const PQ_10: &[u8] = include_bytes!("../../tests/data/rgb10-pq.avif");
    const PQ_12: &[u8] = include_bytes!("../../tests/data/rgb12-pq.avif");
    const P3_10: &[u8] = include_bytes!("../../tests/data/rgb10-p3.avif");

    fn meta(file: &[u8]) -> Vec<u8> {
        child(file, b"meta").unwrap()[4..].to_vec()
    }

    #[test]
    fn an_rgb_avif_is_told_from_the_ones_windows_reads_well() {
        for (file, twelve_bit, primaries, transfer) in [(PQ_10, false, 9, 16), (PQ_12, true, 9, 16), (P3_10, false, 12, 13)] {
            let p = describe(&meta(file)).unwrap();
            assert_eq!((p.width, p.height, p.twelve_bit, p.primaries, p.transfer, p.full_range), (33, 33, twelve_bit, primaries, transfer, true));
            let (offset, len) = p.parts[0];
            assert!(p.parts.len() == 1 && offset as usize + len <= file.len());
        }
        let at = |m: &[u8], name: &[u8]| m.windows(name.len()).position(|w| w == name).unwrap();
        // the same boxes with YUV planes, with 8 bits, and turned
        let mut yuv = meta(PQ_10);
        let i = at(&yuv, b"nclx");
        yuv[i + 9] = 9;
        assert_eq!(describe(&yuv), None);
        let mut eight = meta(PQ_10);
        let i = at(&eight, b"av1C");
        eight[i + 6] &= !0x40;
        assert_eq!(describe(&eight), None);
        let mut turned = meta(PQ_10);
        let i = at(&turned, b"pixi");
        turned[i..i + 4].copy_from_slice(b"irot");
        assert_eq!(describe(&turned), None);
    }

    #[test]
    fn a_damaged_avif_is_refused_without_a_panic() {
        for file in [PQ_10, PQ_12] {
            let whole = meta(file);
            for end in 0..whole.len() {
                let _ = describe(&whole[..end]);
            }
            for i in 0..whole.len() {
                for v in [0, 1, 0x7f, 0xff] {
                    let mut m = whole.clone();
                    m[i] = v;
                    if let Some(p) = describe(&m) {
                        assert!(p.parts.iter().map(|p| p.1).sum::<usize>() <= MAX_ITEM);
                        assert!(u64::from(p.width) * u64::from(p.height) <= MAX_PIXELS);
                    }
                }
            }
        }
    }

    /// 65535 items of 65535 pieces each, and none of the pieces takes a byte of the file.
    #[test]
    fn pieces_without_a_length_are_not_counted_one_by_one() {
        let mut iloc = vec![0, 0, 0, 0, 0, 0, 0xff, 0xff];
        for _ in 0..0xffff {
            iloc.extend([0, 1, 0, 0, 0xff, 0xff]);
        }
        let start = std::time::Instant::now();
        assert_eq!(item_parts(&iloc, 2), None);
        assert!(start.elapsed().as_secs() < 2, "{:?}", start.elapsed());
    }

    #[test]
    fn the_bright_end_is_fitted_and_the_middle_is_kept() {
        let tone = Tone::new();
        assert!((tone.map(pq_oetf(PEAK / 10_000.0)) - 1.0).abs() < 0.01, "the brightest is white");
        assert!((tone.map(1.0) - 1.0).abs() < 0.01, "and so is all above it");
        let middle = tone.map(pq_oetf(50.0 / 10_000.0));
        assert!((middle - 50.0 / WHITE).abs() < 0.002, "50 nits stay 50 nits, not {middle}");
        assert!((0..1024).map(|v| tone.map(v as f32 / 1023.0)).is_sorted());
    }

    #[test]
    fn a_bright_colour_keeps_its_hue() {
        let picture = Picture { width: 4, height: 1, twelve_bit: false, primaries: 1, transfer: 16, full_range: true, parts: Vec::new() };
        let v = |nits: f32| (pq_oetf(nits / 10_000.0) * 1023.0).round() as u16;
        // green, blue, red: a sky by the sun, white, a grey of 50 nits, black
        let pixels = [[v(600.0), v(200.0), v(700.0)], [v(1500.0); 3], [v(50.0); 3], [0; 3]];
        let out = to_srgb(&pixels, &picture, &curve(&picture).unwrap());
        assert!(out[2] > 240 && out[1] > 230 && out[0] < 170, "yellow, not white: {:?}", &out[..4]);
        assert!(out[4..7].iter().all(|c| *c > 252));
        assert!(out[8..11].iter().all(|c| c.abs_diff(srgb_oetf(50.0 / WHITE)) < 2), "{:?}", &out[8..12]);
        assert_eq!(out[12..], [0, 0, 0, 255]);
    }

    #[test]
    fn rows_longer_than_the_picture_are_cut() {
        let p = Picture { width: 1, height: 1, twelve_bit: false, primaries: 9, transfer: 16, full_range: true, parts: Vec::new() };
        let pixel = |g: u32, b: u32, r: u32| (3 << 30 | r << 20 | g << 10 | b).to_le_bytes();
        let data = [pixel(1, 2, 3), pixel(9, 9, 9), pixel(9, 9, 9), pixel(9, 9, 9)].concat();
        assert_eq!(unpack(&data, (2, 2), &p), Some(vec![[1, 2, 3]]));
        assert_eq!(unpack(&data[..12], (2, 2), &p), None);
    }

    /// Needs the AV1 Video Extension, which a server or a bare Windows does not have: nothing to look at there.
    #[test]
    fn an_rgb_avif_keeps_all_three_of_its_colours() {
        let dir = std::env::temp_dir().join(format!("rf-avif-rgb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, file) in [("pq10", PQ_10), ("pq12", PQ_12), ("p3", P3_10)] {
            let path = dir.join(format!("{name}.AVIF"));
            std::fs::write(&path, file).unwrap();
            if let Err(why) = planes(&[0x12, 0], &describe(&meta(file)).unwrap())
                && why.to_string().contains("no AV1 decoder")
            {
                eprintln!("skipped: {why}");
                break;
            }
            let d = super::super::decode::decode_full(&path, 4096).unwrap();
            assert_eq!((d.width, d.height), (33, 33));
            let b = &d.frames[0].0;
            let at = |x: usize, y: usize| { let i = (y * 33 + x) * 4; [b.data[i + 2], b.data[i + 1], b.data[i], b.data[i + 3]] };
            let ([r, g, bl, white], low) = ([at(4, 4), at(28, 4), at(4, 28), at(28, 28)], 24);
            assert!(r[0] > 180 && r[1] < low && r[2] < low, "{name}: red {r:?}");
            assert!(g[1] > 180 && g[0] < low && g[2] < low, "{name}: green {g:?}");
            assert!(bl[2] > 180 && bl[0] < low && bl[1] < low, "{name}: blue {bl:?}");
            assert!(white[0] > 180 && white[0].abs_diff(white[1]) < 3 && white[1].abs_diff(white[2]) < 3 && white[3] == 255, "{name}: white {white:?}");
            let small = crate::thumbs::get_image(&path, 16, crate::thumbs::Kind::Thumbnail).unwrap();
            assert_eq!((small.width, small.height), (16, 16));
            assert!(small.data[2] > 150 && small.data[0] < 40, "{name}: the thumbnail's first square is red");
            assert!(small.data[15 * 4 + 1] > 150 && small.data[15 * 4 + 2] < 40, "{name}: and its second green");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
