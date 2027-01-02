//! What pictures need beyond one still 8-bit picture (the converter's pictures family, the part step 1a left):
//! * AVIF out (rav1e through the image crate: pure Rust) and WebP with loss (the `webp-lossy` crate: pure safe Rust);
//! * an ICO with several sizes inside, as Windows asks for icons;
//! * the frames of an animated GIF, WebP or PNG kept when the target holds them (GIF, APNG, animated WebP);
//! * a 16-bit PNG or TIFF kept 16-bit when the target is PNG or TIFF;
//! * EXIF carried from the source into the result, whole or without the place it was taken, never with the old turn.
//!
//! No Windows code here: decoding the source is the platform's (`rf_win::convert`), these are the encoders and the byte work.

use std::io::{BufReader, Cursor};
use std::path::Path;

use anyhow::{Context, ensure};
use image::{ColorType, ExtendedColorType, ImageDecoder, ImageEncoder};

use crate::{PictureFormat, PictureOptions, fitted};

/// What happens to the camera's notes in the picture (EXIF: the camera, the time, the place) when it is written anew.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Metadata {
    /// Nothing is carried over: the usual for a picture that is shared, and what the converter always did.
    #[default]
    Remove,
    /// Everything but the place (GPS) is carried over.
    KeepWithoutLocation,
    /// Everything the format can hold is carried over, the place included.
    Keep,
}

/// One frame of an animation: a full canvas, 8-bit RGBA, rows from the top, shown for `delay_ms`.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub delay_ms: u32,
}

/// Whether a file of `format` can hold more than one frame (GIF, APNG, animated WebP). AVIF animation has no pure Rust encoder.
pub fn holds_animation(format: PictureFormat) -> bool {
    matches!(format, PictureFormat::Gif | PictureFormat::Png | PictureFormat::Webp)
}

/// AVIF: `pixels` as RGB or RGBA (`color` says), `quality` 1 to 100. Speed 6 is the image crate's usual balance; two threads a file,
/// because the batch already runs several files at once.
pub(crate) fn avif(w: u32, h: u32, pixels: &[u8], color: ExtendedColorType, quality: u8) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    image::codecs::avif::AvifEncoder::new_with_speed_quality(&mut out, 6, quality.clamp(1, 100)).with_num_threads(Some(2)).write_image(pixels, w, h, color)?;
    Ok(out)
}

/// WebP with loss (VP8), `quality` 1 to 99; see [`PictureOptions::quality`] (100 is the lossless one, in `lib.rs`).
pub(crate) fn webp_lossy(w: u32, h: u32, rgba: &[u8], solid: bool, quality: u8, exif: Option<&[u8]>) -> anyhow::Result<Vec<u8>> {
    let mut enc = webp_lossy::Encoder::new(webp_lossy::Config::new(f32::from(quality.clamp(1, 99))));
    if let Some(x) = exif {
        enc.set_exif(x.to_vec());
    }
    let bytes = if solid { enc.encode_rgb(w, h, &crate::rgb_of(rgba)) } else { enc.encode_rgba(w, h, rgba) };
    bytes.map_err(|e| anyhow::anyhow!("WebP: {e:?}"))
}

/// The sizes an icon file of a picture whose longest side is `long` holds: the usual ones up to 256 (and up to `cap`, when asked
/// for a smaller one), none bigger than the picture; the picture's own size too when it is none of those.
fn ico_sizes(long: u32, cap: Option<u32>) -> Vec<u32> {
    let limit = cap.unwrap_or(256).clamp(1, 256);
    let mut sizes: Vec<u32> = [16, 24, 32, 48, 64, 128, 256].into_iter().filter(|s| *s <= limit && *s <= long).collect();
    let own = long.clamp(1, limit);
    if !sizes.contains(&own) {
        sizes.push(own);
        sizes.sort_unstable();
    }
    sizes
}

/// An ICO file with the picture at every size of [`ico_sizes`], each as a PNG inside, on a square see-through canvas (an icon is
/// square: a wide picture sits in the middle of it).
pub(crate) fn ico(w: u32, h: u32, rgba: &[u8], cap: Option<u32>) -> anyhow::Result<Vec<u8>> {
    use image::codecs::ico::{IcoEncoder, IcoFrame};
    anyhow::ensure!(rgba.len() as u64 == u64::from(w) * u64::from(h) * 4, "the picture's data does not fit its size");
    let mut frames = Vec::new();
    for s in ico_sizes(w.max(h), cap) {
        let (fw, fh) = fitted(w, h, s);
        let small: std::borrow::Cow<'_, [u8]> = if (fw, fh) == (w, h) {
            rgba.into()
        } else {
            crate::resized(w, h, rgba, fw, fh, image::imageops::FilterType::Lanczos3).into_raw().into()
        };
        let small = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(fw, fh, &*small).expect("the picture's data fits its size");
        let mut canvas = image::RgbaImage::new(s, s);
        image::imageops::replace(&mut canvas, &small, i64::from((s - fw) / 2), i64::from((s - fh) / 2));
        frames.push(IcoFrame::as_png(canvas.as_raw(), s, s, ExtendedColorType::Rgba8)?);
    }
    let mut out = Vec::new();
    IcoEncoder::new(&mut out).encode_images(&frames)?;
    Ok(out)
}

/// The frames made smaller, all alike, so that no side is above `max` (`None`: as they are).
fn fit_frames(frames: &[Frame], max: Option<u32>) -> anyhow::Result<(u32, u32, Vec<Frame>)> {
    let first = frames.first().context("the animation has no frame")?;
    let (w, h) = (first.width, first.height);
    let (nw, nh) = max.map_or((w, h), |m| fitted(w, h, m.max(1)));
    let mut out = Vec::with_capacity(frames.len());
    for f in frames {
        ensure!((f.width, f.height) == (w, h), "the frames of the animation differ in size");
        ensure!(f.rgba.len() as u64 == u64::from(w) * u64::from(h) * 4, "a frame's data does not fit its size");
        let rgba = if (nw, nh) == (w, h) {
            f.rgba.clone()
        } else {
            crate::resized(w, h, &f.rgba, nw, nh, image::imageops::FilterType::CatmullRom).into_raw()
        };
        out.push(Frame { width: nw, height: nh, rgba, delay_ms: f.delay_ms });
    }
    Ok((nw, nh, out))
}

/// An animated file of `format` (GIF, PNG as APNG, WebP) with every frame of `frames`. A format that cannot hold frames is an error:
/// the caller writes the first frame as a still for those.
pub fn encode_animation(frames: &[Frame], format: PictureFormat, options: &PictureOptions) -> anyhow::Result<Vec<u8>> {
    ensure!(holds_animation(format), "{} holds no animation", format.label());
    let limit = match (options.max_side, format.max_side()) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    let (w, h, frames) = fit_frames(frames, limit)?;
    let mut out = Vec::new();
    match format {
        PictureFormat::Gif => {
            {
                let mut enc = image::codecs::gif::GifEncoder::new_with_speed(&mut out, 10);
                enc.set_repeat(image::codecs::gif::Repeat::Infinite)?;
                // (a GIF counts hundredths of a second: each frame ends at the one nearest to its time, so that the rests do not add
                // up and 25 ms a frame does not play as 20)
                let (mut time, mut shown) = (0u64, 0u64);
                for f in frames {
                    let img = image::RgbaImage::from_raw(w, h, f.rgba).context("a frame's data does not fit its size")?;
                    time += u64::from(f.delay_ms.max(20));
                    let hundredths = ((time + 5) / 10 - shown).max(2);
                    shown += hundredths;
                    let delay = image::Delay::from_numer_denom_ms((hundredths * 10) as u32, 1);
                    enc.encode_frame(image::Frame::from_parts(img, 0, 0, delay))?;
                }
            }
        }
        PictureFormat::Png => {
            let mut enc = png::Encoder::new(&mut out, w, h);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_animated(frames.len() as u32, 0)?;
            let mut writer = enc.write_header()?;
            for f in &frames {
                // (APNG counts a delay as a fraction of a second: milliseconds over 1000)
                writer.set_frame_delay(f.delay_ms.clamp(1, 65_535) as u16, 1000)?;
                writer.write_image_data(&f.rgba)?;
            }
            writer.finish()?;
        }
        PictureFormat::Webp => {
            let quality = options.quality.clamp(1, 100);
            let mut config = webp_lossy::AnimationConfig::default();
            config.frames = if quality >= 100 { webp_lossy::FrameKind::Lossless } else { webp_lossy::FrameKind::Lossy };
            let mut anim = webp_lossy::AnimationEncoder::new(w, h, webp_lossy::Config::new(f32::from(quality.min(99))), config).map_err(|e| anyhow::anyhow!("WebP: {e:?}"))?;
            let mut at = 0u32;
            for f in &frames {
                anim.add_frame(&f.rgba, at).map_err(|e| anyhow::anyhow!("WebP: {e:?}"))?;
                at = at.saturating_add(f.delay_ms.max(20));
            }
            out = anim.finish_at(at).map_err(|e| anyhow::anyhow!("WebP: {e:?}"))?;
        }
        _ => unreachable!("checked above"),
    }
    ensure!(!out.is_empty(), "the {} encoder wrote nothing", format.label());
    Ok(out)
}

/// A picture of more than 8 bits a channel, as RGBA.
pub struct Deep {
    pub width: u32,
    pub height: u32,
    pub rgba16: Vec<u16>,
}

/// The picture of a PNG or TIFF file that holds 16 bits a channel, turned as its notes say; `None` for anything else (the usual
/// 8-bit path takes those, and every other format). Only the image crate's own decoders: a file they cannot read is `None` too.
pub fn read_deep(path: &Path) -> Option<Deep> {
    let ext = crate::ext_of(path);
    if !matches!(ext.as_str(), "png" | "tif" | "tiff") {
        return None;
    }
    let reader = image::ImageReader::new(BufReader::new(std::fs::File::open(path).ok()?)).with_guessed_format().ok()?;
    let mut decoder = reader.into_decoder().ok()?;
    if !matches!(decoder.color_type(), ColorType::L16 | ColorType::La16 | ColorType::Rgb16 | ColorType::Rgba16) {
        return None;
    }
    let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(decoder).ok()?;
    img.apply_orientation(orientation);
    let rgba = img.into_rgba16();
    Some(Deep { width: rgba.width(), height: rgba.height(), rgba16: rgba.into_raw() })
}

/// [`crate::resized`] for a 16-bit picture, in floats: 16 bits would lose the shades of a pixel that is hardly seen.
fn resized_deep(src_w: u32, src_h: u32, rgba16: &[u16], w: u32, h: u32) -> Vec<u16> {
    const FILTER: image::imageops::FilterType = image::imageops::FilterType::CatmullRom;
    // (a whole pixel is one half: the filter goes past it beside an edge, and an alpha cut off at 1 would leave the colour too bright)
    const WHOLE: f32 = 65_535.0 * 2.0;
    if rgba16.chunks_exact(4).all(|p| p[3] == u16::MAX) {
        let src = image::ImageBuffer::<image::Rgba<u16>, _>::from_raw(src_w, src_h, rgba16).expect("the picture's data fits its size");
        return image::imageops::resize(&src, w, h, FILTER).into_raw();
    }
    let weighed = image::Rgba32FImage::from_fn(src_w, src_h, |x, y| {
        let at = (y as usize * src_w as usize + x as usize) * 4;
        let [r, g, b, a] = [rgba16[at], rgba16[at + 1], rgba16[at + 2], rgba16[at + 3]].map(f32::from);
        let seen = a / WHOLE;
        image::Rgba([r / 65_535.0 * seen, g / 65_535.0 * seen, b / 65_535.0 * seen, seen])
    });
    let small = image::imageops::resize(&weighed, w, h, FILTER);
    let word = |v: f32| v.round().min(65_535.0) as u16;
    let straight = |p: &image::Rgba<f32>| {
        let [r, g, b, a] = p.0;
        let colour = |c: f32| if a > 0.0 { word(c / a * 65_535.0) } else { 0 };
        [colour(r), colour(g), colour(b), word(a * WHOLE)]
    };
    small.pixels().flat_map(straight).collect()
}

/// A 16-bit picture written as PNG or TIFF at 16 bits a channel. Any other format is an error: the caller makes 8 bits of it.
pub fn encode_deep(deep: &Deep, format: PictureFormat, options: &PictureOptions, exif: Option<&[u8]>) -> anyhow::Result<Vec<u8>> {
    ensure!(matches!(format, PictureFormat::Png | PictureFormat::Tiff), "{} cannot hold 16 bits a channel", format.label());
    ensure!(deep.rgba16.len() as u64 == u64::from(deep.width) * u64::from(deep.height) * 4, "the picture's data does not fit its size");
    let (w, h) = options.max_side.map_or((deep.width, deep.height), |m| fitted(deep.width, deep.height, m.max(1)));
    let resized;
    let data: &[u16] = if (w, h) == (deep.width, deep.height) {
        &deep.rgba16
    } else {
        resized = resized_deep(deep.width, deep.height, &deep.rgba16, w, h);
        &resized
    };
    let solid = data.chunks_exact(4).all(|p| p[3] == u16::MAX);
    // (the image crate's 16-bit rows are native-endian words, written straight from the source words:
    // no stripped copy and no second copy of the whole picture)
    let mut bytes = Vec::with_capacity(data.len() / 4 * if solid { 6 } else { 8 });
    if solid {
        for p in data.chunks_exact(4) {
            for v in &p[..3] {
                bytes.extend_from_slice(&v.to_ne_bytes());
            }
        }
    } else {
        for v in data {
            bytes.extend_from_slice(&v.to_ne_bytes());
        }
    }
    let color = if solid { ExtendedColorType::Rgb16 } else { ExtendedColorType::Rgba16 };
    let mut out = Vec::new();
    match format {
        PictureFormat::Png => {
            use image::codecs::png::{CompressionType, FilterType, PngEncoder};
            let mut enc = PngEncoder::new_with_quality(&mut out, CompressionType::Default, FilterType::Adaptive);
            if let Some(x) = exif {
                let _ = enc.set_exif_metadata(x.to_vec());
            }
            enc.write_image(&bytes, w, h, color)?
        }
        _ => {
            let mut sink = Cursor::new(Vec::new());
            image::codecs::tiff::TiffEncoder::new(&mut sink).write_image(&bytes, w, h, color)?;
            out = sink.into_inner();
        }
    }
    ensure!(!out.is_empty(), "the {} encoder wrote nothing", format.label());
    Ok(out)
}

/// The camera's notes (EXIF, as the bytes of a TIFF structure) of a JPEG, PNG, WebP or TIFF file; `None` when there are none or the
/// format has no way to say them here.
pub fn read_exif(path: &Path) -> Option<Vec<u8>> {
    let reader = image::ImageReader::new(BufReader::new(std::fs::File::open(path).ok()?)).with_guessed_format().ok()?;
    reader.into_decoder().ok()?.exif_metadata().ok().flatten()
}

/// The TIFF structure of an EXIF note with its parts addressed in the file's own byte order.
struct Tiff {
    d: Vec<u8>,
    little: bool,
}

impl Tiff {
    fn u16(&self, at: usize) -> Option<u16> {
        let b: [u8; 2] = self.d.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if self.little { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
    }
    fn u32(&self, at: usize) -> Option<u32> {
        let b: [u8; 4] = self.d.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if self.little { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
    }
    fn put16(&mut self, at: usize, v: u16) {
        let b = if self.little { v.to_le_bytes() } else { v.to_be_bytes() };
        if let Some(s) = self.d.get_mut(at..at + 2) {
            s.copy_from_slice(&b);
        }
    }
    fn put32(&mut self, at: usize, v: u32) {
        let b = if self.little { v.to_le_bytes() } else { v.to_be_bytes() };
        if let Some(s) = self.d.get_mut(at..at + 4) {
            s.copy_from_slice(&b);
        }
    }
    fn zero(&mut self, at: usize, len: usize) {
        let end = at.saturating_add(len).min(self.d.len());
        if at < end {
            self.d[at..end].fill(0);
        }
    }

    /// Empties the GPS part: its values, its entries and its count. The place the picture was taken at is gone from the bytes, not
    /// only hidden from a reader that follows the pointer.
    fn blank_gps(&mut self, ifd: usize) -> Option<()> {
        let n = self.u16(ifd)? as usize;
        for i in 0..n {
            let e = ifd + 2 + i * 12;
            let size = match self.u16(e + 2)? {
                3 | 8 => 2,
                4 | 9 | 11 => 4,
                5 | 10 | 12 => 8,
                _ => 1,
            } * self.u32(e + 4)? as usize;
            if size > 4 {
                let at = self.u32(e + 8)? as usize;
                self.zero(at, size);
            }
        }
        self.zero(ifd + 2, n * 12);
        self.put16(ifd, 0);
        Some(())
    }
}

/// The EXIF note `raw` as it is to be written into a picture that is already upright: the turn (orientation) says "not turned", the
/// place is blanked when `mode` is [`Metadata::KeepWithoutLocation`], and the small picture of the old one (thumbnail) is cut off.
/// `None` for [`Metadata::Remove`] or a note that is not valid.
pub fn prepare_exif(raw: &[u8], mode: Metadata) -> Option<Vec<u8>> {
    if mode == Metadata::Remove {
        return None;
    }
    let raw = raw.strip_prefix(b"Exif\0\0").unwrap_or(raw);
    let little = match raw.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let mut t = Tiff { d: raw.to_vec(), little };
    let ifd0 = t.u32(4)? as usize;
    let n = t.u16(ifd0)? as usize;
    for i in 0..n {
        let e = ifd0 + 2 + i * 12;
        match t.u16(e)? {
            0x0112 => t.put16(e + 8, 1),
            0x8825 if mode == Metadata::KeepWithoutLocation => {
                if let Some(gps) = t.u32(e + 8) {
                    t.blank_gps(gps as usize);
                }
            }
            _ => {}
        }
    }
    t.put32(ifd0 + 2 + n * 12, 0);
    Some(t.d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::AnimationDecoder;

    fn sample(w: u32, h: u32) -> Vec<u8> {
        (0..w * h).flat_map(|i| [(i % w * 255 / w) as u8, (i / w * 255 / h) as u8, 90, 255]).collect()
    }

    fn frames(n: u32, w: u32, h: u32) -> Vec<Frame> {
        (0..n)
            .map(|i| Frame { width: w, height: h, rgba: (0..w * h).flat_map(|p| [(i * 60) as u8, (p % w * 255 / w) as u8, 40, 255]).collect(), delay_ms: 100 + i * 20 })
            .collect()
    }

    #[test]
    fn an_icon_holds_the_usual_sizes_up_to_the_pictures_own() {
        assert_eq!(ico_sizes(600, None), [16, 24, 32, 48, 64, 128, 256]);
        assert_eq!(ico_sizes(40, None), [16, 24, 32, 40]);
        assert_eq!(ico_sizes(10, None), [10]);
        assert_eq!(ico_sizes(600, Some(64)), [16, 24, 32, 48, 64]);
        assert_eq!(ico_sizes(600, Some(100)), [16, 24, 32, 48, 64, 100]);
        let bytes = ico(300, 150, &sample(300, 150), None).unwrap();
        // the directory of the file: reserved, type 1, then the count
        assert_eq!(&bytes[..4], &[0, 0, 1, 0]);
        assert_eq!(u16::from_le_bytes([bytes[4], bytes[5]]), 7);
        // the biggest one reads back as a square with the picture in the middle
        let back = image::load_from_memory_with_format(&bytes, image::ImageFormat::Ico).unwrap().to_rgba8();
        assert_eq!((back.width(), back.height()), (256, 256));
        assert_eq!(back.get_pixel(128, 5)[3], 0, "the empty band above a wide picture is see-through");
        assert_eq!(back.get_pixel(128, 128)[3], 255);
    }

    #[test]
    fn an_animation_keeps_every_frame_and_its_delay_in_each_animated_format() {
        let (w, h) = (24, 16);
        let src = frames(4, w, h);
        for format in [PictureFormat::Gif, PictureFormat::Png, PictureFormat::Webp] {
            let bytes = encode_animation(&src, format, &PictureOptions::default()).unwrap_or_else(|e| panic!("{}: {e:#}", format.label()));
            let decoded: Vec<image::Frame> = match format {
                PictureFormat::Gif => image::codecs::gif::GifDecoder::new(Cursor::new(&bytes)).unwrap().into_frames().collect::<Result<_, _>>().unwrap(),
                PictureFormat::Png => {
                    let d = image::codecs::png::PngDecoder::new(Cursor::new(&bytes)).unwrap();
                    assert!(d.is_apng().unwrap(), "a PNG with an animation chunk");
                    d.apng().unwrap().into_frames().collect::<Result<_, _>>().unwrap()
                }
                _ => image::codecs::webp::WebPDecoder::new(Cursor::new(&bytes)).unwrap().into_frames().collect::<Result<_, _>>().unwrap(),
            };
            assert_eq!(decoded.len(), 4, "{}", format.label());
            assert_eq!((decoded[0].buffer().width(), decoded[0].buffer().height()), (w, h), "{}", format.label());
            let ms = |f: &image::Frame| {
                let (n, d) = f.delay().numer_denom_ms();
                n / d.max(1)
            };
            // (a GIF counts in hundredths of a second: within 10 ms)
            assert!((ms(&decoded[0]) as i64 - 100).abs() <= 10 && (ms(&decoded[3]) as i64 - 160).abs() <= 10, "{}: {} {}", format.label(), ms(&decoded[0]), ms(&decoded[3]));
        }
        // a longest side asked for makes every frame smaller alike; a format with no frames is refused
        let small = encode_animation(&src, PictureFormat::Png, &PictureOptions { max_side: Some(12), ..Default::default() }).unwrap();
        assert_eq!(image::load_from_memory(&small).unwrap().width(), 12);
        assert!(encode_animation(&src, PictureFormat::Jpeg, &PictureOptions::default()).is_err());
        assert!(encode_animation(&[], PictureFormat::Gif, &PictureOptions::default()).is_err());
    }

    #[test]
    fn a_gif_plays_as_long_as_the_animation_it_came_from() {
        use image::AnimationDecoder;
        for (delay_ms, whole) in [(25, 1000), (33, 1320), (42, 1680), (100, 4000)] {
            let frames: Vec<Frame> = frames(40, 8, 8).into_iter().map(|f| Frame { delay_ms, ..f }).collect();
            let gif = encode_animation(&frames, PictureFormat::Gif, &PictureOptions::default()).unwrap();
            let back = image::codecs::gif::GifDecoder::new(Cursor::new(gif)).unwrap().into_frames().collect_frames().unwrap();
            let took: u32 = back.iter().map(|f| f.delay().numer_denom_ms().0).sum();
            assert_eq!(took, whole, "{delay_ms} ms a frame");
        }
    }

    #[test]
    fn webp_with_loss_is_smaller_and_close_and_lossless_is_exact() {
        let (w, h) = (96, 64);
        // (a photo's kind of picture: with fine noise on it, where lossless coding is the bigger)
        let mut seed = 0x2545_F491u32;
        let rgba: Vec<u8> = sample(w, h)
            .chunks_exact(4)
            .flat_map(|p| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let n = (seed & 15) as u8;
                [p[0].saturating_add(n), p[1].saturating_add(n), p[2].saturating_add(n), 255]
            })
            .collect();
        let lossy = webp_lossy(w, h, &rgba, true, 80, None).unwrap();
        let back = image::load_from_memory(&lossy).unwrap().to_rgba8();
        assert_eq!((back.width(), back.height()), (w, h));
        let err: u64 = back.as_raw().iter().zip(&rgba).map(|(a, b)| u64::from(a.abs_diff(*b))).sum::<u64>() / rgba.len() as u64;
        assert!(err < 12, "the average error of a quality 80 picture is {err}");
        let lossless = crate::encode_picture(crate::Picture { width: w, height: h, rgba: &rgba }, PictureFormat::Webp, &PictureOptions { quality: 100, ..Default::default() }).unwrap();
        assert_eq!(image::load_from_memory(&lossless).unwrap().to_rgba8().into_raw(), rgba);
        assert!(lossy.len() < lossless.len(), "{} against {}", lossy.len(), lossless.len());
    }

    #[test]
    fn avif_is_written_with_the_pictures_size_and_alpha() {
        let (w, h) = (64, 48);
        let mut rgba = sample(w, h);
        rgba[3] = 0;
        let bytes = avif(w, h, &rgba, ExtendedColorType::Rgba8, 70).unwrap();
        // an AVIF file is an ISO box file: "ftyp" and the brand "avif" at the start
        assert_eq!(&bytes[4..8], b"ftyp");
        assert!(bytes[8..32].windows(4).any(|b| b == b"avif"));
        assert!(bytes.windows(4).any(|b| b == b"ispe"), "the size box");
    }

    /// A TIFF structure with the orientation 6 and a GPS part, little- or big-endian.
    fn exif_with_gps(little: bool) -> Vec<u8> {
        let w16 = |v: u16| if little { v.to_le_bytes() } else { v.to_be_bytes() };
        let w32 = |v: u32| if little { v.to_le_bytes() } else { v.to_be_bytes() };
        let mut d = Vec::new();
        d.extend_from_slice(if little { b"II" } else { b"MM" });
        d.extend_from_slice(&w16(42));
        d.extend_from_slice(&w32(8));
        // IFD0 at 8: two entries: orientation (0x0112) = 6, GPS pointer (0x8825) -> 38
        d.extend_from_slice(&w16(2));
        d.extend_from_slice(&w16(0x0112));
        d.extend_from_slice(&w16(3));
        d.extend_from_slice(&w32(1));
        d.extend_from_slice(&w16(6));
        d.extend_from_slice(&[0, 0]);
        d.extend_from_slice(&w16(0x8825));
        d.extend_from_slice(&w16(4));
        d.extend_from_slice(&w32(1));
        d.extend_from_slice(&w32(38));
        d.extend_from_slice(&w32(0)); // no next IFD  (8 + 2 + 24 + 4 = 38)
        // GPS IFD at 38: one entry, 0x0002 (latitude) RATIONAL x3 at 56 -> 24 bytes of the secret place
        d.extend_from_slice(&w16(1));
        d.extend_from_slice(&w16(2));
        d.extend_from_slice(&w16(5));
        d.extend_from_slice(&w32(3));
        d.extend_from_slice(&w32(56));
        d.extend_from_slice(&w32(0));
        assert_eq!(d.len(), 56);
        d.extend_from_slice(&[0xAB; 24]);
        d
    }

    #[test]
    fn the_exif_note_is_made_ready_for_an_upright_picture() {
        for little in [true, false] {
            let raw = exif_with_gps(little);
            assert_eq!(prepare_exif(&raw, Metadata::Remove), None);
            let all = prepare_exif(&raw, Metadata::Keep).unwrap();
            let t = Tiff { d: all.clone(), little };
            assert_eq!(t.u16(8 + 2 + 8), Some(1), "the turn is now 'not turned'");
            assert!(all[56..].iter().all(|b| *b == 0xAB), "the place stays when asked for");
            let no_place = prepare_exif(&[b"Exif\0\0".as_slice(), &raw].concat(), Metadata::KeepWithoutLocation).unwrap();
            assert!(no_place[56..].iter().all(|b| *b == 0), "{little}: the place is gone from the bytes");
            assert_eq!(Tiff { d: no_place.clone(), little }.u16(38), Some(0), "and the GPS part has no entries");
            assert_eq!(no_place.len(), raw.len());
        }
        assert_eq!(prepare_exif(b"not exif at all", Metadata::Keep), None);
        assert_eq!(prepare_exif(b"II", Metadata::Keep), None);
        // (a pointer into nowhere does not panic)
        let mut bad = exif_with_gps(true);
        bad[8 + 2 + 12 + 8..8 + 2 + 12 + 12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(prepare_exif(&bad, Metadata::KeepWithoutLocation).is_some());
    }

    #[test]
    fn a_16_bit_png_and_tiff_stay_16_bit_into_png_and_tiff_and_are_refused_for_the_rest() {
        let (w, h) = (20u32, 10u32);
        let rgba16: Vec<u16> = (0..w * h).flat_map(|i| [(i * 300 % 65_536) as u16, 1000 + i as u16 * 7, 65_535 - i as u16, 65_535]).collect();
        let deep = Deep { width: w, height: h, rgba16: rgba16.clone() };
        let dir = std::env::temp_dir().join(format!("rf-convert-deep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for format in [PictureFormat::Png, PictureFormat::Tiff] {
            let bytes = encode_deep(&deep, format, &PictureOptions::default(), None).unwrap();
            let path = dir.join(format!("deep.{}", format.ext()));
            std::fs::write(&path, &bytes).unwrap();
            let back = read_deep(&path).unwrap_or_else(|| panic!("{} reads back as a deep picture", format.label()));
            assert_eq!((back.width, back.height), (w, h));
            assert_eq!(back.rgba16, rgba16, "{}: the words are the same", format.label());
        }
        // a see-through 16-bit picture keeps its alpha; one that is made smaller is still 16-bit
        let mut see = rgba16.clone();
        see[3] = 30_000;
        let bytes = encode_deep(&Deep { width: w, height: h, rgba16: see }, PictureFormat::Png, &PictureOptions { max_side: Some(10), ..Default::default() }, None).unwrap();
        assert_eq!(image::load_from_memory(&bytes).unwrap().color(), ColorType::Rgba16);
        assert!(encode_deep(&deep, PictureFormat::Jpeg, &PictureOptions::default(), None).is_err());
        // an 8-bit PNG is no deep picture
        let eight = crate::encode_picture(crate::Picture { width: w, height: h, rgba: &sample(w, h) }, PictureFormat::Png, &PictureOptions::default()).unwrap();
        std::fs::write(dir.join("eight.png"), eight).unwrap();
        assert!(read_deep(&dir.join("eight.png")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_see_through_16_bit_picture_made_smaller_gets_no_dark_edge() {
        // slanted bars of one colour, with see-through pixels that hold black between them
        let ink = [60_000u16, 30_000, 9_000];
        let rgba16: Vec<u16> = (0..64 * 64).flat_map(|i| if (i % 64 + i / 64) % 26 < 13 { [0; 4] } else { [ink[0], ink[1], ink[2], u16::MAX] }).collect();
        let deep = Deep { width: 64, height: 64, rgba16 };
        let options = PictureOptions { max_side: Some(24), ..Default::default() };
        for format in [PictureFormat::Png, PictureFormat::Tiff] {
            let small = image::load_from_memory(&encode_deep(&deep, format, &options, None).unwrap()).unwrap();
            assert_eq!((small.width(), small.color()), (24, ColorType::Rgba16));
            let small = small.into_rgba16();
            assert!(small.pixels().any(|p| (1..u16::MAX).contains(&p[3])), "some pixels are half seen");
            for p in small.pixels().filter(|p| p[3] > 0) {
                assert!((0..3).all(|c| p[c].abs_diff(ink[c]) <= 2), "{format:?}: {:?} is not the colour {ink:?}", p.0);
            }
        }
    }

    #[test]
    fn exif_goes_into_jpeg_png_and_webp_and_comes_back_out() {
        let (w, h) = (16, 16);
        let rgba = sample(w, h);
        let note = prepare_exif(&exif_with_gps(true), Metadata::KeepWithoutLocation).unwrap();
        let dir = std::env::temp_dir().join(format!("rf-convert-exif-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (format, quality) in [(PictureFormat::Jpeg, 90), (PictureFormat::Png, 90), (PictureFormat::Webp, 100), (PictureFormat::Webp, 80)] {
            let bytes = crate::encode_picture_with(crate::Picture { width: w, height: h, rgba: &rgba }, format, &PictureOptions { quality, ..Default::default() }, Some(&note)).unwrap();
            let path = dir.join(format!("x{quality}.{}", format.ext()));
            std::fs::write(&path, bytes).unwrap();
            let back = read_exif(&path).unwrap_or_else(|| panic!("{} q{quality} carries the note", format.label()));
            assert_eq!(prepare_exif(&back, Metadata::Keep).map(|b| b.len()), Some(note.len()), "{} q{quality}", format.label());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
