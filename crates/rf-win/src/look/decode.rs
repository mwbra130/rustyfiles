//! DirectLook image decoding, including a separate fast path for embedded RAW previews.

use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, anyhow};
use image::{AnimationDecoder, DynamicImage, ImageDecoder, RgbaImage};

use crate::thumbs::Bgra;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodedSource {
    Image,
    WindowsCodec,
    EmbeddedJpeg,
    ShellThumbnail,
    /// Legacy shell result for callers that also accept a file icon.
    ShellImage,
}

/// Çözülmüş resim: kareler (BGRA, süre ms), yön (EXIF 1–8), EXIF alanları.
pub struct Decoded {
    pub source: DecodedSource,
    pub frames: Vec<(Bgra, u32)>,
    /// EXIF yönü (1 = düz). Kareler zaten bu yöne göre döndürülmüş gelir.
    pub orientation: u8,
    pub exif: Vec<(String, String)>,
    /// Asıl boyut (döndürülmüş, küçültülmemiş).
    pub width: u32,
    pub height: u32,
}

const RAW_EXTENSIONS: &[&str] =
    &["arw", "cr2", "cr3", "crw", "dng", "erf", "kdc", "mef", "mos", "mrw", "nef", "nrw", "orf", "pef", "raf", "raw", "rw2", "rwl", "sr2", "srf", "srw", "x3f"];

pub fn is_raw(ext: &str) -> bool {
    RAW_EXTENSIONS.contains(&ext)
}

fn to_bgra(img: RgbaImage) -> Bgra {
    let (width, height) = img.dimensions();
    let mut data = img.into_raw();
    for px in data.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    Bgra { width, height, data }
}

/// En uzun kenarı `max_side`'ı aşmayacak boyut.
fn fit(w: u32, h: u32, max_side: u32) -> (u32, u32) {
    let m = w.max(h);
    if m <= max_side || m == 0 {
        return (w, h);
    }
    let s = max_side as f64 / m as f64;
    (((w as f64 * s).round() as u32).max(1), ((h as f64 * s).round() as u32).max(1))
}

fn shrink_fast(img: RgbaImage, max_side: u32, use_alpha: bool, filter: fast_image_resize::FilterType) -> RgbaImage {
    let (nw, nh) = fit(img.width(), img.height(), max_side);
    shrink_to(img, nw, nh, use_alpha, filter)
}

fn shrink_to(img: RgbaImage, nw: u32, nh: u32, use_alpha: bool, filter: fast_image_resize::FilterType) -> RgbaImage {
    use fast_image_resize::{PixelType, ResizeAlg, ResizeOptions, Resizer, images};

    let (w, h) = img.dimensions();
    if (nw, nh) == (w, h) {
        return img;
    }

    if let Ok(src) = images::ImageRef::new(w, h, img.as_raw(), PixelType::U8x4) {
        let mut dst = images::Image::new(nw, nh, PixelType::U8x4);
        let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(filter)).use_alpha(use_alpha);
        if Resizer::new().resize(&src, &mut dst, &options).is_ok() {
            if let Some(resized) = RgbaImage::from_raw(nw, nh, dst.into_vec()) {
                return resized;
            }
        }
    }
    image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle)
}

fn shrink(img: RgbaImage, max_side: u32) -> RgbaImage {
    shrink_fast(img, max_side, true, fast_image_resize::FilterType::Bilinear)
}

fn shrink_raw_preview(img: RgbaImage, max_side: u32) -> RgbaImage {
    // Embedded JPEGs are opaque, so alpha multiplication can be skipped.
    shrink_fast(img, max_side, false, fast_image_resize::FilterType::Bilinear)
}

fn exif_fields(raw: &[u8], default_orientation: u8) -> (u8, Vec<(String, String)>, bool) {
    let Ok(ex) = exif::Reader::new().read_raw(raw.to_vec()) else {
        return (default_orientation, Vec::new(), false);
    };
    let orientation =
        ex.get_field(exif::Tag::Orientation, exif::In::PRIMARY).and_then(|f| f.value.get_uint(0)).map_or(default_orientation, |v| v.clamp(1, 8) as u8);
    let fields = ex
        .fields()
        .filter(|f| !matches!(f.tag, exif::Tag::MakerNote | exif::Tag::UserComment) && f.tag.description().is_some())
        .map(|f| (f.tag.to_string(), f.display_value().with_unit(&ex).to_string().trim_matches('"').to_string()))
        .filter(|(_, v)| !v.is_empty() && v.len() < 200)
        .collect();
    let adobe = ex.get_field(exif::Tag::ColorSpace, exif::In::PRIMARY).and_then(|f| f.value.get_uint(0)) == Some(65535)
        && ex.get_field(exif::Tag::InteroperabilityIndex, exif::In::PRIMARY)
            .is_some_and(|f| matches!(&f.value, exif::Value::Ascii(values) if values.len() == 1 && values[0] == b"R03"));
    (orientation, fields, adobe)
}

// DCF R03 identifies Adobe RGB even if the camera wrote no APP2 ICC profile.
// The two spaces share D65. Convert in linear light and leave alpha untouched.
fn adobe_to_srgb(image: &mut RgbaImage) {
    let linear: [f32; 256] = std::array::from_fn(|i| (i as f32 / 255.).powf(563. / 256.));
    for p in image.pixels_mut() {
        let [r, g, b] = [p[0], p[1], p[2]].map(|v| linear[v as usize]);
        p[0] = srgb_byte(r + 0.39835575 * (r - g));
        p[1] = srgb_byte(g);
        p[2] = srgb_byte(b + 0.04292899 * (b - g));
    }
}

/// Whether the bytes are a Targa picture. The format has no signature, so the reader above never knew one and a `.tga` file could not be
/// opened at all: its header is told by numbers that fit together, or by the footer that newer files have.
fn is_tga(b: &[u8]) -> bool {
    b.ends_with(b"TRUEVISION-XFILE.\0") || b.first_chunk().is_some_and(|h| tga_size(h, b.len() as u64).is_some())
}

/// Properties and the preview pane need only the header and file length to show the size (#7920).
pub(crate) fn tga_size(h: &[u8; 18], len: u64) -> Option<(u32, u32)> {
    let (kind, side, depth) = (h[2], |i: usize| u32::from(u16::from_le_bytes([h[i], h[i + 1]])), h[16]);
    let (mapped, map) = (matches!(kind, 1 | 9), side(5) * u32::from(h[7]).div_ceil(8));
    let (width, height) = (side(12), side(14));
    let pixels = u64::from(width) * u64::from(height);
    let bytes = u64::from(depth).div_ceil(8);
    // A run can repeat one pixel up to 128 times and takes one extra byte for the count.
    let data = if kind > 3 { pixels.div_ceil(128) * (1 + bytes) } else { pixels * bytes };
    (matches!(kind, 1..=3 | 9..=11)
        && h[1] == u8::from(mapped)
        && mapped == (map > 0)
        && if matches!(kind, 2 | 10) { matches!(depth, 15 | 16 | 24 | 32) } else { matches!(depth, 8 | 16) }
        && h[17] & 0xc0 == 0
        && pixels > 0
        && len >= 18 + u64::from(h[0]) + u64::from(map) + data).then_some((width, height))
}

/// The sRGB byte of a linear light value. Below 0 and "not a number" are black, 1 and above (a lamp, the sky) are white.
///
/// WHY a table: a 4K frame has 25 million samples and `powf` takes several times as long as reading the file. The table is indexed by
/// the number's own bits (exponent and 11 bits of the fraction) from 2^-13 up, where the curve's result is still under half a step.
fn srgb_byte(v: f32) -> u8 {
    const FIRST: u32 = 0x3900_0000; // 2^-13
    const ONE: u32 = 0x3f80_0000;
    const SHIFT: u32 = 12;
    static TABLE: std::sync::LazyLock<Vec<u8>> = std::sync::LazyLock::new(|| {
        (FIRST >> SHIFT..ONE >> SHIFT)
            .map(|i| {
                let v = f32::from_bits((i << SHIFT) | 1 << (SHIFT - 1));
                let s = if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1. / 2.4) - 0.055 };
                (s * 255.).round() as u8
            })
            .collect()
    });
    if !(v >= f32::from_bits(FIRST)) {
        0
    } else if v >= 1. {
        255
    } else {
        TABLE[((v.to_bits() - FIRST) >> SHIFT) as usize]
    }
}

/// The byte of an alpha from 0 to 1, the same as `(a * 255.).round()` gives.
///
/// WHY not `round`: in the C runtime we build in it is a slow call, and a 4K picture has 8 million alphas.
fn alpha_byte(a: f32) -> u8 {
    // (half itself would take the number just below a half up)
    const HALF: f32 = 0.5f32.next_down();
    (a.clamp(0., 1.) * 255. + HALF) as u8
}

/// OpenEXR and Radiance pictures keep light as it is (linear), the screen wants sRGB: put on it unchanged, a render looks far too
/// dark. An EXR's colours are also already multiplied by its alpha, which our pictures are not.
fn linear_to_srgb(img: DynamicImage) -> RgbaImage {
    let (w, h) = (img.width(), img.height());
    let mut out = Vec::with_capacity(w as usize * h as usize * 4);
    let mut put = |r: f32, g: f32, b: f32, a: u8| {
        out.extend_from_slice(&[srgb_byte(r), srgb_byte(g), srgb_byte(b), a]);
    };
    match &img {
        DynamicImage::ImageRgb32F(img) => img.pixels().for_each(|p| put(p[0], p[1], p[2], 255)),
        DynamicImage::ImageRgba32F(img) => img.pixels().for_each(|p| {
            // (a glow or a flame has colour where its alpha is little or nothing: it adds light and covers nothing. Our pictures can
            // only cover, so it covers as much as it shines)
            let a = p[3].max(p[0]).max(p[1]).max(p[2]).clamp(0., 1.);
            let k = if a > 0. { 1. / a } else { 1. };
            put(p[0] * k, p[1] * k, p[2] * k, alpha_byte(a));
        }),
        _ => return img.into_rgba8(),
    }
    RgbaImage::from_raw(w, h, out).expect("four bytes were written for every pixel")
}

/// The picture as RGBA, eight bits a channel. `image` has no direct way from grey to colour: it turns every channel into a float,
/// rounds it and turns it back, which took longer than the decoding itself (a grey 8192 x 8192 JPEG: 411 ms after 124 ms of
/// decoding). The bytes are the same.
fn rgba8(img: DynamicImage) -> RgbaImage {
    fn spread<const N: usize, T: Copy>(from: &[T], pixel: impl Fn(&[T; N]) -> [u8; 4]) -> Vec<u8> {
        let from = from.as_chunks::<N>().0;
        let mut out = vec![255; from.len() * 4];
        for (to, from) in out.as_chunks_mut::<4>().0.iter_mut().zip(from) {
            *to = pixel(from);
        }
        out
    }
    let high = |v: u16| ((u32::from(v) + 128) / 257) as u8;
    let (w, h) = (img.width(), img.height());
    let out = match &img {
        DynamicImage::ImageLuma8(i) => spread(i.as_raw(), |&[g]| [g, g, g, 255]),
        DynamicImage::ImageLumaA8(i) => spread(i.as_raw(), |&[g, a]| [g, g, g, a]),
        DynamicImage::ImageLuma16(i) => spread(i.as_raw(), |&[g]| [high(g), high(g), high(g), 255]),
        DynamicImage::ImageLumaA16(i) => spread(i.as_raw(), |&[g, a]| [high(g), high(g), high(g), high(a)]),
        _ => return img.into_rgba8(),
    };
    RgbaImage::from_raw(w, h, out).expect("four bytes were written for every pixel")
}

fn orient(img: DynamicImage, o: u8) -> DynamicImage {
    match o {
        2 => img.fliph(),
        3 => img.rotate180(),
        4 => img.flipv(),
        5 => img.rotate90().fliph(),
        6 => img.rotate90(),
        7 => img.rotate270().fliph(),
        8 => img.rotate270(),
        _ => img,
    }
}

/// The most frames of one animation that are kept, and the most bytes all its kept frames may take together.
///
/// WHY (a private security report, 2026-12-15). Every frame was decoded and kept, whatever their number: a frame costs a few bytes in
/// the file and up to `max_side` squared times four in memory, so a small file could ask for more memory than there is, and a
/// refused allocation ends the whole program. An animation longer than this plays as far as it was read.
const MAX_FRAMES: usize = 4096;
const MAX_FRAME_BYTES: usize = 768 << 20;

/// What a decoder of ours may allocate for one picture: the image crate's own default (512 MB), said out loud because the decoders
/// made directly (`animated`) start with no limit at all.
fn decode_limits() -> image::Limits {
    image::Limits::default()
}

/// One frame as it is shown, and its time as the file says it (ms): a viewer and the converter each have their own rule for a time too
/// short to be meant.
fn frame_of(f: image::Frame, max_side: u32) -> (Bgra, u32) {
    let (n, d) = f.delay().numer_denom_ms();
    let ms = if d == 0 { 100 } else { n / d };
    (to_bgra(shrink(f.into_buffer(), max_side)), ms)
}

fn frames_of<'a>(frames: image::Frames<'a>, max_side: u32) -> anyhow::Result<Vec<(Bgra, u32)>> {
    let mut out = Vec::new();
    let mut kept = 0usize;
    for f in frames {
        let (frame, ms) = frame_of(f?, max_side);
        kept = kept.saturating_add(frame.data.len());
        out.push((frame, ms));
        if out.len() >= MAX_FRAMES || kept >= MAX_FRAME_BYTES {
            break;
        }
    }
    Ok(out)
}

/// Animasyonlu GIF / APNG / WebP: birden çok kare varsa onları döner.
fn animated(bytes: &[u8], format: image::ImageFormat, max_side: u32) -> Option<Vec<(Bgra, u32)>> {
    let frames = frames_of(animation_frames(Cursor::new(bytes), format)?, max_side).ok()?;
    (frames.len() > 1).then_some(frames)
}

/// The frames of a GIF, an animated PNG or an animated WebP, each decoded when it is asked for; `None` for any other picture.
fn animation_frames<'a>(r: impl std::io::BufRead + Seek + 'a, format: image::ImageFormat) -> Option<image::Frames<'a>> {
    use image::codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder};
    match format {
        image::ImageFormat::Gif => {
            let mut d = GifDecoder::new(r).ok()?;
            d.set_limits(decode_limits()).ok()?;
            Some(d.into_frames())
        }
        image::ImageFormat::Png => {
            let d = PngDecoder::with_limits(r, decode_limits()).ok()?;
            if !d.is_apng().ok()? {
                return None;
            }
            Some(d.apng().ok()?.into_frames())
        }
        image::ImageFormat::WebP => {
            let mut d = WebPDecoder::new(r).ok()?;
            if !d.has_animation() {
                return None;
            }
            d.set_limits(decode_limits()).ok()?;
            Some(d.into_frames())
        }
        _ => None,
    }
}

/// How many pictures a GIF holds, counted by going from block to block: none is decoded. `None` when the file ends early or something
/// else than a block stands where one should.
fn gif_frames(bytes: &[u8]) -> Option<usize> {
    // (the colours after a header whose flags these are)
    let colours = |flags: u8| if flags & 0x80 != 0 { 3 << ((flags & 7) + 1) } else { 0 };
    let mut at = 13 + colours(*bytes.get(10)?);
    let mut count = 0;
    loop {
        at += match bytes.get(at)? {
            // a picture: its place and size, flags, colours of its own, the code size
            0x2c => {
                count += 1;
                11 + colours(*bytes.get(at + 9)?)
            }
            // an extension: its kind
            0x21 => 2,
            0x3b => return Some(count),
            _ => return None,
        };
        // the data of both: pieces of up to 255 bytes, each after its length, up to one of length 0
        loop {
            let len = usize::from(*bytes.get(at)?);
            at += 1 + len;
            if len == 0 {
                break;
            }
        }
    }
}

/// How many frames an animation holds, counted by going from chunk to chunk: none is decoded, and no number in the file is taken at
/// its word. 0 when that cannot be told.
fn frames_inside(bytes: &[u8], format: image::ImageFormat) -> usize {
    // (a chunk: in WebP its name, its size and the data padded to an even size; in PNG its size, its name, the data and a checksum)
    let (mut at, name_at, size_at, frame) = match format {
        image::ImageFormat::WebP => (12, 0, 4, b"ANMF"),
        image::ImageFormat::Png => (8, 4, 0, b"fcTL"),
        image::ImageFormat::Gif => return gif_frames(bytes).unwrap_or(0),
        _ => return 0,
    };
    let mut count = 0;
    while let Some(head) = bytes.get(at..).and_then(|b| b.first_chunk::<8>()) {
        count += usize::from(&head[name_at..name_at + 4] == frame);
        let size = [head[size_at], head[size_at + 1], head[size_at + 2], head[size_at + 3]];
        let data = if name_at == 0 { (u32::from_le_bytes(size) as usize).next_multiple_of(2) } else { u32::from_be_bytes(size) as usize + 4 };
        at += 8 + data;
    }
    count
}

/// A GIF, an animated PNG or an animated WebP for a player that takes the frames one by one ([`decode_full`] decodes them all before
/// it gives the first).
pub struct Animation {
    bytes: Arc<[u8]>,
    format: image::ImageFormat,
}

impl Animation {
    /// `None` for a picture that does not move (told by its header, before the file is read) and for one that cannot be read. A GIF
    /// says nowhere how many frames it has: one with a single frame is an `Animation` too.
    pub fn open(path: &Path) -> Option<Self> {
        let mut file = std::io::BufReader::new(std::fs::File::open(path).ok()?);
        let mut head = Vec::new();
        file.by_ref().take(16).read_to_end(&mut head).ok()?;
        let format = image::guess_format(&head).ok()?;
        if !matches!(format, image::ImageFormat::Gif | image::ImageFormat::Png | image::ImageFormat::WebP) {
            return None;
        }
        file.seek(SeekFrom::Start(0)).ok()?;
        animation_frames(&mut file, format)?;
        // the same open file, read once: opening it again by path to read it whole was a second open of a
        // file that may be large, and could even name a different file by then
        file.seek(SeekFrom::Start(0)).ok()?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).ok()?;
        Some(Self { bytes: bytes.into(), format })
    }

    /// How many frames it seems to have, without decoding one; 0 when that is not known. One that is broken gives fewer.
    pub fn expected(&self) -> usize {
        frames_inside(&self.bytes, self.format)
    }

    /// The frames from the first one on, each with its time (ms). A frame that cannot be decoded ends them.
    pub fn frames(&self, max_side: u32) -> impl Iterator<Item = (Bgra, u32)> + use<> {
        let frames = animation_frames(Cursor::new(self.bytes.clone()), self.format);
        frames.into_iter().flatten().map_while(move |f| Some(frame_of(f.ok()?, max_side)))
    }
}

fn with_image_crate(bytes: &[u8], max_side: u32) -> anyhow::Result<Decoded> {
    with_image_crate_frames(bytes, max_side, 1, shrink, true, true)
}

fn with_image_crate_oriented(
    bytes: &[u8],
    max_side: u32,
    default_orientation: u8,
    resize: fn(RgbaImage, u32) -> RgbaImage,
) -> anyhow::Result<Decoded> {
    with_image_crate_frames(bytes, max_side, default_orientation, resize, true, false)
}

fn png16_resize_fits(w: u32, h: u32, nw: u32, nh: u32) -> bool {
    let bytes = |width, height, pixel_bytes| {
        (u64::from(width) * u64::from(height)).saturating_mul(pixel_bytes)
    };
    let mut limits = decode_limits();
    limits.reserve(bytes(w, h, 6)).is_ok()
        && limits.reserve(bytes(w, nh, 16)).is_ok()
        && limits.reserve(bytes(nw, nh, 6)).is_ok()
}

// Keep an RGB PNG's 16-bit samples through the preview fit and ICC transform.
fn tagged_png16(img: &DynamicImage, max_side: u32, profile: &[u8]) -> Option<RgbaImage> {
    if !(128..=4 << 20).contains(&profile.len()) || &profile[16..20] != b"RGB "
        || crate::pane_picture::is_windows_srgb_profile(profile)
    {
        return None;
    }
    let src = img.as_rgb16()?;
    let (w, h) = (img.width(), img.height());
    let (nw, nh) = fit(w, h, max_side);
    let fitted;
    let pixels = if (nw, nh) == (w, h) {
        src
    } else {
        // The fast resizer in this build supports only 8-bit RGBA.
        // The 16-bit resizer holds a four-channel floating-point intermediate.
        // Keep the existing preview path if that allocation would exceed the image budget.
        if !png16_resize_fits(w, h, nw, nh) { return None; }
        fitted = image::imageops::resize(src, nw, nh, image::imageops::FilterType::Triangle);
        &fitted
    };
    // WIC expects native little-endian samples. Every u16 byte is valid as a u8.
    let (_, bytes, _) = unsafe { pixels.as_raw().as_slice().align_to::<u8>() };
    let rgba = crate::pane_picture::profile_to_srgb(profile, nw, nh, bytes, 16)?;
    RgbaImage::from_raw(nw, nh, rgba)
}

/// [`with_image_crate_oriented`]; with `animate` false an animation gives its first frame alone and no other is decoded (a
/// thumbnail shows one picture).
fn with_image_crate_frames(
    bytes: &[u8],
    max_side: u32,
    default_orientation: u8,
    resize: fn(RgbaImage, u32) -> RgbaImage,
    animate: bool,
    manage_colour: bool,
) -> anyhow::Result<Decoded> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    reader.limits(decode_limits());
    if reader.format().is_none() && is_tga(bytes) {
        reader.set_format(image::ImageFormat::Tga);
    }
    let format = reader.format().ok_or_else(|| anyhow!("unknown format"))?;
    if animate && let Some(frames) = animated(bytes, format, max_side) {
        let (width, height) = (frames[0].0.width, frames[0].0.height);
        return Ok(Decoded { source: DecodedSource::Image, frames, orientation: 1, exif: Vec::new(), width, height });
    }
    if format == image::ImageFormat::OpenExr {
        super::exr_strips::check(bytes)?;
    }
    let mut dec = reader.into_decoder()?;
    let (orientation, exif, adobe) = dec.exif_metadata().ok().flatten().map(|r| exif_fields(&r, default_orientation)).unwrap_or((default_orientation, Vec::new(), false));
    // DirectLook decodes JPEGs and PNGs here, bypassing the pane's colour transform (#2171).
    let managed = manage_colour && format == image::ImageFormat::Jpeg && dec.color_type() == image::ColorType::Rgb8;
    let managed_png16 = manage_colour && format == image::ImageFormat::Png && dec.color_type() == image::ColorType::Rgb16;
    let managed_png8 = manage_colour && format == image::ImageFormat::Png && matches!(dec.color_type(), image::ColorType::Rgb8 | image::ColorType::Rgba8);
    let profile = if managed || managed_png16 || managed_png8 { dec.icc_profile().ok().flatten() } else { None };
    // (`from_decoder` sets the whole picture's memory aside from the header's numbers and asks no limit, which only
    // `ImageReader::decode` does: a 54-byte BMP could ask for terabytes, and the program ended; reported privately)
    decode_limits().reserve(dec.total_bytes())?;
    let img = orient(DynamicImage::from_decoder(dec)?, orientation);
    let (width, height) = (img.width(), img.height());
    if managed_png16 && let Some(fitted) = profile.as_deref().and_then(|p| tagged_png16(&img, max_side, p)) {
        return Ok(Decoded { source: DecodedSource::Image, frames: vec![(to_bgra(fitted), 0)], orientation, exif, width, height });
    }
    let linear = matches!(format, image::ImageFormat::OpenExr | image::ImageFormat::Hdr);
    let mut whole = if linear { linear_to_srgb(img) } else { rgba8(img) };
    // Some programs write a TGA with a fourth byte that they leave at 0: a picture nobody could see is not what they meant.
    if format == image::ImageFormat::Tga && whole.pixels().all(|p| p[3] == 0) {
        whole.pixels_mut().for_each(|p| p[3] = 255);
    }
    let mut fitted = resize(whole, max_side);
    if managed && adobe && profile.is_none() {
        adobe_to_srgb(&mut fitted);
    } else if managed_png8 && let Some(profile) = profile.as_deref().filter(|p| !crate::pane_picture::is_windows_srgb_profile(p)) {
        // (the transform takes no alpha: each pixel keeps its own)
        let (w, h) = fitted.dimensions();
        let rgb: Vec<u8> = fitted.pixels().flat_map(|p| [p[0], p[1], p[2]]).collect();
        if let Some(pixels) = crate::pane_picture::profile_to_srgb(profile, w, h, &rgb, 8) {
            for (to, from) in fitted.pixels_mut().zip(pixels.chunks_exact(4)) {
                to.0[..3].copy_from_slice(&from[..3]);
            }
        }
    } else if managed && let Some(profile) = profile.filter(|p| p.get(16..20) == Some(b"RGB ")) {
        // Only transform the fitted pixels. A broken profile still leaves a usable picture.
        let (w, h) = fitted.dimensions();
        let rgb = DynamicImage::ImageRgba8(fitted).into_rgb8();
        fitted = crate::pane_picture::profile_to_srgb(&profile, w, h, rgb.as_raw(), 8)
            .and_then(|pixels| RgbaImage::from_raw(w, h, pixels))
            .unwrap_or_else(|| DynamicImage::ImageRgb8(rgb).into_rgba8());
    }
    Ok(Decoded { source: DecodedSource::Image, frames: vec![(to_bgra(fitted), 0)], orientation, exif, width, height })
}

/// Whether an extension (in lower case) is an SVG drawing's. A `.svghmi` is one too: Siemens' WinCC Unified adds elements and attributes
/// of its own namespace to an SVG, and the reader passes over those (issue 7796).
pub fn is_svg(ext: &str) -> bool {
    matches!(ext, "svg" | "svgz" | "svghmi")
}

/// An SVG file's picture for a thumbnail, at most `size` on its long side (resvg, the reader the preview uses). `None` for a file
/// that is too big or does not read. Issue 1001: Windows has no thumbnail provider for SVG of its own, so the list showed a
/// generic icon for every SVG, while the preview drew it.
pub fn svg_thumbnail(path: &Path, size: u32) -> Option<Bgra> {
    // (a drawing of several megabytes is a map or a plot: left to the shell's icon rather than parsed for a thumbnail)
    if std::fs::metadata(path).ok()?.len() > 8 << 20 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let decoded = std::panic::catch_unwind(|| svg(&bytes, size.max(16))).ok()?.ok()?;
    decoded.frames.into_iter().next().map(|(frame, _)| frame)
}

fn svg(bytes: &[u8], max_side: u32) -> anyhow::Result<Decoded> {
    svg_sized(bytes, max_side, false)
}

/// What usvg may reach for while it reads an SVG file that comes from anywhere: an `<image href>` may only carry its picture inside the file
/// (`data:`). usvg's default opens whatever path the href names, so showing a folder with an SVG in it made rustyfiles read
/// any local file, or connect to another computer's share and offer the user's sign-in there (reported privately). Icon packs
/// were already drawn this way (`icon_theme.rs`). The system's fonts are one list for the whole program, read by the first
/// drawing that has text in it: reading them is slow, and most drawings have none.
pub fn svg_resolvers() -> resvg::usvg::Resolvers<'static> {
    use resvg::usvg;
    static FONTS: std::sync::LazyLock<usvg::FontdbResolver> = std::sync::LazyLock::new(usvg::FontdbResolver::system);
    usvg::Resolvers {
        image_href: usvg::ImageHrefResolver { resolve_data: usvg::ImageHrefResolver::default_data_resolver(), resolve_string: Box::new(|_, _, _| None) },
        font: &*FONTS,
    }
}

/// `exact`: the converter asked for this longest side, so a small drawing is drawn that big too (the viewer stops at 1024).
fn svg_sized(bytes: &[u8], max_side: u32, exact: bool) -> anyhow::Result<Decoded> {
    use resvg::{tiny_skia, usvg};
    let tree = usvg::Tree::from_data(bytes, &usvg::Options::default(), &svg_resolvers())?;
    let size = tree.size();
    let (w, h) = (size.width().max(1.0), size.height().max(1.0));
    // küçük SVG'ler net görünsün diye en az 1024 piksele büyütülür
    let target = max_side.min(4096).max(1) as f32;
    let s = if exact && max_side < u32::MAX { target } else { target.min(w.max(h).max(1024.0)) } / w.max(h);
    // (no floor on the scale: one of 0.01 drew a drawing that declares 2,000,000 px as 20,000 × 20,000, 1.6 GB for a
    // thumbnail; the longest side is never more than the 4096 asked for at most)
    let side = |v: f32| ((v * s).ceil() as u32).clamp(1, 4096);
    let (pw, ph) = (side(w), side(h));
    let mut pix = tiny_skia::Pixmap::new(pw, ph).ok_or_else(|| anyhow!("svg size"))?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(s, s), &mut pix.as_mut());
    // tiny-skia önceden çarpılmış RGBA verir: düz alfaya çevir
    let mut data = pix.take();
    for px in data.chunks_exact_mut(4) {
        let a = px[3] as u32;
        if a > 0 && a < 255 {
            for c in &mut px[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
        px.swap(0, 2);
    }
    Ok(Decoded { source: DecodedSource::Image, frames: vec![(Bgra { width: pw, height: ph, data }, 0)], orientation: 1, exif: Vec::new(), width: w.round() as u32, height: h.round() as u32 })
}

/// A TIFF for viewing, through Windows' codec, as in the preview pane; `None` for every other file, and for a TIFF Windows does not
/// read. WHY not the image crate first, as for other pictures: it leaves the color profile and the orientation to its caller, and its
/// TIFF reader (tiff 0.11.3) turns a picture with an alpha channel of its own, stored with a predictor, into colored stripes.
fn tiff(path: &Path, max_side: u32) -> Option<Decoded> {
    let reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    if reader.format() != Some(image::ImageFormat::Tiff) {
        return None;
    }
    // (a kind the image crate does not know, as Lab, is shown as Windows gives it)
    let transparent = reader.into_decoder().map_or(true, |header| header.color_type().has_alpha());
    let (mut picture, (width, height)) = crate::pane_picture::decode_sized(path, max_side).ok()?;
    if !transparent {
        // Windows takes an alpha channel of its own (a selection saved in Photoshop) for transparency.
        picture.data.chunks_exact_mut(4).for_each(|p| p[3] = 255);
    }
    Some(Decoded { source: DecodedSource::WindowsCodec, frames: vec![(picture, 0)], orientation: 1, exif: Vec::new(), width, height })
}

/// Windows Imaging Component: kurulu codec'ler (HEIC, AVIF, JXL, JPEG XR, kamera RAW…).
fn wic(path: &Path, max_side: u32) -> anyhow::Result<Decoded> {
    // (WIC finds one of the three planes of such a file: a red picture, issue 5334)
    if let Some(b) = super::avif_rgb::decode(path) {
        let (width, height) = (b.width, b.height);
        return Ok(Decoded { source: DecodedSource::WindowsCodec, frames: vec![(super::avif_rgb::within(b, max_side), 0)], orientation: 1, exif: Vec::new(), width, height });
    }
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::core::{Interface, PCWSTR};
    crate::shell::ensure_com();
    // (the `\\?\` form: past 260 characters a plain path is not found by Windows' codecs)
    let w = crate::wide::long_path(path);
    unsafe {
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let dec = f.CreateDecoderFromFilename(PCWSTR(w.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)?;
        let frame = dec.GetFrame(0)?;
        let (mut fw, mut fh) = (0u32, 0u32);
        frame.GetSize(&mut fw, &mut fh)?;
        let (nw, nh) = fit(fw, fh, max_side);
        let mut src: IWICBitmapSource = frame.cast()?;
        if (nw, nh) != (fw, fh) {
            let sc = f.CreateBitmapScaler()?;
            sc.Initialize(&src, nw, nh, WICBitmapInterpolationModeFant)?;
            src = sc.cast()?;
        }
        let conv = f.CreateFormatConverter()?;
        conv.Initialize(&src, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let stride = nw * 4;
        let mut data = vec![0u8; (stride * nh) as usize];
        conv.CopyPixels(std::ptr::null(), stride, &mut data)?;
        Ok(Decoded { source: DecodedSource::WindowsCodec, frames: vec![(Bgra { width: nw, height: nh, data }, 0)], orientation: 1, exif: Vec::new(), width: fw, height: fh })
    }
}

/// Why a JPEG XL picture cannot be shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JxlProblem {
    /// Windows has no JPEG XL codec that works: it comes from the Microsoft Store.
    NoCodec,
    /// Not a JPEG XL picture, a damaged one, or a file that cannot be opened.
    Unreadable,
}

/// A JPEG XL picture through Windows' codec alone, its longest side at most `max_side`: never the shell's small thumbnail in its place.
pub fn decode_jxl(path: &Path, max_side: u32) -> Result<Bgra, JxlProblem> {
    let failed = match wic(path, max_side) {
        Ok(d) => return d.frames.into_iter().next().map(|(b, _)| b).ok_or(JxlProblem::Unreadable),
        Err(e) => e,
    };
    log::warn!("jpeg xl: {}: {failed:#}", path.display());
    let whole_header = std::fs::File::open(path).ok().and_then(|f| jxl_size(&mut std::io::BufReader::new(f))).is_some();
    Err(jxl_problem(failed.downcast_ref::<windows::core::Error>().map(|e| e.code()), whole_header))
}

/// Windows lists a JPEG XL decoder that does not start until its extension is installed; a Windows without it finds none for the file.
/// It finds none for a file that is no JPEG XL picture either, so the file's own header has the last word.
fn jxl_problem(code: Option<windows::core::HRESULT>, whole_header: bool) -> JxlProblem {
    use windows::Win32::Foundation::{WINCODEC_ERR_COMPONENTINITIALIZEFAILURE, WINCODEC_ERR_COMPONENTNOTFOUND};
    let no_decoder = code.is_some_and(|c| c == WINCODEC_ERR_COMPONENTINITIALIZEFAILURE || c == WINCODEC_ERR_COMPONENTNOTFOUND);
    if no_decoder && whole_header { JxlProblem::NoCodec } else { JxlProblem::Unreadable }
}

/// Kamera RAW dosyasının içine gömülü en büyük JPEG önizleme.
fn raw_embedded_jpeg(bytes: &[u8], max_side: u32, raw_orientation: u8, manage_jpeg: bool) -> anyhow::Result<Decoded> {
    let mut candidates = Vec::new();
    let mut i = 0;
    while i + 3 < bytes.len() {
        if bytes[i] == 0xFF && bytes[i + 1] == 0xD8 && bytes[i + 2] == 0xFF {
            let r = image::ImageReader::with_format(Cursor::new(&bytes[i..]), image::ImageFormat::Jpeg);
            if let Ok((w, h)) = r.into_dimensions() {
                candidates.push((std::cmp::Reverse(u64::from(w) * u64::from(h)), i));
            }
        }
        i += 1;
    }
    candidates.sort_unstable();
    for (_, start) in candidates {
        if let Ok(mut decoded) = with_image_crate_frames(&bytes[start..], max_side, raw_orientation, shrink, false, manage_jpeg) {
            decoded.source = DecodedSource::EmbeddedJpeg;
            return Ok(decoded);
        }
    }
    Err(anyhow!("no usable embedded JPEG"))
}

fn read_at(file: &mut std::fs::File, offset: u64, bytes: &mut [u8]) -> std::io::Result<()> {
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(bytes)
}

/// The entries of one directory as tag and kind and count and the four value bytes read as a number.
/// A short value sits in those bytes. A long value is named by the offset in those bytes.
fn ifd_entries(file: &mut std::fs::File, offset: u32, little: bool) -> Option<Vec<(u16, u16, u32, u32)>> {
    let word = |b: &[u8]| if little { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) };
    let long = |b: &[u8]| {
        let bytes = [b[0], b[1], b[2], b[3]];
        if little { u32::from_le_bytes(bytes) } else { u32::from_be_bytes(bytes) }
    };
    let mut count = [0; 2];
    read_at(file, u64::from(offset), &mut count).ok()?;
    let count = usize::from(word(&count));
    if count > 1024 {
        return None;
    }
    let mut entries = vec![0; count * 12];
    read_at(file, u64::from(offset) + 2, &mut entries).ok()?;
    Some(entries.chunks_exact(12).map(|entry| (word(entry), word(&entry[2..]), long(&entry[4..]), long(&entry[8..]))).collect())
}

/// The large preview an Olympus or OM System camera names in its maker note (#8512).
/// CameraSettings holds a valid flag and the preview start and length. The start counts
/// from the first byte of the maker note in the newer notes and from the file start in
/// the oldest one. The maker note names its own byte order in the newer notes.
fn olympus_preview(file: &mut std::fs::File, maker: (u32, u32), file_little: bool) -> Option<(u32, u32)> {
    let mut head = [0; 16];
    read_at(file, u64::from(maker.0), &mut head).ok()?;
    let order = |bytes: &[u8]| match bytes {
        b"II" => Some(true),
        b"MM" => Some(false),
        _ => None,
    };
    let (base, directory, little) = if head.starts_with(b"OLYMPUS\0") {
        (maker.0, maker.0.checked_add(12)?, order(&head[8..10])?)
    } else if head.starts_with(b"OM SYSTEM\0\0\0") {
        (maker.0, maker.0.checked_add(16)?, order(&head[12..14])?)
    } else if head.starts_with(b"OLYMP\0") {
        (0, maker.0.checked_add(8)?, file_little)
    } else {
        return None;
    };
    let settings = ifd_entries(file, directory, little)?
        .into_iter()
        .find(|(tag, kind, count, _)| *tag == 0x2020 && matches!(kind, 4 | 13) && *count == 1)
        .map(|(_, _, _, value)| base.checked_add(value))??;
    let (mut valid, mut start, mut len) = (0, 0, 0);
    for (tag, kind, count, value) in ifd_entries(file, settings, little)? {
        if kind == 4 && count == 1 {
            match tag {
                0x0100 => valid = value,
                0x0101 => start = value,
                0x0102 => len = value,
                _ => {}
            }
        }
    }
    if valid == 1 && start != 0 && len != 0 { Some((base.checked_add(start)?, len)) } else { None }
}

/// Read only the TIFF directories that can describe a standalone preview JPEG.
fn tiff_previews(file: &mut std::fs::File, header: &[u8; 16]) -> Option<(Vec<(u32, u32)>, Option<u8>)> {
    // An Olympus ORF is a TIFF container with its own magic in place of 42 (#8512).
    let little = match &header[..4] {
        b"II\x2a\0" | b"II\x55\0" | b"IIRO" | b"IIRS" => true,
        b"MM\0\x2a" | b"MMOR" => false,
        _ => return None,
    };
    let word = |b: &[u8]| {
        if little { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) }
    };
    let long = |b: &[u8]| {
        let bytes = [b[0], b[1], b[2], b[3]];
        if little { u32::from_le_bytes(bytes) } else { u32::from_be_bytes(bytes) }
    };
    let mut directories = vec![long(&header[4..])];
    let mut previews = Vec::new();
    let mut orientation = None;
    let mut maker_note = None;
    for index in 0..16 {
        let Some(&offset) = directories.get(index) else {
            break;
        };
        if offset == 0 || directories[..index].contains(&offset) {
            continue;
        }
        let mut count = [0; 2];
        if read_at(file, u64::from(offset), &mut count).is_err() {
            continue;
        }
        let count = usize::from(word(&count));
        if count > 1024 {
            continue;
        }
        let mut entries = vec![0; count * 12 + 4];
        if read_at(file, u64::from(offset) + 2, &mut entries).is_err() {
            continue;
        }
        let (mut jpeg, mut jpeg_len, mut strip, mut strip_len) = (0, 0, 0, 0);
        let (mut compression, mut photometric) = (0, None);
        for entry in entries[..count * 12].chunks_exact(12) {
            let tag = word(entry);
            let kind = word(&entry[2..]);
            let len = long(&entry[4..]);
            let data = &entry[8..];
            if tag == 330 && matches!(kind, 4 | 13) && (2..=16).contains(&len) {
                let mut offsets = vec![0; len as usize * 4];
                if read_at(file, u64::from(long(data)), &mut offsets).is_ok() {
                    directories.extend(offsets.chunks_exact(4).map(long));
                }
            } else if tag == 37500 && kind == 7 && len > 4 {
                // The maker note in the Exif directory names the Olympus preview (#8512).
                maker_note = Some((long(data), len));
            } else if len == 1 {
                let value = match kind {
                    3 => u32::from(word(data)),
                    4 | 13 => long(data),
                    _ => continue,
                };
                match tag {
                    259 => compression = value,
                    262 => photometric = Some(value),
                    273 => strip = value,
                    274 if index == 0 && (1..=8).contains(&value) => orientation = Some(value as u8),
                    279 => strip_len = value,
                    330 => directories.push(value),
                    34665 => directories.push(value),
                    513 => jpeg = value,
                    514 => jpeg_len = value,
                    _ => {}
                }
            }
        }
        if jpeg != 0 && jpeg_len != 0 {
            previews.push((jpeg, jpeg_len));
        }
        // Canon can omit PhotometricInterpretation in IFD0. Later CR2 strips may be sensor data (#4917).
        let canon = index == 0 && header.starts_with(b"II*\0\x10\0\0\0CR\x02\0") && compression == 6 && photometric.is_none();
        if (canon || (matches!(compression, 6 | 7) && matches!(photometric, Some(2 | 6)))) && strip != 0 && strip_len != 0 {
            previews.push((strip, strip_len));
        }
        let next = long(&entries[count * 12..]);
        if next != 0 {
            directories.push(next);
        }
    }
    if let Some(maker) = maker_note
        && let Some(preview) = olympus_preview(file, maker, little)
    {
        previews.push(preview);
    }
    Some((previews, orientation))
}

// Some DNGs have a 960px screen JPEG and a small EXIF thumbnail (#4856).
// Prefer the usual candidates and keep the screen JPEG as a last resort.
fn raw_preview_rank(dng: bool, w: u32, h: u32) -> Option<(bool, u64)> {
    let pixels = u64::from(w) * u64::from(h);
    let small = w.max(h) < 1024;
    (pixels <= 100_000_000 && (!small || (dng && w.max(h) >= 960))).then_some((small, pixels))
}

/// Prefer a bounded read of the JPEG over developing the RAW for a screen preview.
pub fn decode_raw_preview(path: &Path, max_side: u32) -> Option<Decoded> {
    camera_jpeg(path, max_side, None)
}

fn camera_jpeg(path: &Path, max_side: u32, detail: Option<(u8, (u32, u32))>) -> Option<Decoded> {
    let dng = detail.is_none() && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("dng"));
    let mut file = std::fs::File::open(path).ok()?;
    let mut header = [0; 16];
    file.read_exact(&mut header).ok()?;
    let (ranges, raw_orientation) = if &header == b"FUJIFILMCCD-RAW " {
        let mut range = [0; 8];
        read_at(&mut file, 84, &mut range).ok()?;
        (vec![(u32::from_be_bytes(range[..4].try_into().ok()?), u32::from_be_bytes(range[4..].try_into().ok()?))], None)
    } else if &header[4..12] == b"ftypcrx " {
        crate::embedded_thumb::cr3_preview_ranges(&mut file)?
    } else {
        tiff_previews(&mut file, &header)?
    };
    let file_len = file.metadata().ok()?.len();
    let mut candidates = Vec::new();
    for (offset, len) in ranges {
        if !(4..=32 * 1024 * 1024).contains(&len) || u64::from(offset) + u64::from(len) > file_len {
            continue;
        }
        let mut head = vec![0; (len as usize).min(128 * 1024)];
        if read_at(&mut file, u64::from(offset), &mut head).is_err() || !head.starts_with(&[0xff, 0xd8, 0xff]) {
            continue;
        }
        let reader = image::ImageReader::with_format(Cursor::new(head), image::ImageFormat::Jpeg);
        if let Ok((w, h)) = reader.into_dimensions() {
            if let Some(rank) = raw_preview_rank(dng, w, h) {
                if let Some((orientation, size)) = detail {
                    let dims = if (5..=8).contains(&orientation) { (h, w) } else { (w, h) };
                    // Avoid trading full detail for a second small preview or a different crop.
                    if !same_raw_aspect(size, dims) || w.max(h) < size.0.max(size.1).saturating_mul(2) {
                        continue;
                    }
                }
                candidates.push((rank, offset, len));
            }
        }
    }
    // Some cameras embed a sensor-sized JPEG beside the screen preview. Decoding
    // the smaller usable image avoids allocating and resizing the larger one.
    candidates.sort_unstable();
    candidates.dedup();
    if detail.is_some() {
        candidates.reverse();
    }
    for (_, offset, len) in candidates {
        let mut bytes = vec![0; len as usize];
        if read_at(&mut file, u64::from(offset), &mut bytes).is_ok() {
            if let Some((orientation, size)) = detail {
                let Ok(mut decoded) = with_image_crate_frames(&bytes, max_side, orientation, shrink_raw_preview, false, true) else {
                    continue;
                };
                if decoded.orientation != orientation || !same_raw_aspect(size, (decoded.width, decoded.height)) {
                    continue;
                }
                decoded.source = DecodedSource::EmbeddedJpeg;
                return Some(decoded);
            }
            if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("dng"))
                && let Some(rgba) = crate::embedded_thumb::dng_jpeg(&bytes)
            {
                let orientation = raw_orientation.unwrap_or(1);
                let image = orient(DynamicImage::ImageRgba8(rgba), orientation);
                let (width, height) = (image.width(), image.height());
                let frame = to_bgra(shrink_raw_preview(image.into_rgba8(), max_side));
                return Some(Decoded { source: DecodedSource::EmbeddedJpeg, frames: vec![(frame, 0)], orientation, exif: Vec::new(), width, height });
            }
            // An embedded JPEG can carry its own RGB profile, just like a standalone photo (#2171).
            if let Ok(mut decoded) = with_image_crate_frames(&bytes, max_side, raw_orientation.unwrap_or(1), shrink_raw_preview, false, true) {
                decoded.source = DecodedSource::EmbeddedJpeg;
                return Some(decoded);
            }
        }
    }
    None
}

/// A design file's own picture (see `crate::design`) is small (CorelDRAW saves 256 px on the
/// short side): the previewer shows it enlarged smoothly to at least this long side.
const DESIGN_SIDE: u32 = 720;

/// The size a design file's picture is shown at: enlarged to `DESIGN_SIDE`, within `max_side`.
fn design_size(w: u32, h: u32, max_side: u32) -> (u32, u32) {
    let long = w.max(h).max(1);
    let target = DESIGN_SIDE.max(long).min(max_side);
    let s = target as f64 / long as f64;
    (((w as f64 * s).round() as u32).max(1), ((h as f64 * s).round() as u32).max(1))
}

fn design(path: &Path, max_side: u32) -> Option<Decoded> {
    let img = crate::design::preview(path)?;
    let (w, h) = img.dimensions();
    let (dw, dh) = design_size(w, h, max_side);
    let img = if (dw, dh) == (w, h) { img } else { image::imageops::resize(&img, dw, dh, image::imageops::FilterType::CatmullRom) };
    Some(Decoded { source: DecodedSource::Image, frames: vec![(to_bgra(img), 0)], orientation: 1, exif: Vec::new(), width: dw, height: dh })
}

/// `img` in BGRA, its long side at most `max_side` (never enlarged).
pub(crate) fn bgra_within(img: RgbaImage, max_side: u32) -> Bgra {
    to_bgra(shrink(img, max_side))
}

pub(crate) fn raw_jpeg_within(img: RgbaImage, max_side: u32) -> Bgra {
    use fast_image_resize::FilterType::CatmullRom;

    // Each pass rounds and clips to eight bits. Fit rows first to match
    // horizontal-first bicubic sampling at fine colour edges (#5178).
    let h = img.height();
    let (nw, nh) = fit(img.width(), h, max_side);
    let rows = shrink_to(img, nw, h, false, CatmullRom);
    to_bgra(shrink_to(rows, nw, nh, false, CatmullRom))
}

fn psd(bytes: &[u8], max_side: u32) -> anyhow::Result<Decoded> {
    let img = crate::psd_thumb::whole(bytes).context("psd pixels")?;
    let (width, height) = img.dimensions();
    Ok(Decoded { source: DecodedSource::Image, frames: vec![(to_bgra(shrink(img, max_side)), 0)], orientation: 1, exif: Vec::new(), width, height })
}

/// Resmin (EXIF yönüne göre döndürülmüş) boyutu; yalnız başlık okunur, hızlıdır.
pub fn dimensions(path: &Path) -> Option<(u32, u32)> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if crate::design::is_design_ext(&ext) {
        if let Some(img) = crate::design::preview(path) {
            return Some(design_size(img.width(), img.height(), u32::MAX));
        }
    }
    if is_svg(&ext) {
        let bytes = std::fs::read(path).ok()?;
        let tree = resvg::usvg::Tree::from_data(&bytes, &resvg::usvg::Options::default(), &svg_resolvers()).ok()?;
        return Some((tree.size().width().round() as u32, tree.size().height().round() as u32));
    }
    // (issue 1318: read from the file's own header; without Windows' JPEG XL codec the WIC reading below fails and DirectLook's
    // window stayed at 800 × 600 around a picture a thumbnail handler gave)
    if ext == "jxl" {
        if let Some(d) = std::fs::File::open(path).ok().and_then(|f| jxl_size(&mut std::io::BufReader::new(f))) {
            return Some(d);
        }
    }
    if !is_raw(&ext) {
        if let Ok(r) = image::ImageReader::open(path).and_then(|r| r.with_guessed_format()) {
            if let Ok(mut d) = r.into_decoder() {
                let (w, h) = d.dimensions();
                // (a TIFF has no EXIF block here; its orientation is one of its own tags)
                let o = match d.exif_metadata().ok().flatten() {
                    Some(raw) => exif_fields(&raw, 1).0,
                    None => d.orientation().map_or(1, |o| o.to_exif()),
                };
                return Some(if (5..=8).contains(&o) { (h, w) } else { (w, h) });
            }
        }
    }
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::core::PCWSTR;
    crate::shell::ensure_com();
    let w = crate::wide::long_path(path);
    unsafe {
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let dec = f.CreateDecoderFromFilename(PCWSTR(w.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = dec.GetFrame(0).ok()?;
        let (mut fw, mut fh) = (0u32, 0u32);
        frame.GetSize(&mut fw, &mut fh).ok()?;
        Some((fw, fh))
    }
}

/// The size of a WebP or JPEG XL picture from its header alone, without Windows' codecs; `None` for every other file.
pub(crate) fn web_picture_size(path: &Path) -> Option<(u32, u32)> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let file = || std::fs::File::open(path).ok().map(std::io::BufReader::new);
    match ext.as_str() {
        "webp" => image::ImageReader::new(file()?).with_guessed_format().ok()?.into_dimensions().ok(),
        "jxl" => jxl_size(&mut file()?),
        _ => None,
    }
}

/// A JPEG XL picture's size as shown (width, height): from the codestream's SizeHeader and the orientation in its ImageMetadata
/// (ISO/IEC 18181-1), in a bare codestream or inside the box container (`jxlc`, or the first `jxlp`). None for anything else.
fn jxl_size<R: Read + Seek>(r: &mut R) -> Option<(u32, u32)> {
    jxl_header(r).map(|(size, _)| size)
}

pub(crate) fn jxl_header<R: Read + Seek>(r: &mut R) -> Option<((u32, u32), Option<(u8, bool)>)> {
    let mut sig = [0u8; 12];
    let mut b = [0u8; 48];
    let mut limit = b.len();
    r.read_exact(&mut sig[..2]).ok()?;
    let start = if sig[..2] == [0xff, 0x0a] {
        0
    } else {
        r.read_exact(&mut sig[2..]).ok()?;
        if sig != [0, 0, 0, 0x0c, b'J', b'X', b'L', b' ', 0x0d, 0x0a, 0x87, 0x0a] {
            return None;
        }
        // walk the boxes to the codestream (a large Exif box may come first, so by seeking rather than reading)
        let mut at = 12u64;
        let mut found = None;
        for _ in 0..64 {
            r.seek(SeekFrom::Start(at)).ok()?;
            let mut h = [0u8; 8];
            r.read_exact(&mut h).ok()?;
            let (mut size, mut head) = (u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64, 8u64);
            if size == 1 {
                let mut l = [0u8; 8];
                r.read_exact(&mut l).ok()?;
                size = u64::from_be_bytes(l);
                head = 16;
            }
            if matches!(&h[4..8], b"jxlc" | b"jxlp") {
                if &h[4..8] == b"jxlp" {
                    let mut index = [0; 4];
                    r.read_exact(&mut index).ok()?;
                    if u32::from_be_bytes(index) & 0x7fff_ffff != 0 { return None; }
                    head += 4;
                }
                if size != 0 { limit = size.checked_sub(head)?.min(limit as u64) as usize; }
                found = Some(at.checked_add(head)?);
                break;
            }
            if size < head { return None; }
            at = at.checked_add(size)?;
        }
        found?
    };
    r.seek(SeekFrom::Start(start)).ok()?;
    let n = r.read(&mut b[..limit]).ok()?;
    if n < 4 || b[..2] != [0xff, 0x0a] {
        return None;
    }
    // the fields are packed least significant bit first
    let mut pos = 16usize;
    let mut bits = |k: usize| -> Option<u32> {
        let mut v = 0u32;
        for i in 0..k {
            let byte = *b.get((pos + i) / 8).filter(|_| (pos + i) / 8 < n)?;
            v |= u32::from((byte >> ((pos + i) % 8)) & 1) << i;
        }
        pos += k;
        Some(v)
    };
    let small = bits(1)? == 1;
    let side = |bits: &mut dyn FnMut(usize) -> Option<u32>| -> Option<u32> {
        if small {
            return Some((bits(5)? + 1) * 8);
        }
        let width = [9, 13, 18, 30][bits(2)? as usize];
        Some(bits(width)? + 1)
    };
    let h = side(&mut bits)?;
    let ratio = bits(3)?;
    let w = match ratio {
        0 => side(&mut bits)?,
        _ => {
            let (num, den) = [(1, 1), (12, 10), (4, 3), (3, 2), (16, 9), (5, 4), (2, 1)][ratio as usize - 1];
            (u64::from(h) * num / den) as u32
        }
    };
    // ImageMetadata: all_default, then extra_fields, then the orientation (1-8) if there are extra fields
    let default = bits(1);
    let extra = default == Some(0) && bits(1) == Some(1);
    let orientation = if extra { bits(3).unwrap_or(0) + 1 } else { 1 };
    let size = if orientation > 4 { (h, w) } else { (w, h) };
    let depth = match default {
        Some(1) => Some((8, false)),
        Some(0) => jxl_sample_bits(&mut bits, extra),
        _ => None,
    };
    Some((size, depth))
}

fn jxl_sample_bits(mut bits: impl FnMut(usize) -> Option<u32>, extra: bool) -> Option<(u8, bool)> {
    // Skip optional intrinsic size, preview and animation before BitDepth.
    if extra {
        for preview in [false, true] {
            if bits(1)? == 0 { continue; }
            let small = bits(1)? != 0;
            for axis in 0..2 {
                if axis == 1 && bits(3)? != 0 { break; }
                let width = match (preview, small) {
                    (false, true) => 5,
                    (false, false) => [9, 13, 18, 30][bits(2)? as usize],
                    (true, true) => [0, 0, 5, 9][bits(2)? as usize],
                    (true, false) => [6, 8, 10, 12][bits(2)? as usize],
                };
                bits(width)?;
            }
        }
        if bits(1)? != 0 {
            for widths in [[0, 0, 10, 30], [0, 0, 8, 10], [0, 3, 16, 32]] {
                let width = widths[bits(2)? as usize];
                bits(width)?;
            }
            bits(1)?;
        }
    }
    let float = bits(1)? != 0;
    let code = bits(2)? as usize;
    let depth = if code == 3 { 1 + bits(6)? } else if float { [32, 16, 24][code] } else { [8, 10, 12][code] };
    if float {
        let exp = bits(4)? + 1;
        if !(2..=8).contains(&exp) || !(2..=23).contains(&depth.checked_sub(exp + 1)?) { return None; }
    } else if depth > 31 { return None; }
    Some((depth as u8, float))
}

/// Resmi tam çözünürlükte (en uzun kenar en çok `max_side`) çözer; sırayla dener.
pub fn decode_full(path: &Path, max_side: u32) -> anyhow::Result<Decoded> {
    decode_full_with_orientation(path, max_side, None, Some(crate::thumbs::Kind::Thumbnail))
}

/// The picture of `path` at its own size, for the converter: the same decoders as [`decode_full`], but never the shell's thumbnail
/// or icon in its place. A file nothing here can decode is an error: written out as a small thumbnail it would look like a
/// conversion that worked.
pub fn decode_whole(path: &Path) -> anyhow::Result<Decoded> {
    decode_full_with_orientation(path, u32::MAX, None, None)
}

/// An SVG file drawn for the converter at the size asked for (its longest side, up to 4096; a small drawing is drawn at 1024 at
/// least, as for viewing): an error for a file that is no SVG, never the shell's thumbnail in its place.
pub fn decode_svg_whole(path: &Path, max_side: u32) -> anyhow::Result<Decoded> {
    let bytes = std::fs::read(path).with_context(|| path.display().to_string())?;
    svg_sized(&bytes, max_side, true)
}

pub fn decode_picture(path: &Path, max_side: u32) -> anyhow::Result<Decoded> {
    decode_full_with_orientation(path, max_side, None, Some(crate::thumbs::Kind::ThumbnailOnly))
}

/// A camera RAW file's whole picture for the converter: through Windows' RAW codec only, turned as the camera says. An error, not the
/// small preview inside the file (`decode_whole` falls back to that one for viewing), when the codec cannot read it.
pub fn decode_raw_whole(path: &Path) -> anyhow::Result<Decoded> {
    let orientation = raw_container_orientation(path).unwrap_or(1);
    wic(path, u32::MAX).and_then(|d| orient_raw_wic(d, orientation, None)).map_err(|e| {
        log::warn!("convert: RAW codec: {}: {e:#}", path.display());
        anyhow::anyhow!(crate::tr::tr("Bu RAW dosyasının tam resmi okunamadı: Windows'un \"Ham Görüntü Uzantısı\" gerekli (Microsoft Store)"))
    })
}

pub fn decode_raw_detail(path: &Path, max_side: u32, preview_orientation: u8, preview_size: (u32, u32)) -> anyhow::Result<Decoded> {
    // A Sony ARW can carry both screen and large camera JPEGs. Switching from
    // the first to Windows' RAW rendering can change exposure and colour (#598).
    if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("arw"))
        && let Some(detail) = camera_jpeg(path, max_side, Some((preview_orientation, preview_size)))
    {
        return Ok(detail);
    }
    decode_full_with_orientation(path, max_side, Some((preview_orientation, preview_size)), None)
}

// Allow for the rounding and border pixels of camera-generated previews.
pub fn same_raw_aspect((w, h): (u32, u32), (nw, nh): (u32, u32)) -> bool {
    let a = u64::from(nw) * u64::from(h);
    let b = u64::from(w) * u64::from(nh);
    a != 0 && b != 0 && a.abs_diff(b) <= a.max(b) / 100
}

fn raw_container_orientation(path: &Path) -> Option<u8> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut header = [0; 16];
    file.read_exact(&mut header).ok()?;
    tiff_previews(&mut file, &header)?.1
}

fn orient_raw_wic(mut decoded: Decoded, orientation: u8, preview_size: Option<(u32, u32)>) -> anyhow::Result<Decoded> {
    let swaps_axes = (5..=8).contains(&orientation);
    if orientation == 1
        || (swaps_axes && preview_size.is_some_and(|size| same_raw_aspect(size, (decoded.width, decoded.height))))
    {
        return Ok(decoded);
    }
    let (pixels, delay) = decoded.frames.pop().context("missing WIC frame")?;
    let image = RgbaImage::from_raw(pixels.width, pixels.height, pixels.data).context("invalid WIC frame")?;
    let image = orient(DynamicImage::ImageRgba8(image), orientation).into_rgba8();
    let (width, height) = image.dimensions();
    decoded.frames.push((Bgra { width, height, data: image.into_raw() }, delay));
    if swaps_axes {
        std::mem::swap(&mut decoded.width, &mut decoded.height);
    }
    decoded.orientation = orientation;
    Ok(decoded)
}

/// One frame per side. Use the pane's orientation and colour handling for ordinary photos.
/// Large TIFFs can go straight through WIC without reading the entire file into a buffer.
pub fn comparison_picture(path: &Path, size: u32) -> Option<Bgra> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if !is_raw(&ext) {
        if crate::pane_picture::handles(path) {
            return crate::pane_picture::decode(path, size).ok();
        }
        return own_picture_thumbnail(path, size);
    }

    // Prefer the camera preview. If unavailable, try the installed codec without
    // buffering the whole RAW or mistaking a shell icon for a photograph.
    if ext == "cr3" {
        if let Some(b) = crate::embedded_thumb::thumbnail(path, size) {
            return Some(b);
        }
    } else if let Some(d) = decode_raw_preview(path, size) {
        return d.frames.into_iter().next().map(|(b, _)| b);
    }
    let orientation = raw_container_orientation(path).unwrap_or(1);
    let d = orient_raw_wic(wic(path, size).ok()?, orientation, None).ok()?;
    d.frames.into_iter().next().map(|(b, _)| b)
}

/// A picture's thumbnail from our own decoders alone, its longer side at most `size`, turned upright: for when the shell gives none.
///
/// Bounded on purpose (a private security report, 2026-12-15): this runs for every row of a folder nobody clicked in, so a file is
/// not read at all beyond [`OWN_THUMBNAIL_MAX_FILE`], and of an animation only the first frame is decoded.
pub(crate) fn own_picture_thumbnail(path: &Path, size: u32) -> Option<Bgra> {
    if std::fs::metadata(path).ok()?.len() > OWN_THUMBNAIL_MAX_FILE {
        return None;
    }
    // (upright and in its own colours, which the image crate leaves out for a TIFF)
    if crate::thumbs::is_tiff(path) && let Some(d) = tiff(path, size) {
        return d.frames.into_iter().next().map(|(b, _)| b);
    }
    let bytes = std::fs::read(path).ok()?;
    let decoded = with_image_crate_frames(&bytes, size, 1, shrink, false, false).or_else(|_| wic(path, size)).ok()?;
    decoded.frames.into_iter().next().map(|(b, _)| b)
}

/// The same from a picture's bytes, such as the cover inside a video.
pub(crate) fn picture_of_bytes(bytes: &[u8], size: u32) -> Option<Bgra> {
    let decoded = with_image_crate_frames(bytes, size, 1, shrink, false, false).ok()?;
    decoded.frames.into_iter().next().map(|(b, _)| b)
}

/// Windows' thumbnail of a TIFF, turned as the file's orientation says. Only the file's header is read.
pub(crate) fn tiff_upright(path: &Path, picture: Bgra) -> Bgra {
    let Some(orientation @ 2..=8) = raw_container_orientation(path) else { return picture };
    // (should a Windows turn it itself: a picture that stands where the file's lies is upright already)
    if orientation >= 5
        && image::image_dimensions(path).is_ok_and(|(w, h)| w != h && w.cmp(&h) == picture.height.cmp(&picture.width))
    {
        return picture;
    }
    let Bgra { width, height, data } = picture;
    // (the channels' order does not matter for turning)
    let Some(image) = RgbaImage::from_raw(width, height, data) else { return Bgra { width: 0, height: 0, data: Vec::new() } };
    let image = orient(DynamicImage::ImageRgba8(image), orientation).into_rgba8();
    let (width, height) = image.dimensions();
    Bgra { width, height, data: image.into_raw() }
}

/// The largest picture file our own decoders make a thumbnail of (a 100-megapixel JPEG or a layered TIFF fits; beyond it the row
/// keeps its icon).
const OWN_THUMBNAIL_MAX_FILE: u64 = 256 << 20;

// Neither codec uses the image crate's byte buffer. Confirm the signature
// before skipping that decoder so a renamed PNG still opens as a PNG.
fn native_photo_header(ext: &str, mut input: impl Read) -> bool {
    let mut sig = [0; 12];
    if input.read_exact(&mut sig).is_err() { return false; }
    match ext {
        "jxl" => sig.starts_with(&[0xff, 0x0a]) || &sig == b"\0\0\0\x0cJXL \r\n\x87\n",
        "heic" | "heif" | "hif" => &sig[4..8] == b"ftyp" && matches!(&sig[8..], b"heic" | b"heix"),
        _ => false,
    }
}

fn decode_full_with_orientation(
    path: &Path,
    max_side: u32,
    raw_preview: Option<(u8, (u32, u32))>,
    shell_fallback: Option<crate::thumbs::Kind>,
) -> anyhow::Result<Decoded> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    // (before reading the file: a CorelDRAW file is tens of MB, its picture one small entry)
    if crate::design::is_design_ext(&ext) {
        if let Some(d) = design(path, max_side) {
            return Ok(d);
        }
    }
    // (before reading the file: a PSB can be multi-GB on NAS;
    // stream header/merged rows for .psb while keeping ordinary .psd files on the full-resolution path below)
    if ext == "psb" {
        if let Some(b) = crate::psd_thumb::thumbnail(path, max_side.min(2048)) {
            let (width, height) = (b.width, b.height);
            return Ok(Decoded { source: DecodedSource::Image, frames: vec![(b, 0)], orientation: 1, exif: Vec::new(), width, height });
        }
    }
    let raw = is_raw(&ext);
    let mut raw_orientation = 1;
    if raw {
        raw_orientation = raw_container_orientation(path).or(raw_preview.map(|(orientation, _)| orientation)).unwrap_or(1);
        let preview_size = raw_preview.map(|(_, size)| size);
        if let Ok(decoded) = wic(path, max_side).and_then(|decoded| orient_raw_wic(decoded, raw_orientation, preview_size))
            && preview_size.is_none_or(|size| same_raw_aspect(size, (decoded.width, decoded.height)))
        {
            return Ok(decoded);
        }
    }
    // (never for the converter, which gets the picture's own samples)
    if shell_fallback.is_some() && matches!(ext.as_str(), "tif" | "tiff") && let Some(d) = tiff(path, max_side) {
        return Ok(d);
    }
    // DirectLook used to keep the entire compressed photo in memory while
    // WIC opened it again and allocated the full decoded frame.
    let native = shell_fallback.is_some() && matches!(ext.as_str(), "jxl" | "heic" | "heif" | "hif")
        && std::fs::File::open(path).is_ok_and(|f| native_photo_header(&ext, f));
    let mut bytes = if native { Vec::new() } else {
        std::fs::read(path).with_context(|| path.display().to_string())?
    };
    if is_svg(&ext) {
        return svg(&bytes, max_side);
    }
    if !raw && !native {
        let decoded = if shell_fallback.is_some() {
            with_image_crate(&bytes, max_side)
        } else {
            // Keep the converter's original samples.
            with_image_crate_oriented(&bytes, max_side, 1, shrink)
        };
        if let Ok(d) = decoded {
            return Ok(d);
        }
    }
    if !raw {
        // (Windows' codec opens the file itself: only the Photoshop reader below still needs these bytes, issue 8952)
        if ext != "psd" && ext != "psb" {
            bytes = Vec::new();
        }
        if let Ok(d) = wic(path, max_side) {
            return Ok(d);
        }
    }
    if raw {
        let viewing = shell_fallback.is_some() || raw_preview.is_some();
        if let Ok(d) = raw_embedded_jpeg(&bytes, max_side, raw_orientation, viewing) {
            return Ok(d);
        }
    }
    if ext == "psd" || ext == "psb" {
        if let Ok(d) = psd(&bytes, max_side) {
            return Ok(d);
        }
    }
    let Some(kind) = shell_fallback else {
        return Err(anyhow!("no decodable detail image"));
    };
    let t = crate::thumbs::get_image(path, max_side.min(1024), kind)?;
    let (width, height) = (t.width, t.height);
    let source = if matches!(kind, crate::thumbs::Kind::ThumbnailOnly) { DecodedSource::ShellThumbnail } else { DecodedSource::ShellImage };
    Ok(Decoded { source, frames: vec![(t, 0)], orientation: 1, exif: Vec::new(), width, height })
}

#[cfg(test)]
mod tests {
    #[test]
    fn native_jxl_and_heic_preview_requires_a_matching_header() {
        use super::native_photo_header;
        assert!(native_photo_header("jxl", &b"\0\0\0\x0cJXL \r\n\x87\n"[..]));
        assert!(native_photo_header("jxl", &b"\xff\x0a1234567890"[..]));
        assert!(native_photo_header("heic", &b"\0\0\0\x18ftypheic"[..]));
        assert!(native_photo_header("hif", &b"\0\0\0\x18ftypheix"[..]));
        assert!(!native_photo_header("heic", &b"\0\0\0\x18ftypmif1"[..]));
        assert!(!native_photo_header("heif", &b"\0\0\0\x18ftypavif"[..]));
        assert!(!native_photo_header("jxl", &b"\x89PNG\r\n\x1a\n1234"[..]));
        assert!(!native_photo_header("jxl", &b"\xff\x0a"[..]));
    }

    /// Every grey there is, with its alpha running the other way: the direct way gives the bytes `image` gives.
    #[test]
    fn grey_pictures_become_the_colours_image_makes_of_them() {
        use image::DynamicImage;
        let g8: Vec<u8> = (0..=255).collect();
        let g16: Vec<u16> = (0..=65535).collect();
        let la8 = g8.iter().flat_map(|&g| [g, 255 - g]).collect();
        let la16 = g16.iter().flat_map(|&g| [g, 65535 - g]).collect();
        for img in [
            DynamicImage::ImageLuma8(image::ImageBuffer::from_raw(16, 16, g8).unwrap()),
            DynamicImage::ImageLumaA8(image::ImageBuffer::from_raw(16, 16, la8).unwrap()),
            DynamicImage::ImageLuma16(image::ImageBuffer::from_raw(256, 256, g16).unwrap()),
            DynamicImage::ImageLumaA16(image::ImageBuffer::from_raw(256, 256, la16).unwrap()),
        ] {
            let kind = img.color();
            assert!(super::rgba8(img.clone()) == img.into_rgba8(), "{kind:?}");
        }
    }

    #[test]
    fn a_missing_jpeg_xl_codec_is_told_from_a_damaged_file() {
        use super::{JxlProblem::*, jxl_problem};
        use windows::Win32::Foundation::{E_FAIL, WINCODEC_ERR_COMPONENTINITIALIZEFAILURE as NOT_STARTED, WINCODEC_ERR_COMPONENTNOTFOUND as NOT_FOUND};
        for code in [NOT_STARTED, NOT_FOUND] {
            assert_eq!(jxl_problem(Some(code), true), NoCodec);
            assert_eq!(jxl_problem(Some(code), false), Unreadable, "no JPEG XL picture: a codec would not help");
        }
        assert_eq!(jxl_problem(Some(E_FAIL), true), Unreadable, "the codec is there and gave up on the file");
        assert_eq!(jxl_problem(None, true), Unreadable);
        // through Windows, with or without the codec
        let file = std::env::temp_dir().join(format!("rf-broken-{}.jxl", std::process::id()));
        std::fs::write(&file, b"not a picture").unwrap();
        let read = super::decode_jxl(&file, 256).err();
        std::fs::remove_file(&file).unwrap();
        assert_eq!(read, Some(Unreadable));
        assert_eq!(super::decode_jxl(&file, 256).err(), Some(Unreadable), "a file that is gone");
    }

    /// 54 bytes that ask for 65,535 x 2,147,483,647 pixels: an error, where the program ended before.
    #[test]
    fn a_header_that_asks_for_terabytes_is_an_error() {
        let mut b = b"BM".to_vec();
        for v in [54i32, 0, 54, 40, 65535, -2147483647] {
            b.extend(v.to_le_bytes());
        }
        b.extend([1, 0, 24, 0]);
        b.extend([0; 24]);
        assert_eq!(b.len(), 54);
        assert!(super::with_image_crate(&b, 256).is_err());
    }

    /// An SVG's `<image href>` naming a file on the disk draws nothing: only pictures inside the file are drawn.
    #[test]
    fn an_svg_does_not_draw_a_file_its_image_names() {
        let dir = std::env::temp_dir().join(format!("rf-svg-href-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("red.png");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255])).save(&png).unwrap();
        let href = png.display().to_string().replace('&', "&amp;");
        let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><image width="8" height="8" href="{href}"/></svg>"#);
        let d = super::svg_sized(svg.as_bytes(), 16, true).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(d.frames[0].0.data.chunks_exact(4).all(|p| p[3] == 0), "the file's pixels were drawn");
        // (a picture inside the file still is)
        let mut data = Vec::new();
        image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255])).write_to(&mut std::io::Cursor::new(&mut data), image::ImageFormat::Png).unwrap();
        let b64: String = data
            .chunks(3)
            .flat_map(|c| {
                const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
                let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
                (0..4).map(move |i| if i <= c.len() { A[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' })
            })
            .collect();
        let inline = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><image width="8" height="8" href="data:image/png;base64,{b64}"/></svg>"#);
        let d = super::svg_sized(inline.as_bytes(), 16, true).unwrap();
        assert!(d.frames[0].0.data.chunks_exact(4).any(|p| p[3] == 255));
    }

    /// A drawing that declares a huge size is drawn no bigger than asked.
    #[test]
    fn a_huge_svg_is_drawn_at_the_size_asked() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="2000000" height="2000000"><rect width="100%" height="100%" fill="red"/></svg>"#;
        let d = super::svg_sized(svg.as_bytes(), 256, false).unwrap();
        assert!(d.frames[0].0.width <= 256 && d.frames[0].0.height <= 256, "{}x{}", d.frames[0].0.width, d.frames[0].0.height);
    }

    /// Issue 1318: a JPEG XL file's size comes from its own header, so DirectLook fits the window to it even where Windows has no
    /// JPEG XL codec (the picture then came from a thumbnail handler and the window stayed at 800 × 600).
    #[test]
    fn a_jpeg_xl_header_gives_the_picture_size() {
        let rgb16 = [0xff, 0x0a, 0xc2, 0xa9, 0xa8, 0xfa, 0xe3, 0x27, 0x21, 0x93, 0x0b, 0x01];
        assert_eq!(super::jxl_header(&mut std::io::Cursor::new(rgb16)), Some(((8150, 5433), Some((16, false)))));
        assert_eq!(super::jxl_header(&mut std::io::Cursor::new(&rgb16[..7])), Some(((8150, 5433), None)));
        assert_eq!(super::jxl_header(&mut std::io::Cursor::new([0xff, 0x0a, 0xff, 0x03])), Some(((512, 256), Some((8, false)))));
        use super::jxl_size;
        use std::io::Cursor;
        // bare codestreams made by our own encoder (rf-jxl): 1234 × 567, 64 × 64
        assert_eq!(jxl_size(&mut Cursor::new([0xff, 0x0a, 0xb2, 0x11, 0x28, 0x9a, 0x0c, 0xe0, 0x1b])), Some((1234, 567)));
        assert_eq!(jxl_size(&mut Cursor::new([0xff, 0x0a, 0xf8, 0x01, 0x7e, 0x0c, 0xe0, 0x1b])), Some((64, 64)));
        // a small header with a 2:1 ratio (256 high, 512 wide), default metadata
        assert_eq!(jxl_size(&mut Cursor::new([0xff, 0x0a, 0xff, 0x03])), Some((512, 256)));
        // the same turned by its orientation (6: 90°): width and height swap, as for a JPEG's EXIF
        assert_eq!(jxl_size(&mut Cursor::new([0xff, 0x0a, 0xff, 0x2d])), Some((256, 512)));
        // in the ISO box container: the codestream in a jxlc box, or in a jxlp box after its index
        let mut boxed = vec![0, 0, 0, 0x0c, b'J', b'X', b'L', b' ', 0x0d, 0x0a, 0x87, 0x0a];
        boxed.extend_from_slice(&[0, 0, 0, 0x14, b'f', b't', b'y', b'p', b'j', b'x', b'l', b' ', 0, 0, 0, 0, b'j', b'x', b'l', b' ']);
        let mut c = boxed.clone();
        c.extend_from_slice(&[0, 0, 0, 0x0e, b'j', b'x', b'l', b'c', 0xff, 0x0a, 0xf8, 0x01, 0x7e, 0x0c]);
        assert_eq!(jxl_size(&mut Cursor::new(c)), Some((64, 64)));
        let mut p = boxed.clone();
        p.extend_from_slice(&[0, 0, 0, 0x12, b'j', b'x', b'l', b'p', 0, 0, 0, 0, 0xff, 0x0a, 0xf8, 0x01, 0x7e, 0x0c]);
        assert_eq!(jxl_size(&mut Cursor::new(p)), Some((64, 64)));
        // not a JPEG XL file, or one cut short
        assert_eq!(jxl_size(&mut Cursor::new(b"\x89PNG\r\n\x1a\n".to_vec())), None);
        assert_eq!(jxl_size(&mut Cursor::new(boxed)), None);
    }

    #[test]
    fn a_raw_file_the_codec_cannot_read_is_an_error_never_its_preview() {
        let dir = std::env::temp_dir().join(format!("rf-raw-whole-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("broken.arw");
        // a JPEG's start and then nothing: what the viewer's fallback would make a picture of
        std::fs::write(&fake, [0xFF, 0xD8, 0xFF, 0xE0, 0, 16, b'J', b'F', b'I', b'F', 0, 1]).unwrap();
        assert!(super::decode_raw_whole(&fake).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    use super::*;

    fn data(name: &str) -> std::path::PathBuf {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)
    }

    /// Issue 1001: an SVG gets a thumbnail of its own, fitted into the size asked for.
    #[test]
    fn an_svg_gets_a_thumbnail_of_its_size() {
        let b = svg_thumbnail(&data("look/a.svg"), 96).expect("a thumbnail");
        assert!(b.width.max(b.height) <= 96 && b.width.max(b.height) >= 48, "{}x{}", b.width, b.height);
        assert!(b.data.chunks_exact(4).any(|p| p[3] > 0), "something is drawn");
        assert!(svg_thumbnail(&data("look/a.png"), 96).is_none(), "a picture that is no SVG gives none");
    }

    /// Issue 7796: what WinCC Unified adds to an SVG does not keep the drawing from being read. The binding in `fill` stands in its own
    /// namespace, beside the plain colour.
    #[test]
    fn a_siemens_svghmi_is_drawn_as_the_svg_it_is() {
        let path = std::env::temp_dir().join(format!("rf-hmi-{}.svghmi", std::process::id()));
        let text = r##"<?xml version="1.0" encoding="utf-8"?>
<svg xmlns="http://www.w3.org/2000/svg" xmlns:hmi="http://svg.siemens.com/hmi/" xmlns:hmi-bind="http://svg.siemens.com/hmi/bind/" viewBox="0 0 40 20">
<hmi:self type="widget" displayName="Valve" name="extended.Valve" version="1.0.0" performanceClass="L"><hmi:paramDef name="Color" type="HmiColor" default="0xFFFF0000"/></hmi:self>
<rect width="40" height="20" fill="#ff0000" hmi-bind:fill="{{Converter.RGBA(ParamProps.Color)}}"/></svg>"##;
        std::fs::write(&path, text).unwrap();
        let (size, full, small) = (dimensions(&path), decode_full(&path, 4096), svg_thumbnail(&path, 40));
        let _ = std::fs::remove_file(&path);
        assert_eq!(size, Some((40, 20)));
        assert!(full.is_ok());
        let small = small.expect("a thumbnail");
        let middle = ((small.height / 2 * small.width + small.width / 2) * 4) as usize;
        assert_eq!(small.data[middle..middle + 4], [0, 0, 255, 255], "the red box");
    }

    #[test]
    fn decodes_common_formats() {
        for f in ["look/a.png", "look/a.jpg", "look/a.webp", "look/a.gif", "look/a.svg"] {
            let d = decode_full(&data(f), 4096).unwrap();
            assert!(d.frames[0].0.width > 0, "{f}");
        }
    }

    #[test]
    fn animated_gif_has_frames() {
        let d = decode_full(&data("look/anim.gif"), 4096).unwrap();
        assert_eq!(d.frames.len(), 3);
        assert_eq!(d.frames[0].1, 100);
    }

    #[test]
    fn the_frames_of_an_animation_are_counted_without_decoding() {
        use image::ImageFormat::{Png, WebP};
        let webp = |chunks: &[(&[u8; 4], u32, usize)]| {
            let mut b = b"RIFF\0\0\0\0WEBP".to_vec();
            for (name, size, data) in chunks {
                b.extend_from_slice(*name);
                b.extend_from_slice(&size.to_le_bytes());
                b.extend(vec![0; *data]);
            }
            b
        };
        let film = webp(&[(b"VP8X", 10, 10), (b"ANMF", 5, 6), (b"ANMF", 4, 4), (b"EXIF", 2, 2)]);
        assert_eq!(super::frames_inside(&film, WebP), 2, "an odd size is padded");
        assert_eq!(super::frames_inside(&webp(&[(b"ANMF", u32::MAX, 0), (b"ANMF", 4, 4)]), WebP), 1, "a size past the end ends it");
        assert_eq!(super::frames_inside(b"RIFF", WebP), 0);
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        for (name, size) in [(b"acTL", 8u32), (b"fcTL", 26), (b"IDAT", 3), (b"fcTL", 26), (b"fdAT", 7), (b"IEND", 0)] {
            png.extend_from_slice(&size.to_be_bytes());
            png.extend_from_slice(name);
            png.extend(vec![0xff; size as usize + 4]);
        }
        assert_eq!(super::frames_inside(&png, Png), 2, "not the number in acTL");
    }

    #[test]
    fn the_pictures_of_a_gif_are_counted_without_decoding() {
        let count = |b: &[u8]| super::frames_inside(b, image::ImageFormat::Gif);
        let film = std::fs::read(data("look/anim.gif")).unwrap();
        assert_eq!(count(&film), 3);
        assert_eq!(count(&std::fs::read(data("look/a.gif")).unwrap()), 1);
        for end in 0..film.len() {
            assert_eq!(count(&film[..end]), 0, "cut after {end} bytes");
        }
        // two pictures, the second with colours of its own; an extension between them
        let mut made = b"GIF89a\x01\0\x01\0\0\0\0".to_vec();
        made.extend_from_slice(b"\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02\x44\x01\0");
        made.extend_from_slice(b"\x21\xf9\x04\0\0\0\0\0");
        made.extend_from_slice(b"\x2c\0\0\0\0\x01\0\x01\0\x80\x3b\x3b\x3b\x3b\x3b\x3b\x02\x02\x44\x01\0\x3b");
        assert_eq!(count(&made), 2);
        made[28] = 0x55;
        assert_eq!(count(&made), 0, "no block starts like that");
    }

    #[test]
    fn an_animation_gives_the_same_frames_one_by_one() {
        let whole = decode_full(&data("look/anim.gif"), 4096).unwrap().frames;
        let film = super::Animation::open(&data("look/anim.gif")).unwrap();
        // (twice: a long film is read again for every round)
        for _ in 0..2 {
            let frames: Vec<_> = film.frames(4096).collect();
            assert_eq!(frames.len(), whole.len());
            assert!(frames.iter().zip(&whole).all(|(a, b)| a.0.data == b.0.data && a.1 == b.1));
        }
        for still in ["look/a.png", "look/a.webp", "look/rot6.jpg", "look/missing.gif"] {
            assert!(super::Animation::open(&data(still)).is_none(), "{still}");
        }
    }

    #[test]
    fn exif_orientation_read() {
        let d = decode_full(&data("look/rot6.jpg"), 4096).unwrap();
        assert_eq!(d.orientation, 6);
        assert!(d.exif.iter().any(|(k, v)| k == "Model" && v.contains("Test Kamera")), "{:?}", d.exif);
    }

    #[test]
    fn only_the_first_cr2_strip_can_omit_the_photometric_tag() {
        let path = std::env::temp_dir().join(format!("rf-look-strip-{}.cr2", std::process::id()));
        let mut bytes = b"II*\0\x10\0\0\0CR\x02\0\0\0\0\0".to_vec();
        for (offset, next) in [(1024u32, 58u32), (8192, 0)] {
            bytes.extend(3u16.to_le_bytes());
            for (tag, kind, value) in [(259u16, 3u16, 6), (273, 4, offset), (279, 4, 4096)] {
                bytes.extend(tag.to_le_bytes());
                bytes.extend(kind.to_le_bytes());
                bytes.extend(1u32.to_le_bytes());
                bytes.extend(value.to_le_bytes());
            }
            bytes.extend(next.to_le_bytes());
        }
        std::fs::write(&path, &bytes).unwrap();
        let mut file = std::fs::File::open(&path).unwrap();
        let mut header = [0; 16];
        file.read_exact(&mut header).unwrap();
        assert_eq!(tiff_previews(&mut file, &header).unwrap().0, [(1024, 4096)]);
        header[8] = 0;
        assert!(tiff_previews(&mut file, &header).unwrap().0.is_empty());
        drop(file);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn raw_tiff_preview_prefers_the_smaller_usable_jpeg_and_uses_container_orientation() {
        use std::io::Write;
        let path = std::env::temp_dir().join(format!("rf-raw-preview-{}.dng", std::process::id()));
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(b"II\x2a\0\x08\0\0\0").unwrap();
        for (ifd, next, jpeg_offset, width, height) in [(8_u32, 128_u32, 1024_u32, 1600, 1200), (128, 0, 65_536, 1200, 800)] {
            let mut jpeg = Vec::new();
            image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
                .encode(&vec![64; (width * height * 3) as usize], width, height, image::ExtendedColorType::Rgb8)
                .unwrap();
            file.seek(SeekFrom::Start(u64::from(ifd))).unwrap();
            file.write_all(&3_u16.to_le_bytes()).unwrap();
            for (tag, kind, value) in [(274_u16, 3_u16, 6), (513, 4, jpeg_offset), (514, 4, jpeg.len() as u32)] {
                file.write_all(&tag.to_le_bytes()).unwrap();
                file.write_all(&kind.to_le_bytes()).unwrap();
                file.write_all(&1_u32.to_le_bytes()).unwrap();
                file.write_all(&value.to_le_bytes()).unwrap();
            }
            file.write_all(&next.to_le_bytes()).unwrap();
            file.seek(SeekFrom::Start(u64::from(jpeg_offset))).unwrap();
            file.write_all(&jpeg).unwrap();
        }
        drop(file);
        let decoded = decode_raw_preview(&path, 1024);
        assert_eq!(raw_container_orientation(&path), Some(6));
        std::fs::remove_file(path).unwrap();
        let decoded = decoded.unwrap();
        assert_eq!(decoded.source, DecodedSource::EmbeddedJpeg);
        assert_eq!((decoded.width, decoded.height, decoded.orientation), (800, 1200, 6));
        assert_eq!((decoded.frames[0].0.width, decoded.frames[0].0.height), (683, 1024));
    }

    #[test]
    fn orf_preview_comes_from_the_maker_note() {
        let path = std::env::temp_dir().join(format!("rf-orf-preview-{}.orf", std::process::id()));
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode(&vec![64; 1600 * 1200 * 3], 1600, 1200, image::ExtendedColorType::Rgb8)
            .unwrap();
        // The first directory names the Exif directory and the Exif directory names the
        // maker note. CameraSettings in the maker note names the preview from the first
        // byte of the maker note. The preview itself sits right after those directories.
        let mut bytes = b"IIRO\x08\0\0\0".to_vec();
        let entry = |bytes: &mut Vec<u8>, tag: u16, kind: u16, count: u32, value: u32| {
            bytes.extend(tag.to_le_bytes());
            bytes.extend(kind.to_le_bytes());
            bytes.extend(count.to_le_bytes());
            bytes.extend(value.to_le_bytes());
        };
        bytes.extend(2_u16.to_le_bytes());
        entry(&mut bytes, 274, 3, 1, 6);
        entry(&mut bytes, 34665, 4, 1, 38);
        bytes.extend(0_u32.to_le_bytes());
        bytes.extend(1_u16.to_le_bytes());
        entry(&mut bytes, 37500, 7, 72 + jpeg.len() as u32, 56);
        bytes.extend(0_u32.to_le_bytes());
        bytes.extend(b"OLYMPUS\0II\x03\0");
        bytes.extend(1_u16.to_le_bytes());
        entry(&mut bytes, 0x2020, 13, 1, 30);
        bytes.extend(0_u32.to_le_bytes());
        bytes.extend(3_u16.to_le_bytes());
        entry(&mut bytes, 0x0100, 4, 1, 1);
        entry(&mut bytes, 0x0101, 4, 1, 72);
        entry(&mut bytes, 0x0102, 4, 1, jpeg.len() as u32);
        bytes.extend(0_u32.to_le_bytes());
        assert_eq!(bytes.len(), 128);
        bytes.extend_from_slice(&jpeg);
        std::fs::write(&path, &bytes).unwrap();
        let decoded = decode_raw_preview(&path, 1024).unwrap();
        assert_eq!(decoded.source, DecodedSource::EmbeddedJpeg);
        assert_eq!((decoded.width, decoded.height, decoded.orientation), (1200, 1600, 6));
        // A preview the camera marks as not valid is left alone.
        bytes[96] = 0;
        std::fs::write(&path, &bytes).unwrap();
        let rejected = decode_raw_preview(&path, 1024);
        std::fs::remove_file(path).unwrap();
        assert!(rejected.is_none());
    }

    #[test]
    fn arw_detail_needs_a_larger_jpeg_with_the_same_crop() {
        let path = std::env::temp_dir().join(format!("rf-camera-detail-{}.arw", std::process::id()));
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode(&vec![64; 2400 * 1600 * 3], 2400, 1600, image::ExtendedColorType::Rgb8)
            .unwrap();
        let write_previews = |images: &[&[u8]]| {
            let mut bytes = b"II\x2a\0\x08\0\0\0".to_vec();
            let mut offset = 8 + 30 * images.len() as u32;
            for (i, image) in images.iter().enumerate() {
                bytes.extend(2_u16.to_le_bytes());
                for (tag, value) in [(513_u16, offset), (514, image.len() as u32)] {
                    bytes.extend(tag.to_le_bytes());
                    bytes.extend(4_u16.to_le_bytes());
                    bytes.extend(1_u32.to_le_bytes());
                    bytes.extend(value.to_le_bytes());
                }
                let next = if i + 1 == images.len() { 0 } else { 8 + 30 * (i as u32 + 1) };
                bytes.extend(next.to_le_bytes());
                offset += image.len() as u32;
            }
            for image in images {
                bytes.extend_from_slice(image);
            }
            std::fs::write(&path, bytes).unwrap();
        };
        write_previews(&[&jpeg]);
        let portrait = decode_raw_detail(&path, 2048, 6, (800, 1200));
        let crop = camera_jpeg(&path, 2048, Some((1, (1024, 768))));
        let small = camera_jpeg(&path, 2048, Some((1, (1600, 1067))));
        // Equal dimensions put the last offset first. Its headers pass the size check
        // but it references a missing quantization table. The next JPEG forces landscape.
        let mut broken = jpeg.clone();
        let frame = broken.windows(2).position(|b| b == [0xff, 0xc0]).unwrap();
        broken[frame + 12] = 3;
        let header = image::ImageReader::with_format(Cursor::new(&broken), image::ImageFormat::Jpeg);
        assert_eq!(header.into_dimensions().unwrap(), (2400, 1600));
        assert!(with_image_crate(&broken, 2048).is_err());
        let mut landscape = jpeg[..2].to_vec();
        landscape.extend_from_slice(b"\xff\xe1\0\x22Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x01\0\0\0\0\0\0\0");
        landscape.extend_from_slice(&jpeg[2..]);
        assert_eq!(with_image_crate_oriented(&landscape, 2048, 6, shrink_raw_preview).unwrap().orientation, 1);
        write_previews(&[&landscape, &broken]);
        let rejected = camera_jpeg(&path, 2048, Some((6, (800, 1200))));
        write_previews(&[&jpeg, &landscape, &broken]);
        let recovered = camera_jpeg(&path, 2048, Some((6, (800, 1200))));
        std::fs::remove_file(path).unwrap();
        let d = portrait.unwrap();
        assert_eq!(d.source, DecodedSource::EmbeddedJpeg);
        assert_eq!((d.width, d.height, d.orientation), (1600, 2400, 6));
        assert_eq!((d.frames[0].0.width, d.frames[0].0.height), (1365, 2048));
        assert!(crop.is_none() && small.is_none() && rejected.is_none());
        let recovered = recovered.unwrap();
        assert_eq!((recovered.width, recovered.height, recovered.orientation), (1600, 2400, 6));
    }

    #[test]
    fn dng_screen_preview_is_a_fallback_only() {
        let fallback = raw_preview_rank(true, 720, 960).unwrap();
        assert!(raw_preview_rank(true, 1024, 768).unwrap() < fallback);
        assert!(raw_preview_rank(false, 960, 720).is_none());
        assert!(raw_preview_rank(true, 256, 160).is_none());
        assert!(raw_preview_rank(true, 30000, 30000).is_none());
    }

    #[test]
    fn raw_detail_rotates_landscape_codec_pixels_once_for_a_portrait_preview() {
        let pixel = |value| [value, value, value, 255];
        let landscape = Decoded {
            source: DecodedSource::WindowsCodec,
            frames: vec![(Bgra { width: 3, height: 2, data: (0..6).flat_map(pixel).collect() }, 0)],
            orientation: 1,
            exif: Vec::new(),
            width: 3,
            height: 2,
        };
        let portrait = orient_raw_wic(landscape, 8, Some((20, 30))).unwrap();
        assert_eq!((portrait.width, portrait.height), (2, 3));
        let expected: Vec<_> = [2, 5, 1, 4, 0, 3].into_iter().flat_map(pixel).collect();
        assert_eq!(portrait.frames[0].0.data, expected);
        let already_oriented = orient_raw_wic(portrait, 8, Some((20, 30))).unwrap();
        assert_eq!((already_oriented.width, already_oriented.height), (2, 3));
        assert_eq!(already_oriented.frames[0].0.data, expected);
    }

    #[test]
    fn invalid_raws_do_not_return_extension_icons_as_pictures() {
        let mut outside_file = b"II\x2a\0\x08\0\0\0\x02\0".to_vec();
        for tag in [513_u16, 514] {
            outside_file.extend(tag.to_le_bytes());
            outside_file.extend(4_u16.to_le_bytes());
            outside_file.extend(1_u32.to_le_bytes());
            outside_file.extend(4096_u32.to_le_bytes());
        }
        outside_file.extend(0_u32.to_le_bytes());
        let cases: &[&[u8]] = &[b"", b"II\x2a\0\x08\0\0\0\x02\0", &outside_file];
        for (index, bytes) in cases.iter().enumerate() {
            let path = std::env::temp_dir().join(format!("rf-invalid-raw-{}-{index}.dng", std::process::id()));
            std::fs::write(&path, bytes).unwrap();
            let preview = decode_raw_preview(&path, 2560);
            let picture = decode_picture(&path, 8192);
            let detail = decode_raw_detail(&path, 8192, 1, (1, 1));
            std::fs::remove_file(&path).unwrap();
            assert!(preview.is_none());
            assert!(picture.is_err());
            assert!(detail.is_err());
        }
    }

    #[test]
    fn directlook_uses_dcf_r03_only_for_uncalibrated_jpegs_without_icc() {
        use image::ImageEncoder;
        let jpeg = |space: u16, index: &[u8; 4], icc: bool| {
            // Little-endian TIFF with Exif and Interoperability IFDs at offsets 26 and 56.
            let mut exif = b"II*\0\x08\0\0\0\x01\0\x69\x87\x04\0\x01\0\0\0\x1a\0\0\0\0\0\0\0".to_vec();
            exif.extend([2, 0, 1, 160, 3, 0, 1, 0, 0, 0]);
            exif.extend(space.to_le_bytes());
            exif.extend([0, 0, 5, 160, 4, 0, 1, 0, 0, 0, 56, 0, 0, 0, 0, 0, 0, 0]);
            exif.extend([1, 0, 1, 0, 2, 0, 4, 0, 0, 0]);
            exif.extend_from_slice(index);
            exif.extend([0; 4]);
            let mut bytes = Vec::new();
            let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 100);
            encoder.set_exif_metadata(exif).unwrap();
            if icc {
                let png = png::Decoder::new(Cursor::new(include_bytes!("../../tests/data/linear16.png"))).read_info().unwrap();
                encoder.set_icc_profile(png.info().icc_profile.as_ref().unwrap().to_vec()).unwrap();
            }
            encoder.write_image(&[128, 80, 154].repeat(64), 8, 8, image::ExtendedColorType::Rgb8).unwrap();
            bytes
        };
        let r03 = jpeg(65535, b"R03\0", false);
        let original = with_image_crate_oriented(&r03, 8, 1, shrink).unwrap();
        let original = &original.frames[0].0.data;
        for bytes in [jpeg(1, b"R03\0", false), jpeg(65535, b"R98\0", false)] {
            assert_eq!(&with_image_crate(&bytes, 8).unwrap().frames[0].0.data, original);
        }
        let preview = with_image_crate(&r03, 8).unwrap();
        let p = &preview.frames[0].0.data;
        assert!(p[2].abs_diff(143) <= 3 && p[1].abs_diff(79) <= 2 && p[0].abs_diff(158) <= 3 && p[3] == 255);
        let tagged = with_image_crate(&jpeg(65535, b"R03\0", true), 8).unwrap();
        assert!(tagged.frames[0].0.data[2].abs_diff(188) <= 3);
    }

    #[test]
    fn directlook_converts_a_linear_jpeg_but_keeps_the_converter_samples() {
        use image::ImageEncoder;
        let png = png::Decoder::new(Cursor::new(include_bytes!("../../tests/data/linear16.png"))).read_info().unwrap();
        let mut bytes = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new(&mut bytes);
        encoder.set_icc_profile(png.info().icc_profile.as_ref().unwrap().to_vec()).unwrap();
        encoder.write_image(&[128; 16 * 8 * 3], 16, 8, image::ExtendedColorType::Rgb8).unwrap();

        let preview = with_image_crate(&bytes, 8).unwrap();
        let frame = &preview.frames[0].0;
        assert_eq!((preview.width, preview.height, frame.width, frame.height), (16, 8, 8, 4));
        assert!(frame.data[2].abs_diff(188) <= 2);
        assert_eq!(frame.data[3], 255);
        let original = with_image_crate_oriented(&bytes, u32::MAX, 1, shrink).unwrap();
        assert!(original.frames[0].0.data[2].abs_diff(128) <= 1);
        let embedded = raw_embedded_jpeg(&bytes, 8, 6, true).unwrap();
        assert_eq!((embedded.frames[0].0.width, embedded.frames[0].0.height), (4, 8));
        assert!(embedded.frames[0].0.data[2].abs_diff(188) <= 2);
        let unconverted = raw_embedded_jpeg(&bytes, 8, 6, false).unwrap();
        assert!(unconverted.frames[0].0.data[2].abs_diff(128) <= 1);
    }

    /// Issue 2171: an 8-bit PNG's profile was passed over; its transparency stays as it is.
    #[test]
    fn directlook_converts_8_bit_pngs_and_keeps_their_alpha() {
        use image::ImageEncoder;
        let source = png::Decoder::new(Cursor::new(include_bytes!("../../tests/data/linear16.png"))).read_info().unwrap();
        let profile = source.info().icc_profile.as_ref().unwrap().to_vec();
        for (format, pixel) in [(image::ExtendedColorType::Rgb8, &[128u8, 128, 128][..]), (image::ExtendedColorType::Rgba8, &[128, 128, 128, 90][..])] {
            let encode = |tagged: bool| {
                let mut bytes = Vec::new();
                let mut encoder = image::codecs::png::PngEncoder::new(&mut bytes);
                if tagged {
                    encoder.set_icc_profile(profile.clone()).unwrap();
                }
                encoder.write_image(&pixel.repeat(16 * 8), 16, 8, format).unwrap();
                with_image_crate(&bytes, 16).unwrap().frames[0].0.data.clone()
            };
            let (tagged, plain) = (encode(true), encode(false));
            assert_ne!(tagged[..3], plain[..3]);
            assert!(tagged.chunks_exact(4).zip(plain.chunks_exact(4)).all(|(t, p)| t[3] == p[3] && t[..3] == tagged[..3]));
        }
    }

    #[test]
    fn directlook_converts_16_bit_pngs_without_losing_shadow_detail() {
        use image::ImageEncoder;
        let source = png::Decoder::new(Cursor::new(include_bytes!("../../tests/data/linear16.png"))).read_info().unwrap();
        let profile = source.info().icc_profile.as_ref().unwrap().to_vec();
        let encode = |alpha, tagged| {
            let mut bytes = Vec::new();
            let mut encoder = image::codecs::png::PngEncoder::new(&mut bytes);
            if tagged {
                encoder.set_icc_profile(profile.clone()).unwrap();
            }
            // Most of a step below the first nonzero byte. In linear light the raw 16-bit value
            // still gives a nonzero sRGB byte, while half light gives 188.
            let rgb = if alpha { vec![100u16, 32768, 32768, 32768] } else { vec![100, 32768, 32768] };
            let bytes16 = rgb.into_iter().flat_map(u16::to_ne_bytes).collect::<Vec<_>>().repeat(16 * 8);
            let format = if alpha { image::ExtendedColorType::Rgba16 } else { image::ExtendedColorType::Rgb16 };
            encoder.write_image(&bytes16, 16, 8, format).unwrap();
            bytes
        };
        for alpha in [false, true] {
            let tagged = encode(alpha, true);
            let untagged = encode(alpha, false);
            for max_side in [16, 8] {
                let d = with_image_crate(&tagged, max_side).unwrap();
                let frame = &d.frames[0].0;
                let expected_alpha = if alpha { 128 } else { 255 };
                assert_eq!((d.width, d.height, frame.width, frame.height), (16, 8, max_side, max_side / 2));
                let original = with_image_crate_oriented(&tagged, max_side, 1, shrink).unwrap();
                if alpha {
                    assert_eq!(frame.data, original.frames[0].0.data);
                } else {
                    let invalid = frame.data.chunks_exact(4).find(|p| p[0].abs_diff(188) > 2
                        || p[1].abs_diff(188) > 2 || p[2].abs_diff(5) > 2 || p[3] != expected_alpha);
                    assert!(invalid.is_none(), "fit={max_side}: {invalid:?}");
                }
                assert_eq!(with_image_crate(&untagged, max_side).unwrap().frames[0].0.data, original.frames[0].0.data);
                assert_eq!(&original.frames[0].0.data[..4], &[128, 128, 0, expected_alpha]);
            }
        }
    }

    #[test]
    fn directlook_limits_16_bit_png_resize_memory() {
        assert!(png16_resize_fits(8256, 5504, 654, 436));
        assert!(!png16_resize_fits(9000, 9000, 4096, 4096));
    }

    #[test]
    fn directlook_keeps_windows_srgb_16_bit_png_values() {
        use image::ImageEncoder;
        let Some(windows) = std::env::var_os("SystemRoot") else { return };
        let Ok(profile) = std::fs::read(Path::new(&windows).join("System32/spool/drivers/color/sRGB Color Space Profile.icm")) else { return };
        if !crate::pane_picture::is_windows_srgb_profile(&profile) { return; }
        let mut same_name = profile.clone();
        // Change only the creator signature. The profile still has the same description and colour data.
        same_name[80..84].copy_from_slice(b"test");
        let rgb = DynamicImage::ImageRgb16(image::ImageBuffer::from_pixel(16, 8, image::Rgb([100, 511, 32768])));
        let encode = |tagged| {
            let mut bytes = Vec::new();
            let mut encoder = image::codecs::png::PngEncoder::new(&mut bytes);
            if tagged { encoder.set_icc_profile(profile.clone()).unwrap(); }
            let rgb = [100u16, 511, 32768].into_iter().flat_map(u16::to_ne_bytes).collect::<Vec<_>>().repeat(16 * 8);
            encoder.write_image(&rgb, 16, 8, image::ExtendedColorType::Rgb16).unwrap();
            bytes
        };
        for max_side in [16, 8] {
            assert!(tagged_png16(&rgb, max_side, &same_name).is_some());
            let tagged = with_image_crate(&encode(true), max_side).unwrap();
            let untagged = with_image_crate(&encode(false), max_side).unwrap();
            assert_eq!(tagged.frames[0].0.data, untagged.frames[0].0.data);
        }
    }

    /// An 8-bit RGB TIFF of `w` by 2 pixels, with `extra` tags (number, type, values), ordered by the tag's number.
    fn tiff_file(w: u16, samples: u16, pixels: &[u8], extra: &[(u16, u16, Vec<u8>)]) -> Vec<u8> {
        let short = |v: u16| v.to_le_bytes().to_vec();
        let mut tags = vec![
            (256, 3, short(w)),
            (257, 3, short(2)),
            (258, 3, short(8).repeat(samples as usize)),
            (259, 3, short(1)),
            (262, 3, short(2)),
            (273, 4, 8u32.to_le_bytes().to_vec()),
            (277, 3, short(samples)),
            (278, 3, short(2)),
            (279, 4, (pixels.len() as u32).to_le_bytes().to_vec()),
        ];
        tags.retain(|t| extra.iter().all(|e| e.0 != t.0));
        tags.extend(extra.iter().cloned());
        tags.sort_by_key(|t| t.0);
        let mut data = pixels.to_vec();
        let mut entries = Vec::new();
        for (tag, kind, value) in tags {
            let size = match kind {
                3 => 2,
                4 => 4,
                _ => 1,
            };
            entries.extend(tag.to_le_bytes().into_iter().chain(kind.to_le_bytes()).chain((value.len() as u32 / size).to_le_bytes()));
            if value.len() <= 4 {
                entries.extend(value.iter().copied().chain([0; 4]).take(4));
            } else {
                data.resize(data.len().next_multiple_of(2), 0);
                entries.extend((8 + data.len() as u32).to_le_bytes());
                data.extend(value);
            }
        }
        data.resize(data.len().next_multiple_of(2), 0);
        let mut file = b"II\x2a\0".to_vec();
        file.extend((8 + data.len() as u32).to_le_bytes());
        file.extend(data);
        file.extend((entries.len() as u16 / 12).to_le_bytes());
        file.extend(entries);
        file.extend([0; 4]);
        file
    }

    /// DirectLook shows a TIFF as the preview pane does; the converter goes on getting the pixels as they are in the file.
    #[test]
    fn a_tiff_is_shown_upright_in_its_own_colours() {
        let dir = std::env::temp_dir().join(format!("rf-look-tiff-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.tif");
        let rgb = |d: &Decoded| d.frames[0].0.data.chunks_exact(4).map(|p| [p[2], p[1], p[0], p[3]]).collect::<Vec<_>>();
        let pixels: Vec<u8> = (0..18).map(|v| v * 10).collect();
        let px = |i: u8| [i * 30, i * 30 + 10, i * 30 + 20, 255];

        // orientation 6: a quarter turn to the right
        std::fs::write(&path, tiff_file(3, 3, &pixels, &[(274, 3, vec![6, 0])])).unwrap();
        let shown = decode_full(&path, 64).unwrap();
        assert_eq!((shown.width, shown.height, dimensions(&path)), (2, 3, Some((2, 3))));
        assert_eq!(rgb(&shown), [3, 0, 4, 1, 5, 2].map(px));
        let whole = decode_whole(&path).unwrap();
        assert_eq!((whole.width, whole.height), (3, 2));
        assert_eq!(rgb(&whole), [0, 1, 2, 3, 4, 5].map(px));

        // a linear profile: half the light is 188
        let png = png::Decoder::new(Cursor::new(include_bytes!("../../tests/data/linear16.png"))).read_info().unwrap();
        let profile = png.info().icc_profile.as_ref().unwrap().to_vec();
        std::fs::write(&path, tiff_file(3, 3, &[128; 18], &[(34675, 7, profile.clone())])).unwrap();
        assert!(rgb(&decode_full(&path, 64).unwrap()).iter().all(|p| p[0].abs_diff(188) <= 2 && p[3] == 255));
        assert!(rgb(&decode_whole(&path).unwrap()).iter().all(|p| *p == [128, 128, 128, 255]));

        // floating point numbers (339: 3) are linear light, unless a profile gives them a curve: here gamma 2, half is 0.25 of the light
        let mut curved = profile.clone();
        [464, 480, 496].map(|at| curved[at] = 2);
        let (single, half) = (0.5f32.to_le_bytes().repeat(18), 0x3800u16.to_le_bytes().repeat(18));
        for (pixels, bits, profile, gray) in
            [(&single, 32, None, 188), (&single, 32, Some(&profile), 188), (&single, 32, Some(&curved), 137), (&half, 16, Some(&profile), 188)]
        {
            let mut tags = vec![(258, 3, [bits, 0].repeat(3)), (339, 3, [3, 0].repeat(3))];
            tags.extend(profile.map(|p| (34675, 7, p.clone())));
            std::fs::write(&path, tiff_file(3, 3, pixels, &tags)).unwrap();
            let shown = rgb(&decode_full(&path, 64).unwrap());
            assert!(shown.iter().all(|p| p[0].abs_diff(gray) <= 2 && p[3] == 255), "{bits} bits, {gray}: {shown:?}");
        }

        // a small file that says it is 1,000,000 x 300 (every row is the same four bytes, 32773: packed runs): memory is set aside for
        // the size on the screen, not for that one (4 GB in floats)
        let long = |v: u32| v.to_le_bytes().to_vec();
        let tags = [
            (256, 4, long(1_000_000)), (257, 4, long(300)), (258, 3, [32, 0].repeat(3)), (259, 3, 32773u16.to_le_bytes().to_vec()),
            (273, 4, long(8).repeat(300)), (278, 4, long(1)), (279, 4, long(4).repeat(300)), (339, 3, [3, 0].repeat(3)), (34675, 7, curved),
        ];
        std::fs::write(&path, tiff_file(3, 3, &[0x81, 0, 0x81, 0], &tags)).unwrap();
        let shown = crate::pane_picture::decode(&path, 1024).unwrap();
        assert_eq!((shown.width, shown.height), (1024, 1));

        // an alpha channel of its own (338: 0), each pixel stored as the difference from the one before it (317: 2)
        let mut rows = Vec::new();
        for row in pixels.chunks(9) {
            let row: Vec<u8> = row.chunks(3).enumerate().flat_map(|(i, p)| [p[0], p[1], p[2], 90 * i as u8]).collect();
            rows.extend((0..12).map(|i| if i < 4 { row[i] } else { row[i].wrapping_sub(row[i - 4]) }));
        }
        // (deflate, in one block that is only stored)
        let (a, b) = rows.iter().fold((1u32, 0u32), |(a, b), v| ((a + u32::from(*v)) % 65521, (b + a + u32::from(*v)) % 65521));
        let mut stored = vec![0x78, 1, 1, 24, 0, !24, 0xff];
        stored.extend(rows);
        stored.extend((b << 16 | a).to_be_bytes());
        let tags = [(259, 3, vec![8, 0]), (317, 3, vec![2, 0]), (338, 3, vec![0, 0])];
        std::fs::write(&path, tiff_file(3, 4, &stored, &tags)).unwrap();
        assert_eq!(rgb(&decode_full(&path, 64).unwrap()), [0, 1, 2, 3, 4, 5].map(px));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A TIFF's thumbnail stands upright, whether Windows makes it or our own reader.
    #[test]
    fn a_tiffs_thumbnail_is_upright() {
        let dir = std::env::temp_dir().join(format!("rf-tiff-thumb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // 96 x 64, its left half red and its right half blue
        let pixels = [[220, 20, 20].repeat(48), [20, 20, 220].repeat(48)].concat().repeat(64);
        // (red as the thumbnail has it: blue, green, red)
        let red = |b: &Bgra, x: u32, y: u32| b.data[((y * b.width + x) * 4 + 2) as usize] > 128;
        let corners = |b: &Bgra| {
            let (r, d) = (b.width - 8, b.height - 8);
            [(8, 8), (r, 8), (8, d), (r, d)].map(|(x, y)| red(b, x, y))
        };
        for (orientation, stands, upright) in [
            (1u8, false, [true, false, true, false]),
            (3, false, [false, true, false, true]),
            (6, true, [true, true, false, false]),
            (8, true, [false, false, true, true]),
        ] {
            let path = dir.join(format!("o{orientation}.tif"));
            let tags = [(257, 3, vec![64, 0]), (278, 3, vec![64, 0]), (274, 3, vec![orientation, 0])];
            std::fs::write(&path, tiff_file(96, 3, &pixels, &tags)).unwrap();
            let windows = crate::thumbs::get_image(&path, 64, crate::thumbs::Kind::ThumbnailOnly).unwrap();
            for b in [windows, own_picture_thumbnail(&path, 64).unwrap()] {
                assert_eq!((b.height > b.width, corners(&b)), (stands, upright), "orientation {orientation}: {} x {}", b.width, b.height);
                // one that already stands is not turned again
                if stands {
                    let again = tiff_upright(&path, b);
                    assert_eq!((again.height > again.width, corners(&again)), (true, upright));
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_tga_without_a_signature_is_known_by_its_header() {
        let picture = image::RgbImage::from_fn(5, 3, |x, y| image::Rgb([x as u8 * 40, y as u8 * 80, 7]));
        let mut plain = Vec::new();
        image::codecs::tga::TgaEncoder::new(&mut plain).disable_rle().encode(&picture, 5, 3, image::ColorType::Rgb8.into()).unwrap();
        let mut packed = Vec::new();
        image::codecs::tga::TgaEncoder::new(&mut packed).encode(&picture, 5, 3, image::ColorType::Rgb8.into()).unwrap();
        for tga in [&plain, &packed] {
            let b = &with_image_crate(tga, 64).unwrap().frames[0].0;
            assert_eq!((b.width, b.height, &b.data[8..12]), (5, 3, &[7, 0, 80, 255][..]));
        }
        // a fourth byte that says nothing: the picture is there; one that says something is kept
        for (fourth, shown) in [([0, 0], [255, 255]), ([0, 90], [0, 90])] {
            let mut tga = [[0, 0, 2].as_slice(), &[0; 9], &[2, 0, 1, 0, 32, 0x28]].concat();
            tga.extend([7, 0, 80, fourth[0], 7, 0, 80, fourth[1]]);
            let b = &with_image_crate(&tga, 64).unwrap().frames[0].0;
            assert_eq!([b.data[3], b.data[7]], shown);
        }
        assert!(!is_tga(&plain[..40]), "cut short");
        // a cursor file begins like one
        assert!(!is_tga(&[0, 0, 2, 0, 1, 0, 32, 32, 0, 0, 0, 0, 0, 0, 0xa8, 0x10, 0, 0, 22, 0, 0, 0]));
        assert!(!is_tga(b"") && !is_tga(&[0; 64]) && !is_tga(b"#this is a text and no picture at all"));
    }

    #[test]
    fn the_linear_table_matches_the_srgb_curve() {
        for i in 0..=100_000u32 {
            let v = i as f32 / 100_000.;
            let s = if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1. / 2.4) - 0.055 };
            assert!((s * 255. - f32::from(srgb_byte(v))).abs() < 0.6, "{v}");
        }
        assert_eq!([-1., f32::NAN, 0., 1., 40., f32::INFINITY, f32::NEG_INFINITY].map(srgb_byte), [0, 0, 0, 255, 255, 255, 0]);
    }

    #[test]
    fn an_alpha_becomes_the_nearest_byte() {
        let round = |a: f32| (a.clamp(0., 1.) * 255.).round() as u8;
        // the numbers around every border between two bytes, where the rounding decides
        for i in 0..255u32 {
            let border = ((i as f32 + 0.5) / 255.).to_bits();
            for a in (border - 8..=border + 8).map(f32::from_bits) {
                assert_eq!(alpha_byte(a), round(a), "{a:?}");
            }
        }
        let odd = [-0., -1., f32::MIN_POSITIVE, 1f32.next_down(), 1., 1f32.next_up(), 40., f32::INFINITY, f32::NEG_INFINITY, f32::NAN];
        assert_eq!(odd.map(alpha_byte), odd.map(round));
        assert_eq!(odd.map(alpha_byte), [0, 0, 0, 255, 255, 255, 255, 255, 0, 0]);
    }

    #[test]
    fn an_exr_and_an_hdr_are_shown_in_the_screens_colours() {
        let mut exr = Cursor::new(Vec::new());
        // half grey; the same grey half covered (an EXR's colours are multiplied by its alpha); a lamp; nothing at all; a glow
        let pixels = vec![0.5, 0.5, 0.5, 1., 0.25, 0.25, 0.25, 0.5, 9., 1., 0., 1., 0., 0., 0., 0., 0.5, 0.25, 0., 0.];
        image::Rgba32FImage::from_raw(5, 1, pixels).unwrap().write_to(&mut exr, image::ImageFormat::OpenExr).unwrap();
        let all = with_image_crate(exr.get_ref(), 64).unwrap();
        assert_eq!(all.frames[0].0.data, [188, 188, 188, 255, 188, 188, 188, 128, 0, 255, 255, 255, 0, 0, 0, 0, 0, 188, 255, 128]);
        // the converter writes 8 bits a colour too, so it gets the same picture
        let whole = with_image_crate_oriented(exr.get_ref(), u32::MAX, 1, shrink).unwrap();
        assert_eq!(whole.frames[0].0.data, all.frames[0].0.data);

        let mut hdr = Vec::new();
        image::codecs::hdr::HdrEncoder::new(&mut hdr).encode(&[image::Rgb([0.5f32, 0.5, 0.5]); 4], 2, 2).unwrap();
        let hdr = with_image_crate(&hdr, 64).unwrap();
        assert!(hdr.frames[0].0.data.chunks_exact(4).all(|p| p == [188, 188, 188, 255]));
    }

    #[test]
    fn raw_scan_recovers_from_a_broken_larger_jpeg_and_keeps_orientation() {
        let mut broken = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut broken).encode(&[90; 96 * 72], 96, 72, image::ExtendedColorType::L8).unwrap();
        // Strip the Huffman tables so the header still reports a size, but pixel decode fails.
        let mut marker = 2;
        while broken[marker + 1] != 0xda {
            let len = usize::from(u16::from_be_bytes([broken[marker + 2], broken[marker + 3]]));
            if broken[marker + 1] == 0xc4 {
                broken.drain(marker..marker + 2 + len);
            } else {
                marker += 2 + len;
            }
        }
        let header = image::ImageReader::with_format(Cursor::new(&broken), image::ImageFormat::Jpeg);
        assert_eq!(header.into_dimensions().unwrap(), (96, 72));
        assert!(with_image_crate(&broken, 8192).is_err());
        let intact = std::fs::read(data("look/a.jpg")).unwrap();
        let original = with_image_crate(&intact, 8192).unwrap();
        broken.extend(intact);

        let decoded = raw_embedded_jpeg(&broken, 8192, 6, true).unwrap();
        assert_eq!(decoded.source, DecodedSource::EmbeddedJpeg);
        assert_eq!((decoded.width, decoded.height, decoded.orientation), (original.height, original.width, 6));
    }

    #[test]
    fn large_images_are_scaled_down() {
        let d = decode_full(&data("look/a.png"), 32).unwrap();
        assert_eq!((d.frames[0].0.width, d.frames[0].0.height), (32, 24));
        assert_eq!((d.width, d.height), (64, 48));
    }

    #[test]
    fn shrink_resizes_tall_rgba_image_and_preserves_alpha() {
        let mut img = RgbaImage::new(16, 100);
        for y in 0..50 {
            for x in 0..16 {
                img.put_pixel(x, y, image::Rgba([220, 20, 30, 255]));
            }
        }
        let out = shrink(img, 50);
        assert_eq!(out.dimensions(), (8, 50));
        assert_eq!(*out.get_pixel(4, 5), image::Rgba([220, 20, 30, 255]));
        assert_eq!(out.get_pixel(4, 45).0[3], 0);
    }

    #[test]
    fn raw_thumbnail_fits_rows_before_columns() {
        let img = RgbaImage::from_fn(4, 4, |x, y| {
            let red = if (y < 3 && x == 3) || (y == 3 && x == 0) { 255 } else { 0 };
            image::Rgba([red, 0, 0, 255])
        });
        let small = raw_jpeg_within(img, 2);
        let reds: Vec<_> = small.data.chunks_exact(4).map(|p| p[2]).collect();
        assert_eq!(reds, [0, 121, 54, 63]);
    }

    #[test]
    fn raw_thumbnail_preserves_opaque_colour_and_orientation() {
        let img = RgbaImage::from_pixel(17, 31, image::Rgba([200, 100, 40, 255]));
        let small = raw_jpeg_within(img, 13);
        assert_eq!((small.width, small.height), (7, 13));
        assert!(small.data.chunks_exact(4).all(|pixel| pixel == [40, 100, 200, 255]));
    }

    #[test]
    fn header_dimensions() {
        assert_eq!(dimensions(&data("look/a.png")), Some((64, 48)));
        assert_eq!(dimensions(&data("look/rot6.jpg")), Some((40, 60)));
        assert_eq!(dimensions(&data("look/a.svg")), Some((80, 60)));
    }

    #[test]
    fn pixels_are_bgra() {
        let d = decode_full(&data("look/a.png"), 4096).unwrap();
        // sol üst köşe kırmızı (200, 30, 30) ama çapraz çizgi siyah; (60, 2) kırmızı
        let f = &d.frames[0].0;
        let i = ((2 * f.width + 60) * 4) as usize;
        assert_eq!(&f.data[i..i + 4], &[30, 30, 200, 255]);
    }
    /// The private report of 2026-12-15: a thumbnail decodes one frame of an animation, whatever the file is called, and the
    /// animation itself is read with the decoder's limits on.
    #[test]
    fn a_thumbnail_takes_one_frame_of_an_animation_and_the_preview_takes_them_all() {
        use image::codecs::gif::GifEncoder;
        let mut gif = Vec::new();
        {
            let mut enc = GifEncoder::new(&mut gif);
            for i in 0..6u8 {
                let frame = image::Frame::new(RgbaImage::from_pixel(16, 12, image::Rgba([i * 40, 10, 10, 255])));
                enc.encode_frame(frame).unwrap();
            }
        }
        let all = with_image_crate_frames(&gif, 64, 1, shrink, true, false).unwrap();
        assert_eq!(all.frames.len(), 6);
        let one = with_image_crate_frames(&gif, 64, 1, shrink, false, false).unwrap();
        assert_eq!(one.frames.len(), 1);
        assert_eq!((one.width, one.height), (16, 12));
        // named as a PNG, the way Windows gives no thumbnail for it and ours is asked
        let dir = std::env::temp_dir().join(format!("rf-own-thumb-anim-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("animation.png");
        std::fs::write(&file, &gif).unwrap();
        let b = own_picture_thumbnail(&file, 64).expect("the first frame");
        assert_eq!((b.width, b.height), (16, 12));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Windows' codecs were given a plain path: past 260 characters a picture only they read (HEIC, JPEG XL, a camera's RAW) was not
    /// read or measured.
    #[test]
    fn windows_codecs_read_pictures_past_260_characters() {
        let base = std::env::temp_dir().join(format!("rf-wic-long-{}", std::process::id()));
        let deep = base.join("a".repeat(120)).join("b".repeat(120));
        std::fs::create_dir_all(&deep).unwrap();
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(40, 20).write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        // (Windows reads a file by what is in it: under these names only its codecs are asked)
        let (raw, jxl) = (deep.join("p.dng"), deep.join("p.jxl"));
        for p in [&raw, &jxl] {
            std::fs::write(p, bytes.get_ref()).unwrap();
        }
        let measured = dimensions(&raw);
        let read = decode_jxl(&jxl, 64).ok().map(|b| (b.width, b.height));
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!((measured, read), (Some((40, 20)), Some((40, 20))));
    }
}
