//! The cover picture a video file carries: a Matroska attachment (`cover.jpg`), or the `covr` tag of an MP4. Only the picture's own
//! bytes (a JPEG or PNG) come back; decoding them is the caller's.

use std::io::{Read, Seek, SeekFrom};

use crate::mkv::{self, Src, id};
use crate::mp4;

/// A picture above this is no cover.
const COVER_MAX: u64 = 32 << 20;
/// Attachments looked at: a film brings a few pictures and some dozens of fonts.
const ATTACHMENTS_MAX: usize = 512;
/// Top level elements stepped over on the way to the attachments.
const ELEMENTS_MAX: usize = 256;

/// The file's cover picture, `None` when it has none or is no Matroska or MP4 file.
pub fn read<R: Read + Seek>(r: &mut R) -> Option<Vec<u8>> {
    let mut head = Vec::new();
    r.seek(SeekFrom::Start(0)).ok()?;
    r.by_ref().take(16).read_to_end(&mut head).ok()?;
    if mkv::is_ebml(&head) { in_matroska(r) } else { in_mp4(r) }
}

fn in_matroska<R: Read + Seek>(r: &mut R) -> Option<Vec<u8>> {
    let len = r.seek(SeekFrom::End(0)).ok()?;
    let mut s = Src { r, len, buf: Vec::new(), base: 0 };
    let mut pos = 0u64;
    let mut seg: Option<u64> = None;
    let mut listed: Option<u64> = None;
    for _ in 0..ELEMENTS_MAX {
        let (i, size, hl) = mkv::header(s.get(pos, 12).ok()?)?;
        let payload = pos + hl as u64;
        match i {
            id::SEGMENT if seg.is_none() => {
                seg = Some(payload);
                pos = payload;
                continue;
            }
            id::ATTACHMENTS => return attached(&mut s, payload, size?),
            id::SEEK_HEAD if listed.is_none() && size.is_some_and(|z| z <= 1 << 20) => {
                listed = mkv::listed_position(s.get(payload, size? as usize).ok()?, id::ATTACHMENTS, seg?);
            }
            // (what stands behind the pictures is reached through the list at the file's start only: the film is not walked)
            id::CLUSTER => break,
            _ => {}
        }
        pos = payload.checked_add(size?)?;
    }
    let at = listed?;
    match mkv::header(s.get(at, 12).ok()?)? {
        (id::ATTACHMENTS, Some(z), hl) => attached(&mut s, at + hl as u64, z),
        _ => None,
    }
}

/// The best picture among the attached files of the element at `pos`; the files themselves (fonts too) are stepped over unread.
fn attached<R: Read + Seek>(s: &mut Src<R>, mut pos: u64, size: u64) -> Option<Vec<u8>> {
    let end = pos.checked_add(size)?.min(s.len);
    let mut best: Option<(u8, u64, u64)> = None;
    for _ in 0..ATTACHMENTS_MAX {
        if pos >= end {
            break;
        }
        let Some((i, Some(z), hl)) = mkv::header(s.get(pos, 12).ok()?) else { break };
        let payload = pos + hl as u64;
        let Some(next) = payload.checked_add(z) else { break };
        if i == id::ATTACHED_FILE
            && let Some((rank, at, n)) = picture_of(s, payload, next.min(end))
            && best.is_none_or(|(b, ..)| rank < b)
        {
            best = Some((rank, at, n));
        }
        pos = next;
    }
    let (_, at, n) = best?;
    let b = s.get(at, n as usize).ok()?;
    (b.len() as u64 == n).then(|| b.to_vec())
}

/// How good a cover the attached file from `pos` to `end` is (lower is better), and where its bytes are.
fn picture_of<R: Read + Seek>(s: &mut Src<R>, mut pos: u64, end: u64) -> Option<(u8, u64, u64)> {
    let (mut name, mut mime, mut data) = (String::new(), String::new(), None);
    for _ in 0..16 {
        if pos >= end {
            break;
        }
        let (i, size, hl) = mkv::header(s.get(pos, 12).ok()?)?;
        let (payload, z) = (pos + hl as u64, size?);
        match i {
            id::FILE_NAME if z <= 4096 => name = mkv::text(s.get(payload, z as usize).ok()?).to_ascii_lowercase(),
            id::FILE_MIME_TYPE if z <= 256 => mime = mkv::text(s.get(payload, z as usize).ok()?).to_ascii_lowercase(),
            id::FILE_DATA => data = Some((payload, z)),
            _ => {}
        }
        pos = payload.checked_add(z)?;
    }
    let (at, z) = data.filter(|(_, z)| (1..=COVER_MAX).contains(z))?;
    if !mime.starts_with("image/") {
        return None;
    }
    // (the names Matroska gives them: the upright one first, then the wide one, then the small copies)
    let rank = match name.rsplit_once('.').map_or(name.as_str(), |(stem, _)| stem) {
        "cover" => 0,
        "cover_land" => 1,
        "small_cover" => 2,
        "small_cover_land" => 3,
        _ => 4,
    };
    Some((rank, at, z))
}

fn in_mp4<R: Read + Seek>(r: &mut R) -> Option<Vec<u8>> {
    let end = r.seek(SeekFrom::End(0)).ok()?;
    let (moov, moov_end) = find_box(r, 0, end, b"moov")?;
    if moov_end - moov > mp4::MOOV_MAX {
        return None;
    }
    let (udta, udta_end) = find_box(r, moov, moov_end, b"udta")?;
    let (meta, meta_end) = find_box(r, udta, udta_end, b"meta")?;
    // (version and flags stand before the boxes; QuickTime leaves them out)
    let mut kind = [0u8; 4];
    r.seek(SeekFrom::Start(meta + 4)).ok()?;
    r.read_exact(&mut kind).ok()?;
    let meta = if &kind == b"hdlr" { meta } else { meta + 4 };
    let (ilst, ilst_end) = find_box(r, meta, meta_end, b"ilst")?;
    let (covr, covr_end) = find_box(r, ilst, ilst_end, b"covr")?;
    let (data, data_end) = find_box(r, covr, covr_end, b"data")?;
    let at = data.checked_add(8)?;
    let len = data_end.checked_sub(at)?;
    if len == 0 || len > COVER_MAX {
        return None;
    }
    let mut b = vec![0u8; len as usize];
    r.seek(SeekFrom::Start(at)).ok()?;
    r.read_exact(&mut b).ok()?;
    Some(b)
}

/// The payload range of the first box of this kind between `start` and `end`, found by seeking
/// over box headers only.
fn find_box<R: Read + Seek>(r: &mut R, start: u64, end: u64, kind: &[u8; 4]) -> Option<(u64, u64)> {
    let mut pos = start;
    for _ in 0..ELEMENTS_MAX {
        if pos >= end {
            return None;
        }
        let mut h = [0u8; 16];
        r.seek(SeekFrom::Start(pos)).ok()?;
        r.read_exact(&mut h[..8]).ok()?;
        let (size, header) = match u32::from_be_bytes([h[0], h[1], h[2], h[3]]) {
            0 => (end - pos, 8),
            1 => {
                r.read_exact(&mut h[8..]).ok()?;
                (u64::from_be_bytes(h[8..].try_into().ok()?), 16)
            }
            n => (n as u64, 8),
        };
        let next = pos.checked_add(size).filter(|e| size >= header && *e <= end)?;
        if &h[4..8] == kind {
            return Some((pos + header, next));
        }
        pos = next;
    }
    None
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    /// A Matroska element with a four byte size.
    fn el(id: u32, payload: &[u8]) -> Vec<u8> {
        let mut out: Vec<u8> = id.to_be_bytes().into_iter().skip_while(|b| *b == 0).collect();
        out.extend((0x1000_0000u32 | payload.len() as u32).to_be_bytes());
        out.extend(payload);
        out
    }

    fn file(name: &str, mime: &str, data: &[u8]) -> Vec<u8> {
        el(0x61A7, &[el(0x466E, name.as_bytes()), el(0x4660, mime.as_bytes()), el(0x465C, data)].concat())
    }

    fn mkv(parts: &[Vec<u8>]) -> Vec<u8> {
        [el(0x1A45_DFA3, &[]), el(0x1853_8067, &parts.concat())].concat()
    }

    fn cover(b: Vec<u8>) -> Option<Vec<u8>> {
        super::read(&mut Cursor::new(b))
    }

    #[test]
    fn the_upright_cover_is_taken_before_other_pictures_and_never_a_font() {
        let files = [file("a.ttf", "application/x-truetype-font", b"font"), file("small_cover.jpg", "image/jpeg", b"small"), file("Cover.JPG", "image/jpeg", b"cover"), file("x.png", "image/png", b"other")];
        assert_eq!(cover(mkv(&[el(0x1549_A966, b""), el(0x1941_A469, &files.concat())])).as_deref(), Some(&b"cover"[..]));
        assert_eq!(cover(mkv(&[el(0x1941_A469, &files[0])])), None);
        assert_eq!(cover(mkv(&[el(0x1F43_B675, b"film")])), None);
    }

    #[test]
    fn attachments_behind_the_film_are_found_through_the_list_at_its_start() {
        let cluster = el(0x1F43_B675, &[0; 300]);
        let list = |at: u32| el(0x114D_9B74, &el(0x4DBB, &[el(0x53AB, &0x1941_A469u32.to_be_bytes()), el(0x53AC, &at.to_be_bytes())].concat()));
        let at = (list(0).len() + cluster.len()) as u32;
        let b = mkv(&[list(at), cluster, el(0x1941_A469, &file("cover.png", "image/png", b"cover"))]);
        assert_eq!(cover(b).as_deref(), Some(&b"cover"[..]));
    }

    #[test]
    fn a_cut_or_lying_file_has_no_cover() {
        let whole = mkv(&[el(0x1941_A469, &file("cover.jpg", "image/jpeg", b"cover"))]);
        for n in 0..whole.len() {
            assert_eq!(cover(whole[..n].to_vec()), None, "cut at {n}");
        }
    }

    #[test]
    fn the_covr_tag_of_an_mp4_is_read_with_and_without_version_bytes() {
        let bx = |k: &[u8; 4], p: &[u8]| [&(p.len() as u32 + 8).to_be_bytes()[..], k, p].concat();
        let ilst = bx(b"ilst", &bx(b"covr", &bx(b"data", b"\0\0\0\x0d\0\0\0\0cover")));
        let hdlr = bx(b"hdlr", &[0; 25]);
        for version in [&[0u8; 4][..], &[]] {
            let meta = bx(b"meta", &[version, &hdlr, &ilst].concat());
            let b = [bx(b"ftyp", b"isom"), bx(b"moov", &bx(b"udta", &meta))].concat();
            assert_eq!(cover(b).as_deref(), Some(&b"cover"[..]));
        }
        assert_eq!(cover([bx(b"ftyp", b"isom"), bx(b"moov", b"")].concat()), None);
    }
}
