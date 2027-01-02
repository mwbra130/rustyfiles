//! Rotating images 90° ("Rotate left / right"), as the Windows build does it (`rf_win::rotate`), with no new dependency.
//!
//! * JPEG: only the EXIF orientation note changes. The picture's data is not touched, so nothing is lost and it is instant. File
//!   managers, viewers and browsers (and our own thumbnails) turn the picture by that note. A JPEG with no EXIF part gets a small
//!   one that holds only the orientation. A JPEG whose EXIF part has no orientation entry cannot be turned this way (adding an entry
//!   would move every offset of the EXIF part, and a maker's note has offsets of its own that cannot be followed), and it is not
//!   re-encoded behind the user's back either: it says so.
//! * PNG, BMP and a GIF of one picture: the pixels are turned and written back in the same format, which loses nothing in these.
//!   An animated PNG is refused, as an animated GIF is, and a still PNG keeps what it holds beside the pixels (its texts and its
//!   colour profile among them), the same way the Windows build keeps them.
//!
//! The result is written to a new file next to the original and replaces it only when it is complete, with the original's
//! permissions. Formats that cannot be turned without a loss here (WebP, ICO, TIFF with several pages, HEIC) are not offered.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

/// The largest JPEG that is read whole to change its note.
const MAX_JPEG: u64 = 512 * 1024 * 1024;

fn ext_of(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

fn is_jpeg(path: &Path) -> bool {
    matches!(ext_of(path).as_str(), "jpg" | "jpeg" | "jfif" | "jpe")
}

/// Formats that can be turned.
pub fn can_rotate(path: &Path) -> bool {
    path.file_name().is_some_and(can_rotate_name)
}

/// [`can_rotate`] told by the file name alone, without building the path or
/// lowercasing the extension: the command bar asks it on every frame.
pub fn can_rotate_name(name: &std::ffi::OsStr) -> bool {
    Path::new(name).extension().is_some_and(|e| {
        ["jpg", "jpeg", "jfif", "jpe", "png", "bmp", "gif"].iter().any(|known| e.eq_ignore_ascii_case(known))
    })
}

/// The next EXIF orientation after a 90° turn (mirrored variants included).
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

/// Where the orientation of a JPEG is written.
#[derive(Debug, PartialEq)]
enum Note {
    /// The two bytes of the value are at `at`; `little` is the byte order of the EXIF part.
    At { at: usize, little: bool, value: u16 },
    /// There is an EXIF part, with no orientation entry.
    Missing,
    /// There is no EXIF part.
    NoExif,
}

fn u16_at(d: &[u8], at: usize, little: bool) -> Option<u16> {
    let b: [u8; 2] = d.get(at..at + 2)?.try_into().ok()?;
    Some(if little { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
}

fn u32_at(d: &[u8], at: usize, little: bool) -> Option<u32> {
    let b: [u8; 4] = d.get(at..at + 4)?.try_into().ok()?;
    Some(if little { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
}

/// Looks for the orientation of a JPEG (`data` is the whole file).
fn find_note(data: &[u8]) -> Result<Note> {
    ensure!(data.starts_with(&[0xFF, 0xD8]), "this is not a JPEG file");
    let mut pos = 2;
    while pos + 4 <= data.len() {
        ensure!(data[pos] == 0xFF, "the JPEG file is damaged");
        let marker = data[pos + 1];
        // (fill bytes, and markers that have no length)
        if marker == 0xFF {
            pos += 1;
            continue;
        }
        if marker == 0x01 || (0xD0..=0xD9).contains(&marker) {
            pos += 2;
            continue;
        }
        // (the picture's own data starts here: no note after it)
        if marker == 0xDA {
            break;
        }
        let len = u16_at(data, pos + 2, false).context("the JPEG file is damaged")? as usize;
        ensure!(len >= 2 && pos + 2 + len <= data.len(), "the JPEG file is damaged");
        let body = &data[pos + 4..pos + 2 + len];
        if marker == 0xE1 && body.starts_with(b"Exif\0\0") {
            return exif_note(data, pos + 4 + 6, pos + 2 + len);
        }
        pos += 2 + len;
    }
    Ok(Note::NoExif)
}

/// The orientation entry of the EXIF part `data[start..end]` (its TIFF structure).
fn exif_note(data: &[u8], start: usize, end: usize) -> Result<Note> {
    let tiff = &data[start..end];
    let little = match tiff.get(..2) {
        Some(b"II") => true,
        Some(b"MM") => false,
        _ => bail!("the EXIF part of the JPEG file is damaged"),
    };
    ensure!(u16_at(tiff, 2, little) == Some(42), "the EXIF part of the JPEG file is damaged");
    let ifd = u32_at(tiff, 4, little).context("the EXIF part of the JPEG file is damaged")? as usize;
    let count = u16_at(tiff, ifd, little).context("the EXIF part of the JPEG file is damaged")? as usize;
    for i in 0..count {
        let entry = ifd + 2 + i * 12;
        let tag = u16_at(tiff, entry, little).context("the EXIF part of the JPEG file is damaged")?;
        if tag == 0x0112 {
            // (a SHORT, one of it: the value sits in the entry itself)
            ensure!(u16_at(tiff, entry + 2, little) == Some(3) && u32_at(tiff, entry + 4, little) == Some(1), "the orientation of the JPEG file is not in a form that can be changed");
            let value = u16_at(tiff, entry + 8, little).context("the EXIF part of the JPEG file is damaged")?;
            return Ok(Note::At { at: start + entry + 8, little, value });
        }
    }
    Ok(Note::Missing)
}

/// A small EXIF part that holds only the orientation, as a JPEG segment.
fn new_exif_segment(orientation: u16) -> Vec<u8> {
    let mut s = vec![0xFF, 0xE1, 0x00, 34];
    s.extend_from_slice(b"Exif\0\0");
    // TIFF structure, big endian: header, one entry (orientation, SHORT, 1), no next directory
    s.extend_from_slice(b"MM\0\x2A\0\0\0\x08");
    s.extend_from_slice(&[0, 1]);
    s.extend_from_slice(&[0x01, 0x12, 0, 3, 0, 0, 0, 1]);
    s.extend_from_slice(&orientation.to_be_bytes());
    s.extend_from_slice(&[0, 0]);
    s.extend_from_slice(&[0, 0, 0, 0]);
    s
}

/// The JPEG `data` turned: the orientation note changed, or put in. Gives the new file's bytes.
fn turn_jpeg(data: Vec<u8>, clockwise: bool) -> Result<Vec<u8>> {
    match find_note(&data)? {
        Note::At { at, little, value } => {
            let new = next_orientation(value, clockwise);
            let bytes = if little { new.to_le_bytes() } else { new.to_be_bytes() };
            let mut data = data;
            data[at..at + 2].copy_from_slice(&bytes);
            Ok(data)
        }
        Note::Missing => bail!("this JPEG has EXIF information with no orientation, and cannot be turned without changing its picture"),
        Note::NoExif => {
            let segment = new_exif_segment(next_orientation(1, clockwise));
            // (after a JFIF part when that comes first, as it does in most files)
            let mut at = 2;
            if data.get(2..4) == Some(&[0xFF, 0xE0]) {
                let len = u16_at(&data, 4, false).context("the JPEG file is damaged")? as usize;
                ensure!(len >= 2 && 4 + len <= data.len(), "the JPEG file is damaged");
                at = 4 + len;
            }
            let mut out = Vec::with_capacity(data.len() + segment.len());
            out.extend_from_slice(&data[..at]);
            out.extend_from_slice(&segment);
            out.extend_from_slice(&data[at..]);
            Ok(out)
        }
    }
}

/// The orientation a JPEG has now (1 when it says nothing).
#[cfg(test)]
fn orientation_of(data: &[u8]) -> Result<u16> {
    Ok(match find_note(data)? {
        Note::At { value, .. } => value,
        _ => 1,
    })
}

/// A new file next to `path`, named at random, that no one else made (create-new), and the open file.
fn scratch_next_to(path: &Path) -> Result<(PathBuf, std::fs::File)> {
    use std::hash::{BuildHasher, Hasher};
    let dir = path.parent().context("the file has no folder")?;
    for _ in 0..32 {
        // (a random name: one that can be guessed could be made by someone else first)
        let n = std::collections::hash_map::RandomState::new().build_hasher().finish();
        let tmp = dir.join(format!(".rustyfiles-rotate-{n:016x}"));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(f) => return Ok((tmp, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    bail!("a place for the new file could not be made")
}

/// Gives the file `to` the `user.` extended attributes of `from`: the tags, stars and comment other file managers put on a picture. The new
/// file took the old one's place without them (#8676). What cannot be written is left out: the picture is turned all the same.
fn copy_user_attributes(from: &Path, to: &std::fs::File) {
    use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};
    let Ok(from) = std::ffi::CString::new(from.as_os_str().as_bytes()) else { return };
    // asked twice: how long the answer is, then the answer itself
    let read = |call: &dyn Fn(*mut u8, usize) -> isize| {
        let mut buf = vec![0u8; usize::try_from(call(std::ptr::null_mut(), 0)).ok()?];
        let n = usize::try_from(call(buf.as_mut_ptr(), buf.len())).ok()?;
        buf.truncate(n);
        Some(buf)
    };
    // SAFETY: the path and each name are C strings, `to` stays open, and every buffer is given with its own length
    let Some(names) = read(&|p, len| unsafe { libc::listxattr(from.as_ptr(), p.cast(), len) }) else { return };
    for name in names.split_inclusive(|b| *b == 0).filter(|n| n.starts_with(b"user.")) {
        let Ok(name) = std::ffi::CStr::from_bytes_with_nul(name) else { continue };
        let Some(value) = read(&|p, len| unsafe { libc::getxattr(from.as_ptr(), name.as_ptr(), p.cast(), len) }) else { continue };
        if unsafe { libc::fsetxattr(to.as_raw_fd(), name.as_ptr(), value.as_ptr().cast(), value.len(), 0) } != 0 {
            log::info!("rotate: {name:?} is not kept: {}", std::io::Error::last_os_error());
        }
    }
}

/// Writes what `write` gives over `path` through a new file: the original is replaced only when the new one is complete, and keeps its
/// permissions, tags and comment.
fn replace_with(path: &Path, write: impl FnOnce(&mut std::fs::File) -> Result<()>) -> Result<()> {
    let permissions = std::fs::metadata(path)?.permissions();
    let (tmp, mut file) = scratch_next_to(path)?;
    let done = (|| -> Result<()> {
        write(&mut file)?;
        file.flush()?;
        copy_user_attributes(path, &file);
        file.sync_all()?;
        drop(file);
        std::fs::set_permissions(&tmp, permissions)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done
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
/// of what the encoder made up. The same rule as the Windows build (`rf_win::rotate`).
fn png_with_parts(old: &[u8], new: &[u8]) -> Result<Vec<u8>> {
    let damaged = || anyhow::Error::msg("the PNG file is damaged");
    let (old, new) = (png_chunks(old).ok_or_else(damaged)?, png_chunks(new).ok_or_else(damaged)?);
    // (IHDR's data starts at 8: width, height, bits, color type)
    let colors = |chunks: &[([u8; 4], &[u8])]| chunks.first().and_then(|(_, ihdr)| Some((*ihdr.get(16)?, *ihdr.get(17)?)));
    let (was, is) = (colors(&old).ok_or_else(damaged)?, colors(&new).ok_or_else(damaged)?);
    let has = |name: &[u8; 4]| old.iter().any(|(n, _)| n == name);
    // (gray with transparency can come back as RGB: the profile of a gray picture does not fit that)
    if has(b"iCCP") && (was.1 & 2 == 0) != (is.1 & 2 == 0) {
        bail!("this PNG cannot be turned without changing its colours. The file was left as it was");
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

/// Turns the pixels of a PNG, BMP or one-picture GIF and writes it back in the same format.
fn turn_pixels(path: &Path, clockwise: bool) -> Result<()> {
    use image::{ImageDecoder, ImageEncoder, ImageFormat};
    let format = match ext_of(path).as_str() {
        "png" => ImageFormat::Png,
        "bmp" => ImageFormat::Bmp,
        "gif" => ImageFormat::Gif,
        _ => bail!("this kind of file cannot be turned"),
    };
    if format == ImageFormat::Gif {
        use image::AnimationDecoder;
        let decoder = image::codecs::gif::GifDecoder::new(std::io::BufReader::new(std::fs::File::open(path)?))?;
        ensure!(decoder.into_frames().take(2).count() < 2, "an animated GIF cannot be turned");
    }
    let old_png = if format == ImageFormat::Png { std::fs::read(path)? } else { Vec::new() };
    // (the decoder sees the first picture of an animated PNG only: turning it would throw the rest away with no warning)
    ensure!(!png_chunks(&old_png).is_some_and(|c| c.iter().any(|(n, _)| n == b"acTL")), "an animated PNG cannot be turned");
    let mut decoder = image::ImageReader::open(path)?.with_guessed_format()?.into_decoder()?;
    image::Limits::default().reserve(decoder.total_bytes())?;
    let profile = decoder.icc_profile().ok().flatten();
    let img = image::DynamicImage::from_decoder(decoder)?;
    let turned = if clockwise { img.rotate90() } else { img.rotate270() };
    replace_with(path, |f| {
        if png_chunks(&old_png).is_some() {
            // (what the file holds beside the pixels goes back byte for byte: its texts and its colour profile among them)
            let mut buf = Vec::new();
            turned.write_to(&mut std::io::Cursor::new(&mut buf), ImageFormat::Png)?;
            return Ok(f.write_all(&png_with_parts(&old_png, &buf)?)?);
        }
        let mut out = std::io::BufWriter::new(&mut *f);
        match profile {
            // (what its colours mean: without it a picture from a wide-gamut screen looks washed out or too strong, #8677)
            Some(profile) if format == ImageFormat::Png => {
                let mut encoder = image::codecs::png::PngEncoder::new(&mut out);
                encoder.set_icc_profile(profile)?;
                turned.write_with_encoder(encoder)?;
            }
            _ => turned.write_to(&mut out, format)?,
        }
        out.flush()?;
        Ok(())
    })
}

/// Rotates one image by 90° (clockwise or counter-clockwise).
pub fn rotate(path: &Path, clockwise: bool) -> Result<()> {
    ensure!(can_rotate(path), "this kind of file cannot be turned");
    // (a link is followed: the file it names is the one that is turned, and the link stays)
    let path = std::fs::canonicalize(path)?;
    ensure!(std::fs::metadata(&path)?.is_file(), "this is not a file");
    if is_jpeg(&path) {
        ensure!(std::fs::metadata(&path)?.len() <= MAX_JPEG, "this JPEG file is too big to be turned");
        let data = std::fs::read(&path)?;
        let turned = turn_jpeg(data, clockwise)?;
        replace_with(&path, |f| Ok(f.write_all(&turned)?))
    } else {
        turn_pixels(&path, clockwise)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{GenericImageView, ImageDecoder, Rgb, RgbImage};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("rf-rotate-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn file(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A 4 x 2 picture: red on the left half, blue on the right.
    fn picture() -> RgbImage {
        RgbImage::from_fn(4, 2, |x, _| if x < 2 { Rgb([255, 0, 0]) } else { Rgb([0, 0, 255]) })
    }

    fn jpeg_bytes() -> Vec<u8> {
        let mut out = Vec::new();
        picture().write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Jpeg).unwrap();
        out
    }

    /// What a decoder is told about the turn of a JPEG.
    fn decoder_says(path: &Path) -> image::metadata::Orientation {
        let mut d = image::ImageReader::open(path).unwrap().with_guessed_format().unwrap().into_decoder().unwrap();
        d.orientation().unwrap()
    }

    #[test]
    fn the_orientations_follow_each_other_both_ways() {
        assert_eq!(next_orientation(1, true), 6);
        assert_eq!(next_orientation(6, true), 3);
        assert_eq!(next_orientation(3, true), 8);
        assert_eq!(next_orientation(8, true), 1);
        assert_eq!(next_orientation(1, false), 8);
        assert_eq!(next_orientation(6, false), 1);
        assert_eq!(next_orientation(2, true), 7);
        assert_eq!(next_orientation(0, true), 6, "what is no orientation counts as 1");
        for start in 1..=8u16 {
            let mut o = start;
            for _ in 0..4 {
                o = next_orientation(o, true);
            }
            assert_eq!(o, start, "four turns are none");
            assert_eq!(next_orientation(next_orientation(start, true), false), start);
        }
    }

    #[test]
    fn the_kinds_that_are_offered() {
        for yes in ["a.jpg", "a.JPEG", "a.jfif", "a.jpe", "a.png", "a.BMP", "a.gif"] {
            assert!(can_rotate(Path::new(yes)), "{yes}");
        }
        for no in ["a.webp", "a.ico", "a.tif", "a.heic", "a.txt", "a"] {
            assert!(!can_rotate(Path::new(no)), "{no}");
        }
    }

    #[test]
    fn a_turned_picture_keeps_its_tags_and_its_stars() {
        use std::os::unix::ffi::OsStrExt;
        let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap();
        let s = Scratch::new("tags");
        for name in ["a.jpg", "a.png"] {
            let path = s.file(name);
            picture().save(&path).unwrap();
            for (key, value) in [(c"user.xdg.tags", "beach,summer"), (c"user.baloo.rating", "8"), (c"user.empty", "")] {
                // SAFETY: C strings, and the value with its own length
                if unsafe { libc::setxattr(c(&path).as_ptr(), key.as_ptr(), value.as_ptr().cast(), value.len(), 0) } != 0 {
                    eprintln!("skipped: the temp folder's file system has no extended attributes");
                    return;
                }
            }
            rotate(&path, true).unwrap();
            for (key, value) in [(c"user.xdg.tags", "beach,summer"), (c"user.baloo.rating", "8"), (c"user.empty", "")] {
                let mut buf = [0u8; 64];
                // SAFETY: as above
                let n = unsafe { libc::getxattr(c(&path).as_ptr(), key.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
                assert_eq!(usize::try_from(n).ok().map(|n| &buf[..n]), Some(value.as_bytes()), "{name}: {key:?}");
            }
        }
    }

    #[test]
    fn a_jpeg_with_no_exif_gets_one_and_its_picture_is_not_touched() {
        let s = Scratch::new("noexif");
        let (path, original) = (s.file("a.jpg"), jpeg_bytes());
        assert_eq!(find_note(&original).unwrap(), Note::NoExif);
        std::fs::write(&path, &original).unwrap();
        rotate(&path, true).unwrap();
        let after = std::fs::read(&path).unwrap();
        assert_eq!(orientation_of(&after).unwrap(), 6);
        assert_eq!(decoder_says(&path), image::metadata::Orientation::Rotate90);
        // the picture's own data is the same, byte for byte: the new part is all that came in
        assert_eq!(after.len(), original.len() + 36);
        // (the new part is put after the JFIF part, when that comes first)
        let at = if original[2..4] == [0xFF, 0xE0] { 4 + u16::from_be_bytes([original[4], original[5]]) as usize } else { 2 };
        assert_eq!([&after[..at], &after[at + 36..]].concat(), original, "taking the new part out gives the old file");
        // what the thumbnails do: the picture is decoded as it is and turned by the note
        let mut shown = image::open(&path).unwrap();
        assert_eq!(shown.dimensions(), (4, 2), "the data is as it was");
        shown.apply_orientation(decoder_says(&path));
        assert_eq!(shown.dimensions(), (2, 4), "shown by the note, it stands");
        // and again: it is the note that changes now
        rotate(&path, true).unwrap();
        assert_eq!(orientation_of(&std::fs::read(&path).unwrap()).unwrap(), 3);
        rotate(&path, false).unwrap();
        rotate(&path, false).unwrap();
        assert_eq!(orientation_of(&std::fs::read(&path).unwrap()).unwrap(), 1);
        assert_eq!(std::fs::read(&path).unwrap().len(), original.len() + 36, "the file did not grow again");
    }

    /// A JPEG with an EXIF part of the given byte order that has the orientation and one more entry (the make).
    fn jpeg_with_exif(little: bool, orientation: u16) -> Vec<u8> {
        let (u16b, u32b): (fn(u16) -> [u8; 2], fn(u32) -> [u8; 4]) = if little { (u16::to_le_bytes, u32::to_le_bytes) } else { (u16::to_be_bytes, u32::to_be_bytes) };
        let mut tiff = Vec::new();
        tiff.extend_from_slice(if little { b"II" } else { b"MM" });
        tiff.extend_from_slice(&u16b(42));
        tiff.extend_from_slice(&u32b(8));
        tiff.extend_from_slice(&u16b(2));
        // make: ASCII, 6 bytes, stored after the entries (at 38)
        tiff.extend_from_slice(&u16b(0x010F));
        tiff.extend_from_slice(&u16b(2));
        tiff.extend_from_slice(&u32b(6));
        tiff.extend_from_slice(&u32b(38));
        // orientation
        tiff.extend_from_slice(&u16b(0x0112));
        tiff.extend_from_slice(&u16b(3));
        tiff.extend_from_slice(&u32b(1));
        tiff.extend_from_slice(&u16b(orientation));
        tiff.extend_from_slice(&[0, 0]);
        tiff.extend_from_slice(&u32b(0));
        tiff.extend_from_slice(b"Canon\0");
        let mut seg = vec![0xFF, 0xE1];
        seg.extend_from_slice(&((2 + 6 + tiff.len()) as u16).to_be_bytes());
        seg.extend_from_slice(b"Exif\0\0");
        seg.extend_from_slice(&tiff);
        let plain = jpeg_bytes();
        let mut out = plain[..2].to_vec();
        out.extend_from_slice(&seg);
        out.extend_from_slice(&plain[2..]);
        out
    }

    #[test]
    fn an_exif_orientation_is_changed_in_place_in_either_byte_order() {
        for little in [true, false] {
            let s = Scratch::new(if little { "little" } else { "big" });
            let path = s.file("a.jpeg");
            let original = jpeg_with_exif(little, 6);
            std::fs::write(&path, &original).unwrap();
            rotate(&path, true).unwrap();
            let after = std::fs::read(&path).unwrap();
            assert_eq!(after.len(), original.len(), "nothing moved");
            assert_eq!(orientation_of(&after).unwrap(), 3);
            let differing = original.iter().zip(&after).filter(|(a, b)| a != b).count();
            assert_eq!(differing, 1, "only the orientation's byte changed");
            assert_eq!(decoder_says(&path), image::metadata::Orientation::Rotate180);
            rotate(&path, false).unwrap();
            assert_eq!(orientation_of(&std::fs::read(&path).unwrap()).unwrap(), 6);
            assert_eq!(std::fs::read(&path).unwrap(), original, "turned back, it is the file it was");
        }
    }

    #[test]
    fn a_jpeg_with_exif_but_no_orientation_says_so_and_is_left_alone() {
        let s = Scratch::new("missing");
        let path = s.file("a.jpg");
        // an EXIF part with one entry that is not the orientation (the make)
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"MM\0\x2A\0\0\0\x08\0\x01");
        tiff.extend_from_slice(&[0x01, 0x0F, 0, 2, 0, 0, 0, 2, b'A', 0, 0, 0]);
        tiff.extend_from_slice(&[0, 0, 0, 0]);
        let mut seg = vec![0xFF, 0xE1];
        seg.extend_from_slice(&((2 + 6 + tiff.len()) as u16).to_be_bytes());
        seg.extend_from_slice(b"Exif\0\0");
        seg.extend_from_slice(&tiff);
        let plain = jpeg_bytes();
        let mut data = plain[..2].to_vec();
        data.extend_from_slice(&seg);
        data.extend_from_slice(&plain[2..]);
        std::fs::write(&path, &data).unwrap();
        let err = rotate(&path, true).unwrap_err();
        assert!(format!("{err:#}").contains("no orientation"), "{err:#}");
        assert_eq!(std::fs::read(&path).unwrap(), data, "the file is as it was");
    }

    #[test]
    fn damaged_and_foreign_files_are_errors_and_not_changed() {
        let s = Scratch::new("damaged");
        let path = s.file("a.jpg");
        std::fs::write(&path, b"this is no picture").unwrap();
        assert!(rotate(&path, true).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"this is no picture");
        let cut = s.file("cut.jpg");
        let mut data = jpeg_with_exif(false, 6);
        data.truncate(20);
        std::fs::write(&cut, &data).unwrap();
        assert!(rotate(&cut, true).is_err());
        assert!(rotate(&s.file("missing.jpg"), true).is_err());
        let names: Vec<_> = std::fs::read_dir(&s.0).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert!(names.iter().all(|n| !n.starts_with(".rustyfiles-rotate-")), "no scratch file is left: {names:?}");
    }

    #[test]
    fn a_png_is_turned_by_its_pixels() {
        let s = Scratch::new("png");
        let path = s.file("a.png");
        picture().save(&path).unwrap();
        rotate(&path, true).unwrap();
        let img = image::open(&path).unwrap();
        assert_eq!(img.dimensions(), (2, 4));
        // turned clockwise, the left half (red) is on top
        assert_eq!(img.get_pixel(0, 0).0[..3], [255, 0, 0]);
        assert_eq!(img.get_pixel(0, 3).0[..3], [0, 0, 255]);
        rotate(&path, false).unwrap();
        assert_eq!(image::open(&path).unwrap().to_rgb8(), picture(), "turned back, it is the picture it was");
        rotate(&path, false).unwrap();
        let img = image::open(&path).unwrap();
        assert_eq!(img.get_pixel(0, 0).0[..3], [0, 0, 255], "counter-clockwise, the right half is on top");
    }

    #[test]
    fn a_png_keeps_its_transparency_and_a_bmp_is_turned() {
        let s = Scratch::new("alpha");
        let path = s.file("a.png");
        image::RgbaImage::from_fn(3, 1, |x, _| image::Rgba([10, 20, 30, if x == 0 { 0 } else { 255 }])).save(&path).unwrap();
        rotate(&path, true).unwrap();
        let img = image::open(&path).unwrap();
        assert_eq!(img.dimensions(), (1, 3));
        assert_eq!(img.get_pixel(0, 0).0, [10, 20, 30, 0]);
        assert_eq!(img.get_pixel(0, 2).0, [10, 20, 30, 255]);
        let bmp = s.file("a.bmp");
        picture().save(&bmp).unwrap();
        rotate(&bmp, true).unwrap();
        assert_eq!(image::open(&bmp).unwrap().dimensions(), (2, 4));
    }

    #[test]
    fn a_turned_png_keeps_its_colour_profile() {
        use image::ImageEncoder;
        let profile = |path: &Path| image::ImageReader::open(path).unwrap().into_decoder().unwrap().icc_profile().unwrap();
        let s = Scratch::new("profile");
        let path = s.file("a.png");
        let mut encoder = image::codecs::png::PngEncoder::new(std::fs::File::create(&path).unwrap());
        encoder.set_icc_profile(b"Display P3 would be here".to_vec()).unwrap();
        picture().write_with_encoder(encoder).unwrap();
        assert!(profile(&path).is_some());
        rotate(&path, true).unwrap();
        assert_eq!(profile(&path).as_deref(), Some(&b"Display P3 would be here"[..]));
        assert_eq!(image::open(&path).unwrap().dimensions(), (2, 4));
        // one without a profile gets none
        let plain = s.file("plain.png");
        picture().save(&plain).unwrap();
        rotate(&plain, true).unwrap();
        assert_eq!(profile(&plain), None);
    }

    /// Issue 9001: only the first picture was read, and written over all of them.
    #[test]
    fn an_animated_png_is_refused_and_left_as_it_is() {
        let s = Scratch::new("apng");
        let many = s.file("many.png");
        let mut enc = png::Encoder::new(std::fs::File::create(&many).unwrap(), 2, 1);
        enc.set_color(png::ColorType::Rgb);
        enc.set_animated(2, 0).unwrap();
        let mut w = enc.write_header().unwrap();
        for shade in [10, 200] {
            w.write_image_data(&[shade; 6]).unwrap();
        }
        w.finish().unwrap();
        let before = std::fs::read(&many).unwrap();
        let err = rotate(&many, true).unwrap_err();
        assert!(format!("{err:#}").contains("animated"), "{err:#}");
        assert_eq!(std::fs::read(&many).unwrap(), before);
    }

    fn chunk(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut c = (data.len() as u32).to_be_bytes().to_vec();
        c.extend_from_slice(name);
        c.extend_from_slice(data);
        c.extend_from_slice(&crc32fast::hash(&c[4..]).to_be_bytes());
        c
    }

    /// The test picture as a PNG with `before` after its header and `after` before its end.
    fn png_bytes(before: &[Vec<u8>], after: &[Vec<u8>]) -> Vec<u8> {
        let mut plain = Vec::new();
        picture().write_to(&mut std::io::Cursor::new(&mut plain), image::ImageFormat::Png).unwrap();
        // (signature 8 and IHDR 25 bytes; IEND 12)
        [&plain[..33], &before.concat(), &plain[33..plain.len() - 12], &after.concat(), &plain[plain.len() - 12..]].concat()
    }

    #[test]
    fn an_animated_png_is_refused_and_a_still_one_keeps_its_notes() {
        let s = Scratch::new("png-notes");
        let animated = s.file("animated.png");
        let data = png_bytes(&[chunk(b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0])], &[]);
        std::fs::write(&animated, &data).unwrap();
        let err = rotate(&animated, true).unwrap_err();
        assert!(format!("{err:#}").contains("animated"), "{err:#}");
        assert_eq!(std::fs::read(&animated).unwrap(), data, "the file is as it was");

        let path = s.file("a.png");
        let note = chunk(b"tEXt", b"Note\0keep me");
        let resolution = |x: u32, y: u32| chunk(b"pHYs", &[&x.to_be_bytes()[..], &y.to_be_bytes(), &[1]].concat());
        let late = chunk(b"tIME", &[7, 234, 11, 3, 10, 0, 0]);
        std::fs::write(&path, png_bytes(&[note.clone(), resolution(300, 150)], &[late.clone()])).unwrap();
        rotate(&path, true).unwrap();
        let after = std::fs::read(&path).unwrap();
        let chunks = png_chunks(&after).unwrap();
        let has = |part: &[u8]| chunks.iter().any(|(_, c)| *c == part);
        assert!(has(&note), "the text note stays");
        assert!(has(&late), "the time stays");
        assert!(has(&resolution(150, 300)), "the resolution turns with the picture");
        assert_eq!(image::open(&path).unwrap().dimensions(), (2, 4));
    }

    #[test]
    fn a_gif_of_one_picture_is_turned_and_an_animated_one_is_refused() {
        use image::{Delay, Frame};
        let s = Scratch::new("gif");
        let one = s.file("one.gif");
        picture().save(&one).unwrap();
        rotate(&one, true).unwrap();
        assert_eq!(image::open(&one).unwrap().to_rgb8().dimensions(), (2, 4));
        let many = s.file("many.gif");
        {
            let mut enc = image::codecs::gif::GifEncoder::new(std::fs::File::create(&many).unwrap());
            for _ in 0..2 {
                let frame = Frame::from_parts(image::DynamicImage::ImageRgb8(picture()).to_rgba8(), 0, 0, Delay::from_numer_denom_ms(100, 1));
                enc.encode_frame(frame).unwrap();
            }
        }
        let before = std::fs::read(&many).unwrap();
        let err = rotate(&many, true).unwrap_err();
        assert!(format!("{err:#}").contains("animated"), "{err:#}");
        assert_eq!(std::fs::read(&many).unwrap(), before);
    }

    #[test]
    fn the_permissions_stay_and_a_link_is_followed() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let s = Scratch::new("perm");
        let path = s.file("a.png");
        picture().save(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        let link = s.file("link.png");
        symlink(&path, &link).unwrap();
        rotate(&link, true).unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "the link is still a link");
        assert_eq!(image::open(&path).unwrap().to_rgb8().dimensions(), (2, 4), "the file it names was turned");
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o640);
    }
}
