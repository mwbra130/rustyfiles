//! The framed binary stream the helper answers an `mft <letter>` request with (#1155): the names of a volume, as much as Disk usage
//! needs and no more. Pure (any `Read` / `Write`), so both ends and the tests share it.
//!
//! WHY FRAMES: the answer is millions of entries long and the reader is the app, a program that must not trust what comes out of
//! a pipe more than it has to. Everything has a length and a cap, a damaged or cut stream is an error (never a panic, never an
//! unbounded allocation), and a version byte lets a later helper change the shape without an old app misreading it.
//!
//! ```text
//! stream  = "RFMT" version(u8) frame*            (version = WIRE_VERSION)
//! frame   = tag(u8) len(u32 le) payload[len]     (len <= MAX_FRAME)
//! BEGIN   = volume letter(u8) records(u32)       first frame
//! LINKS   = count(u32) link*count                any number of these
//! link    = record(u32) parent(u32) flags(u8) [size(u64) alloc(u64) unless a folder] name_len(u16) name[name_len] (UTF-8)
//! END     = total links(u32)                     last frame; the total must match what was sent
//! ERROR   = code(u8)                             instead of everything else, or in place of the rest
//! ```
//!
//! A helper that does not know the request answers a text line (`refused`): its first bytes are not `RFMT`, which the reader names
//! ([`WireError::BadMagic`]) so the app can fall back to the walk.

use std::io::{self, Read, Write};

pub const MAGIC: [u8; 4] = *b"RFMT";
/// 2: a file's size on disk after its size (#1155).
pub const WIRE_VERSION: u8 = 2;
/// The biggest frame payload either end accepts.
pub const MAX_FRAME: usize = 1 << 20;
/// The writer sends a frame when this much is waiting.
const FRAME_TARGET: usize = 256 << 10;
/// More links than this in one stream is refused (a C: drive has some five million).
pub const MAX_LINKS: u64 = 64_000_000;
/// A name is at most 255 UTF-16 units: at most 3 bytes each in UTF-8, with room to spare.
pub const MAX_NAME_BYTES: usize = 1020;

mod tag {
    pub const BEGIN: u8 = 1;
    pub const LINKS: u8 = 2;
    pub const END: u8 = 3;
    pub const ERROR: u8 = 4;
}

/// Why the helper gave up (the code of an ERROR frame).
pub mod code {
    /// Not a fixed local NTFS volume.
    pub const NOT_NTFS: u8 = 1;
    /// The table could not be read (no rights, a damaged volume, a failure inside the reader).
    pub const READ_FAILED: u8 = 2;
    /// The app went away, or the time limit passed.
    pub const CANCELLED: u8 = 3;
    /// More entries than [`super::MAX_LINKS`].
    pub const TOO_BIG: u8 = 4;
}

/// One name of one entry. An entry with hard links appears once per name (like the walk counts it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WireLink<'a> {
    /// The entry's record number in the table.
    pub record: u32,
    /// The record number of the folder this name is in.
    pub parent: u32,
    pub dir: bool,
    /// The size of the file's data (0 for a folder).
    pub size: u64,
    /// What the file's data takes on the volume (0 for a folder).
    pub alloc: u64,
    pub name: &'a str,
}

#[derive(Debug)]
pub enum WireError {
    Io(io::Error),
    /// The first bytes are not ours: an old helper's text answer, or something else on the pipe.
    BadMagic,
    BadVersion(u8),
    /// Not what the format says (the reason, for the log).
    Malformed(&'static str),
    /// More than [`MAX_LINKS`] links.
    TooBig,
    /// The helper sent an ERROR frame: its code.
    Helper(u8),
}

impl From<io::Error> for WireError {
    fn from(e: io::Error) -> Self {
        WireError::Io(e)
    }
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WireError::Io(e) => write!(f, "pipe: {e}"),
            WireError::BadMagic => f.write_str("not a file table stream (an old helper?)"),
            WireError::BadVersion(v) => write!(f, "stream version {v}"),
            WireError::Malformed(w) => write!(f, "malformed stream: {w}"),
            WireError::TooBig => f.write_str("too many entries"),
            WireError::Helper(c) => write!(f, "the helper gave up (code {c})"),
        }
    }
}

fn frame<W: Write>(w: &mut W, tag: u8, payload: &[u8]) -> io::Result<()> {
    debug_assert!(payload.len() <= MAX_FRAME);
    let mut head = [0u8; 5];
    head[0] = tag;
    head[1..].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    w.write_all(&head)?;
    w.write_all(payload)
}

/// An answer that is only a failure: header and one ERROR frame.
pub fn write_error<W: Write>(mut w: W, code: u8) -> io::Result<()> {
    w.write_all(&MAGIC)?;
    w.write_all(&[WIRE_VERSION])?;
    frame(&mut w, tag::ERROR, &[code])
}

/// Writes a stream: [`Writer::begin`], any number of [`Writer::link`], then [`Writer::end`] (or [`Writer::abort`]).
pub struct Writer<W: Write> {
    w: W,
    buf: Vec<u8>,
    in_buf: u32,
    total: u64,
}

impl<W: Write> Writer<W> {
    pub fn new(w: W) -> Self {
        // the first four bytes hold the frame link count, filled in at flush time, so a frame
        // is written from this buffer with no second copy of the whole frame
        let mut buf = Vec::with_capacity(FRAME_TARGET + 2048);
        buf.resize(4, 0);
        Writer { w, buf, in_buf: 0, total: 0 }
    }

    pub fn begin(&mut self, volume: char, records: u32) -> io::Result<()> {
        self.w.write_all(&MAGIC)?;
        self.w.write_all(&[WIRE_VERSION])?;
        let mut p = [0u8; 5];
        p[0] = volume as u8;
        p[1..].copy_from_slice(&records.to_le_bytes());
        frame(&mut self.w, tag::BEGIN, &p)
    }

    /// Adds a link; a name longer than [`MAX_NAME_BYTES`] is left out (it cannot be a real name). `Err` when the other end is gone
    /// (the caller stops) or the stream would pass [`MAX_LINKS`].
    pub fn link(&mut self, l: &WireLink<'_>) -> io::Result<()> {
        if l.name.is_empty() || l.name.len() > MAX_NAME_BYTES {
            return Ok(());
        }
        if self.total >= MAX_LINKS {
            return Err(io::Error::other("too many entries"));
        }
        self.buf.extend_from_slice(&l.record.to_le_bytes());
        self.buf.extend_from_slice(&l.parent.to_le_bytes());
        self.buf.push(l.dir as u8);
        if !l.dir {
            self.buf.extend_from_slice(&l.size.to_le_bytes());
            self.buf.extend_from_slice(&l.alloc.to_le_bytes());
        }
        self.buf.extend_from_slice(&(l.name.len() as u16).to_le_bytes());
        self.buf.extend_from_slice(l.name.as_bytes());
        self.in_buf += 1;
        self.total += 1;
        if self.buf.len() >= FRAME_TARGET + 4 { self.flush_links() } else { Ok(()) }
    }

    fn flush_links(&mut self) -> io::Result<()> {
        if self.in_buf == 0 {
            return Ok(());
        }
        self.buf[..4].copy_from_slice(&self.in_buf.to_le_bytes());
        let result = frame(&mut self.w, tag::LINKS, &self.buf);
        self.buf.clear();
        self.buf.resize(4, 0);
        self.in_buf = 0;
        result
    }

    pub fn end(mut self) -> io::Result<()> {
        self.flush_links()?;
        frame(&mut self.w, tag::END, &(self.total as u32).to_le_bytes())
    }

    /// Ends a stream that cannot go on: what was sent stays, the reader sees the error instead of an END.
    pub fn abort(mut self, code: u8) -> io::Result<()> {
        self.flush_links()?;
        frame(&mut self.w, tag::ERROR, &[code])
    }
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

/// Reads a whole stream. `on_link` gets every link as it is read; `progress` the number of links so far, once per frame. Returns
/// the volume letter and the total. A stream that is cut, over the caps or not as described is an error; links already handed to
/// `on_link` stay handed (the caller throws its result away on `Err`).
pub fn read_stream<R: Read>(
    r: &mut R,
    mut on_link: impl FnMut(&WireLink<'_>),
    mut progress: impl FnMut(u64),
) -> Result<(char, u64), WireError> {
    let mut head = [0u8; 5];
    r.read_exact(&mut head)?;
    if head[..4] != MAGIC {
        return Err(WireError::BadMagic);
    }
    if head[4] != WIRE_VERSION {
        return Err(WireError::BadVersion(head[4]));
    }
    let mut payload = Vec::new();
    let mut volume = None;
    let mut seen = 0u64;
    loop {
        let mut fh = [0u8; 5];
        r.read_exact(&mut fh)?;
        let len = u32::from_le_bytes([fh[1], fh[2], fh[3], fh[4]]) as usize;
        if len > MAX_FRAME {
            return Err(WireError::Malformed("frame too long"));
        }
        // the buffer keeps the longest frame it has held, so a frame is read over the
        // last one with no zeroing of the whole frame first
        if payload.len() < len {
            payload.resize(len, 0);
        }
        r.read_exact(&mut payload[..len])?;
        let payload = &payload[..len];
        match (fh[0], volume) {
            (tag::ERROR, _) => return Err(WireError::Helper(payload.first().copied().unwrap_or(0))),
            (tag::BEGIN, None) => {
                if payload.len() != 5 || !payload[0].is_ascii_uppercase() {
                    return Err(WireError::Malformed("begin"));
                }
                volume = Some(payload[0] as char);
            }
            (tag::LINKS, Some(_)) => {
                let count = u32_at(&payload, 0).ok_or(WireError::Malformed("links"))? as usize;
                let mut at = 4usize;
                for _ in 0..count {
                    let record = u32_at(&payload, at).ok_or(WireError::Malformed("link"))?;
                    let parent = u32_at(&payload, at + 4).ok_or(WireError::Malformed("link"))?;
                    let flags = *payload.get(at + 8).ok_or(WireError::Malformed("link"))?;
                    at += 9;
                    let dir = match flags {
                        0 => false,
                        1 => true,
                        _ => return Err(WireError::Malformed("flags")),
                    };
                    let (size, alloc) = if dir {
                        (0, 0)
                    } else {
                        let b = payload.get(at..at + 16).ok_or(WireError::Malformed("size"))?;
                        at += 16;
                        let half = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or_default());
                        (half(0), half(8))
                    };
                    let nl = payload.get(at..at + 2).ok_or(WireError::Malformed("name"))?;
                    let nl = u16::from_le_bytes([nl[0], nl[1]]) as usize;
                    at += 2;
                    if nl == 0 || nl > MAX_NAME_BYTES {
                        return Err(WireError::Malformed("name length"));
                    }
                    let name = payload.get(at..at + nl).ok_or(WireError::Malformed("name"))?;
                    let name = std::str::from_utf8(name).map_err(|_| WireError::Malformed("name text"))?;
                    at += nl;
                    seen += 1;
                    if seen > MAX_LINKS {
                        return Err(WireError::TooBig);
                    }
                    on_link(&WireLink { record, parent, dir, size, alloc, name });
                }
                if at != payload.len() {
                    return Err(WireError::Malformed("links length"));
                }
                progress(seen);
            }
            (tag::END, Some(v)) => {
                if payload.len() != 4 || u32_at(&payload, 0) != Some(seen as u32) || seen > u32::MAX as u64 {
                    return Err(WireError::Malformed("total"));
                }
                return Ok((v, seen));
            }
            _ => return Err(WireError::Malformed("frame order")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(record: u32, parent: u32, dir: bool, size: u64, name: &str) -> WireLink<'_> {
        WireLink { record, parent, dir, size, alloc: size.next_multiple_of(4096), name }
    }

    fn encode(links: &[WireLink<'_>]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut w = Writer::new(&mut out);
        w.begin('D', 77).unwrap();
        for k in links {
            w.link(k).unwrap();
        }
        w.end().unwrap();
        out
    }

    fn decode(b: &[u8]) -> Result<(Vec<(u32, u32, bool, u64, String)>, char, u64), WireError> {
        let mut got = Vec::new();
        let (v, n) = read_stream(&mut &b[..], |k| {
            assert_eq!(k.alloc, if k.dir { 0 } else { k.size.next_multiple_of(4096) }, "the size on disk comes through beside the size");
            got.push((k.record, k.parent, k.dir, k.size, k.name.to_string()))
        }, |_| {})?;
        Ok((got, v, n))
    }

    #[test]
    fn links_survive_a_round_trip() {
        let all = [l(30, 5, true, 0, "Photos"), l(31, 30, false, 4_000_000_000_000, "big.raw"), l(32, 30, false, 0, "ünï 文件.txt")];
        let (got, v, n) = decode(&encode(&all)).unwrap();
        assert_eq!((v, n), ('D', 3));
        assert_eq!(got[0], (30, 5, true, 0, "Photos".to_string()));
        assert_eq!(got[1], (31, 30, false, 4_000_000_000_000, "big.raw".to_string()));
        assert_eq!(got[2].4, "ünï 文件.txt");
    }

    #[test]
    fn a_big_stream_comes_in_several_frames_and_reports_progress() {
        let names: Vec<String> = (0..20_000).map(|i| format!("file-number-{i:08}.dat")).collect();
        let links: Vec<WireLink> = names.iter().enumerate().map(|(i, n)| l(100 + i as u32, 5, false, i as u64, n)).collect();
        let bytes = encode(&links);
        assert!(bytes.len() > 2 * FRAME_TARGET);
        let mut steps = Vec::new();
        let mut count = 0u64;
        let (_, n) = read_stream(&mut &bytes[..], |_| count += 1, |p| steps.push(p)).unwrap();
        assert_eq!((n, count), (20_000, 20_000));
        assert!(steps.len() >= 3 && steps.windows(2).all(|w| w[0] < w[1]) && *steps.last().unwrap() == 20_000);
    }

    #[test]
    fn an_empty_volume_is_a_stream() {
        let (got, _, n) = decode(&encode(&[])).unwrap();
        assert!(got.is_empty() && n == 0);
    }

    #[test]
    fn an_old_helpers_text_answer_is_named() {
        assert!(matches!(decode(b"refused\n"), Err(WireError::BadMagic)));
        assert!(matches!(decode(b"1 elevated\n"), Err(WireError::BadMagic)));
        assert!(matches!(decode(b""), Err(WireError::Io(_))));
    }

    #[test]
    fn a_newer_version_is_not_guessed_at() {
        let mut b = encode(&[l(30, 5, true, 0, "a")]);
        b[4] = WIRE_VERSION + 1;
        assert!(matches!(decode(&b), Err(WireError::BadVersion(v)) if v == WIRE_VERSION + 1));
    }

    #[test]
    fn the_helpers_error_comes_through_with_its_code() {
        let mut out = Vec::new();
        write_error(&mut out, code::NOT_NTFS).unwrap();
        assert!(matches!(decode(&out), Err(WireError::Helper(c)) if c == code::NOT_NTFS));
        // an error in the middle, after links
        let mut out = Vec::new();
        let mut w = Writer::new(&mut out);
        w.begin('D', 1).unwrap();
        w.link(&l(30, 5, false, 1, "x")).unwrap();
        w.abort(code::CANCELLED).unwrap();
        assert!(matches!(decode(&out), Err(WireError::Helper(c)) if c == code::CANCELLED));
    }

    #[test]
    fn a_cut_stream_is_an_error_at_every_length() {
        let b = encode(&[l(30, 5, true, 0, "dir"), l(31, 30, false, 9, "file")]);
        for cut in 0..b.len() {
            assert!(decode(&b[..cut]).is_err(), "cut at {cut}");
        }
        assert!(decode(&b).is_ok());
    }

    #[test]
    fn a_total_that_does_not_match_is_refused() {
        let mut b = encode(&[l(30, 5, false, 1, "a"), l(31, 5, false, 1, "b")]);
        let n = b.len();
        b[n - 4] = 3;
        assert!(matches!(decode(&b), Err(WireError::Malformed("total"))));
    }

    #[test]
    fn a_frame_over_the_cap_is_refused_before_it_is_read() {
        let mut b = Vec::new();
        b.extend_from_slice(&MAGIC);
        b.push(WIRE_VERSION);
        b.push(tag::BEGIN);
        b.extend_from_slice(&((MAX_FRAME + 1) as u32).to_le_bytes());
        assert!(matches!(decode(&b), Err(WireError::Malformed("frame too long"))));
    }

    #[test]
    fn frames_out_of_order_are_refused() {
        // links before begin
        let mut b = Vec::new();
        b.extend_from_slice(&MAGIC);
        b.push(WIRE_VERSION);
        frame(&mut b, tag::LINKS, &0u32.to_le_bytes()).unwrap();
        assert!(matches!(decode(&b), Err(WireError::Malformed("frame order"))));
        // a second begin
        let mut b = Vec::new();
        b.extend_from_slice(&MAGIC);
        b.push(WIRE_VERSION);
        frame(&mut b, tag::BEGIN, &[b'C', 0, 0, 0, 0]).unwrap();
        frame(&mut b, tag::BEGIN, &[b'C', 0, 0, 0, 0]).unwrap();
        assert!(matches!(decode(&b), Err(WireError::Malformed("frame order"))));
    }

    #[test]
    fn bad_links_are_refused() {
        let begin = |b: &mut Vec<u8>| {
            b.extend_from_slice(&MAGIC);
            b.push(WIRE_VERSION);
            frame(b, tag::BEGIN, &[b'C', 0, 0, 0, 0]).unwrap();
        };
        let one = |flags: u8, name: &[u8], name_len: u16| {
            let mut p = 1u32.to_le_bytes().to_vec();
            p.extend_from_slice(&30u32.to_le_bytes());
            p.extend_from_slice(&5u32.to_le_bytes());
            p.push(flags);
            if flags == 0 {
                // the size and the size on disk
                p.extend_from_slice(&[0u8; 16]);
            }
            p.extend_from_slice(&name_len.to_le_bytes());
            p.extend_from_slice(name);
            p
        };
        for (what, p) in [
            ("flags", one(7, b"a", 1)),
            ("name length", one(0, b"", 0)),
            ("name length", one(0, &[b'a'; 1021], 1021)),
            ("name", one(0, b"abc", 9)),
            ("name text", one(0, &[0xFF, 0xFE], 2)),
            ("links length", {
                let mut p = one(0, b"a", 1);
                p.push(0);
                p
            }),
        ] {
            let mut b = Vec::new();
            begin(&mut b);
            frame(&mut b, tag::LINKS, &p).unwrap();
            let e = decode(&b).unwrap_err();
            assert!(matches!(e, WireError::Malformed(w) if w == what), "{what}: {e}");
        }
    }

    #[test]
    fn the_writer_leaves_out_names_that_cannot_be_real() {
        let long = "x".repeat(MAX_NAME_BYTES + 1);
        let (got, _, n) = decode(&encode(&[l(30, 5, false, 1, ""), l(31, 5, false, 1, &long), l(32, 5, false, 1, "ok")])).unwrap();
        assert_eq!((got.len(), n), (1, 1));
    }

    #[test]
    fn random_bytes_never_panic_or_allocate_wildly() {
        let mut x = 0x2545_F491_4F6C_DD1Du64;
        for round in 0..2000 {
            let mut b = if round % 2 == 0 { MAGIC.to_vec() } else { Vec::new() };
            if round % 2 == 0 {
                b.push(WIRE_VERSION);
            }
            for _ in 0..(round % 90) {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                b.push(x as u8);
            }
            let _ = decode(&b);
        }
    }
}
