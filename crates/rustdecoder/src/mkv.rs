//! Matroska and WebM.
//!
//! [`read`] walks the EBML structure of the Segment and returns the same [`Movie`] the MP4 reader
//! gives: tracks with a flat sample table (file offset and size of every frame, decode and
//! presentation time, sync flag), so the decoders and the player work on either container.
//!
//! The file is indexed, never loaded: only element headers and the few bytes in front of each
//! block (track number, time, flags, lace sizes) are read, one buffered window at a time, and
//! the payloads stay on disk. A multi-gigabyte file costs one `Sample` (32 bytes) per frame.
//! Because every cluster is indexed the `Cues` are not needed for seeking (the sample table has
//! every sync sample); they are skipped.
//!
//! Handled: unknown-size Segment and Clusters (live WebM), SimpleBlock and BlockGroup (a block
//! group is a sync sample when it has no `ReferenceBlock`), Xiph, EBML and fixed-size lacing
//! (every laced frame is its own sample), `DefaultDuration`, `CodecDelay`, the `Colour` element,
//! the turn a `Projection` gives a flat picture.
//! Tracks with `ContentEncodings` (header stripping, compression, encryption) are listed but
//! have no samples: their frames cannot be given as offset plus size.
//!
//! Times: a track's timescale is the ticks per second of `TimestampScale` (1000 for the usual
//! 1 ms), so `pts` is the container's own integer, as ffprobe prints it. Video `dts` are the
//! presentation times put in decoding order (Matroska stores no decode time), audio `dts` is
//! `pts`. Frames inside a lace are timed by `DefaultDuration`, else by `BlockDuration / n`, else
//! share the block's time.

use std::io::{Read, Seek, SeekFrom};

use crate::mp4::{Codec, Colour, Kind, Movie, Sample, Track};
use crate::{Error, Result};

const SAMPLES_MAX: usize = 50_000_000;
/// Element payloads parsed in memory (Info, Tracks) are refused above this.
const META_MAX: u64 = 64 << 20;

pub(crate) mod id {
    pub const EBML: u32 = 0x1A45_DFA3;
    pub const SEGMENT: u32 = 0x1853_8067;
    pub const INFO: u32 = 0x1549_A966;
    pub const TRACKS: u32 = 0x1654_AE6B;
    pub const CLUSTER: u32 = 0x1F43_B675;
    pub const SEEK_HEAD: u32 = 0x114D_9B74;
    pub const SEEK: u32 = 0x4DBB;
    pub const SEEK_ID: u32 = 0x53AB;
    pub const SEEK_POSITION: u32 = 0x53AC;
    pub const CUES: u32 = 0x1C53_BB6B;
    pub const ATTACHMENTS: u32 = 0x1941_A469;
    pub const ATTACHED_FILE: u32 = 0x61A7;
    pub const FILE_NAME: u32 = 0x466E;
    pub const FILE_MIME_TYPE: u32 = 0x4660;
    pub const FILE_DATA: u32 = 0x465C;
    pub const CUE_POINT: u32 = 0xBB;
    pub const CUE_TIME: u32 = 0xB3;
    pub const CUE_TRACK_POSITIONS: u32 = 0xB7;
    pub const CUE_TRACK: u32 = 0xF7;
    pub const CUE_CLUSTER_POSITION: u32 = 0xF1;
    pub const TIMESTAMP_SCALE: u32 = 0x2A_D7B1;
    pub const DURATION: u32 = 0x4489;
    pub const TRACK_ENTRY: u32 = 0xAE;
    pub const TRACK_NUMBER: u32 = 0xD7;
    pub const TRACK_TYPE: u32 = 0x83;
    pub const FLAG_DEFAULT: u32 = 0x88;
    pub const FLAG_ENABLED: u32 = 0xB9;
    pub const DEFAULT_DURATION: u32 = 0x23_E383;
    pub const CODEC_ID: u32 = 0x86;
    pub const NAME: u32 = 0x536E;
    pub const LANGUAGE: u32 = 0x22_B59C;
    pub const LANGUAGE_IETF: u32 = 0x22_B59D;
    pub const CODEC_PRIVATE: u32 = 0x63A2;
    pub const CODEC_DELAY: u32 = 0x56AA;
    pub const CONTENT_ENCODINGS: u32 = 0x6D80;
    pub const CONTENT_ENCODING: u32 = 0x6240;
    pub const CONTENT_ENCODING_SCOPE: u32 = 0x5032;
    pub const CONTENT_ENCODING_TYPE: u32 = 0x5033;
    pub const CONTENT_COMPRESSION: u32 = 0x5034;
    pub const CONTENT_COMP_ALGO: u32 = 0x4254;
    pub const CONTENT_COMP_SETTINGS: u32 = 0x4255;
    pub const VIDEO: u32 = 0xE0;
    pub const PIXEL_WIDTH: u32 = 0xB0;
    pub const PIXEL_HEIGHT: u32 = 0xBA;
    pub const DISPLAY_WIDTH: u32 = 0x54B0;
    pub const DISPLAY_HEIGHT: u32 = 0x54BA;
    pub const COLOUR: u32 = 0x55B0;
    pub const MATRIX: u32 = 0x55B1;
    pub const BITS_PER_CHANNEL: u32 = 0x55B2;
    pub const RANGE: u32 = 0x55B9;
    pub const TRANSFER: u32 = 0x55BA;
    pub const PRIMARIES: u32 = 0x55BB;
    pub const PROJECTION: u32 = 0x7670;
    pub const PROJECTION_TYPE: u32 = 0x7671;
    pub const PROJECTION_YAW: u32 = 0x7673;
    pub const PROJECTION_PITCH: u32 = 0x7674;
    pub const PROJECTION_ROLL: u32 = 0x7675;
    pub const AUDIO: u32 = 0xE1;
    pub const SAMPLING_FREQUENCY: u32 = 0xB5;
    pub const OUTPUT_SAMPLING_FREQUENCY: u32 = 0x78B5;
    pub const CHANNELS: u32 = 0x9F;
    pub const BIT_DEPTH: u32 = 0x6264;
    pub const CLUSTER_TIMESTAMP: u32 = 0xE7;
    pub const SIMPLE_BLOCK: u32 = 0xA3;
    pub const BLOCK_GROUP: u32 = 0xA0;
    pub const BLOCK: u32 = 0xA1;
    pub const BLOCK_DURATION: u32 = 0x9B;
    pub const REFERENCE_BLOCK: u32 = 0xFB;
    pub const DISCARD_PADDING: u32 = 0x75A2;
    /// Elements that may sit inside a Cluster; anything else ends an unknown-size one.
    pub fn in_cluster(id: u32) -> bool {
        matches!(id, CLUSTER_TIMESTAMP | 0xA7 | 0xAB | SIMPLE_BLOCK | BLOCK_GROUP | 0xAF | 0x5854 | 0xEC | 0xBF)
    }
}

/// True when `head` (the first bytes of a file) starts an EBML document.
pub fn is_ebml(head: &[u8]) -> bool {
    head.len() >= 4 && head[..4] == id::EBML.to_be_bytes()
}

// ------------------------------------------------------------------ buffered window

pub(crate) struct Src<R> {
    pub(crate) r: R,
    pub(crate) len: u64,
    pub(crate) buf: Vec<u8>,
    pub(crate) base: u64,
}

impl<R: Read + Seek> Src<R> {
    /// `n` bytes at `pos` (fewer at the end of the file).
    pub(crate) fn get(&mut self, pos: u64, n: usize) -> Result<&[u8]> {
        if pos >= self.len {
            return Ok(&[]);
        }
        let n = n.min((self.len - pos) as usize);
        let inside = pos >= self.base && pos + n as u64 <= self.base + self.buf.len() as u64;
        if !inside {
            let want = n.max(32 * 1024).min((self.len - pos) as usize);
            self.buf.clear();
            self.r.seek(SeekFrom::Start(pos))?;
            self.r.by_ref().take(want as u64).read_to_end(&mut self.buf)?;
            if self.buf.len() != want { return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into()); }
            self.base = pos;
        }
        let o = (pos - self.base) as usize;
        Ok(&self.buf[o..o + n])
    }
}

/// An element header: id, payload size (`None` = unknown), header length.
pub(crate) fn header(b: &[u8]) -> Option<(u32, Option<u64>, usize)> {
    let first = *b.first()?;
    let il = first.leading_zeros() as usize + 1;
    if il > 4 || b.len() < il {
        return None;
    }
    let mut idv = 0u32;
    for &x in &b[..il] {
        idv = idv << 8 | x as u32;
    }
    let (size, sl) = vint(&b[il..])?;
    Some((idv, size, il + sl))
}

/// A size-style variable length integer: (value, `None` when all value bits are 1, length).
fn vint(b: &[u8]) -> Option<(Option<u64>, usize)> {
    let first = *b.first()?;
    if first == 0 {
        return None;
    }
    let l = first.leading_zeros() as usize + 1;
    if b.len() < l {
        return None;
    }
    let mut v = (first as u64) & ((1u64 << (8 - l)) - 1);
    let mut ones = v == (1u64 << (8 - l)) - 1;
    for &x in &b[1..l] {
        v = v << 8 | x as u64;
        ones &= x == 0xff;
    }
    Some((if ones { None } else { Some(v) }, l))
}

fn uint(b: &[u8]) -> u64 {
    b.iter().take(8).fold(0u64, |a, &x| a << 8 | x as u64)
}

/// A UTF-8 string element (trailing NULs are padding).
pub(crate) fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).trim_end_matches('\0').trim().to_string()
}

fn float(b: &[u8]) -> f64 {
    match b.len() {
        4 => f32::from_be_bytes(b.try_into().unwrap()) as f64,
        8 => f64::from_be_bytes(b.try_into().unwrap()),
        _ => 0.0,
    }
}

/// The children of a payload that is held in memory: (id, payload).
fn children(mut b: &[u8]) -> Vec<(u32, &[u8])> {
    let mut out = Vec::new();
    while let Some((i, size, hl)) = header(b) {
        let size = size.map_or(b.len() - hl, |s| s.min((b.len() - hl) as u64) as usize);
        out.push((i, &b[hl..hl + size]));
        b = &b[hl + size..];
    }
    out
}

// ------------------------------------------------------------------ tracks

#[derive(Default)]
struct RawTrack {
    number: u64,
    kind: u64,
    enabled: bool,
    default: bool,
    default_duration_ns: u64,
    language: String,
    language_ietf: String,
    name: String,
    codec_id: String,
    private: Vec<u8>,
    codec_delay_ns: u64,
    encoded: bool,
    /// The bytes every frame starts with and the file leaves out.
    stripped: Vec<u8>,
    width: u32,
    height: u32,
    display_width: u32,
    display_height: u32,
    colour: Option<Colour>,
    rotation: u16,
    rate: f64,
    channels: u16,
    bits: u16,
}

/// Pixel aspect ratio from `DisplayWidth` : `DisplayHeight` against the coded size.
fn pixel_aspect(t: &RawTrack) -> Option<(u32, u32)> {
    if [t.width, t.height, t.display_width, t.display_height].contains(&0) {
        return None;
    }
    let (n, d) = (t.display_width as u64 * t.height as u64, t.display_height as u64 * t.width as u64);
    fn gcd(a: u64, b: u64) -> u64 {
        if b == 0 { a } else { gcd(b, a % b) }
    }
    let g = gcd(n, d).max(1);
    u32::try_from(n / g).ok().zip(u32::try_from(d / g).ok())
}

/// The bytes taken off the start of every frame, when that is all that was done to them: MKVToolNix did it by default for some years.
/// `None` for frames that are packed (zlib and the like) or encrypted.
fn stripped_header(encodings: &[u8]) -> Option<Vec<u8>> {
    let all = children(encodings);
    let [(id::CONTENT_ENCODING, one)] = all.as_slice() else { return None };
    let (mut scope, mut kind, mut algo, mut start) = (1, 0, 0, Vec::new());
    for (i, v) in children(one) {
        match i {
            id::CONTENT_ENCODING_SCOPE => scope = uint(v),
            id::CONTENT_ENCODING_TYPE => kind = uint(v),
            id::CONTENT_COMPRESSION => {
                for (i, v) in children(v) {
                    match i {
                        id::CONTENT_COMP_ALGO => algo = uint(v),
                        id::CONTENT_COMP_SETTINGS => start = v.to_vec(),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    // (scope 1: the frames, and only they; algorithm 3: header stripping, which takes a few bytes)
    (scope == 1 && kind == 0 && algo == 3 && start.len() <= 1024).then_some(start)
}

/// Clockwise degrees (0, 90, 180, 270) from the `Projection` element, which is how a phone's upright video is kept in Matroska
/// (#8672). A panorama (another type, or one that looks to the side) has none.
fn rotation(projection: &[u8]) -> u16 {
    let (mut flat, mut roll) = (true, 0.0);
    for (i, v) in children(projection) {
        match i {
            id::PROJECTION_TYPE => flat &= uint(v) == 0,
            id::PROJECTION_YAW | id::PROJECTION_PITCH => flat &= float(v) == 0.0,
            // (counted the other way round, counter-clockwise)
            id::PROJECTION_ROLL => roll = -float(v),
            _ => {}
        }
    }
    if flat { ((roll / 90.0).round() as i32).rem_euclid(4) as u16 * 90 } else { 0 }
}

fn parse_tracks(b: &[u8]) -> Vec<RawTrack> {
    let mut out = Vec::new();
    for (i, e) in children(b) {
        if i != id::TRACK_ENTRY {
            continue;
        }
        let mut t = RawTrack { enabled: true, default: true, channels: 1, rate: 8000.0, ..Default::default() };
        let mut output_rate = None;
        for (i, v) in children(e) {
            match i {
                id::TRACK_NUMBER => t.number = uint(v),
                id::TRACK_TYPE => t.kind = uint(v),
                id::FLAG_ENABLED => t.enabled = uint(v) != 0,
                id::FLAG_DEFAULT => t.default = uint(v) != 0,
                id::DEFAULT_DURATION => t.default_duration_ns = uint(v),
                id::LANGUAGE => t.language = text(v),
                id::LANGUAGE_IETF => t.language_ietf = text(v),
                id::NAME => t.name = text(v),
                id::CODEC_ID => t.codec_id = String::from_utf8_lossy(v).trim_end_matches('\0').to_string(),
                id::CODEC_PRIVATE => t.private = v.to_vec(),
                id::CODEC_DELAY => t.codec_delay_ns = uint(v),
                id::CONTENT_ENCODINGS => match stripped_header(v) {
                    Some(start) => t.stripped = start,
                    None => t.encoded = true,
                },
                id::VIDEO => {
                    for (i, v) in children(v) {
                        match i {
                            id::PIXEL_WIDTH => t.width = uint(v) as u32,
                            id::PIXEL_HEIGHT => t.height = uint(v) as u32,
                            id::DISPLAY_WIDTH => t.display_width = uint(v) as u32,
                            id::DISPLAY_HEIGHT => t.display_height = uint(v) as u32,
                            id::COLOUR => {
                                let mut c = Colour::default();
                                for (i, v) in children(v) {
                                    match i {
                                        id::MATRIX => c.matrix = uint(v) as u8,
                                        id::TRANSFER => c.transfer = uint(v) as u8,
                                        id::PRIMARIES => c.primaries = uint(v) as u8,
                                        id::BITS_PER_CHANNEL => c.bits_per_channel = uint(v) as u8,
                                        id::RANGE => c.full_range = match uint(v) {
                                            1 => Some(false),
                                            2 => Some(true),
                                            _ => None,
                                        },
                                        _ => {}
                                    }
                                }
                                t.colour = Some(c);
                            }
                            id::PROJECTION => t.rotation = rotation(v),
                            _ => {}
                        }
                    }
                }
                id::AUDIO => {
                    for (i, v) in children(v) {
                        match i {
                            id::SAMPLING_FREQUENCY => t.rate = float(v),
                            id::OUTPUT_SAMPLING_FREQUENCY => output_rate = Some(float(v)),
                            id::CHANNELS => t.channels = uint(v) as u16,
                            id::BIT_DEPTH => t.bits = uint(v) as u16,
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        // Opus is always decoded at 48 kHz; SBR AAC states the output rate separately
        if let Some(r) = output_rate.filter(|r| *r > 0.0) {
            t.rate = r;
        }
        if t.number != 0 {
            out.push(t);
        }
    }
    out
}

/// The sound of telephones and security cameras: a byte a sample on the A-law or µ-law curve. Matroska has no name of its own for it
/// and keeps the format header of a WAV file in the private data, which begins with the format's number and has the bits at 14 (#8671).
fn on_a_curve(t: &RawTrack) -> Option<[u8; 4]> {
    if t.codec_id != "A_MS/ACM" || t.private.get(14..16) != Some(&[8, 0]) {
        return None;
    }
    match t.private.first_chunk::<2>()? {
        [6, 0] => Some(crate::mp4::A_LAW),
        [7, 0] => Some(crate::mp4::MU_LAW),
        _ => None,
    }
}

fn codec_of(t: &RawTrack) -> Codec {
    let cfg = t.private.clone();
    let c = t.codec_id.as_str();
    match c {
        "V_MPEG4/ISO/AVC" => Codec::H264 { config: cfg },
        "V_MPEGH/ISO/HEVC" => Codec::Hevc { config: cfg },
        "V_VP9" => Codec::Vp9 { config: cfg },
        "V_AV1" => Codec::Av1 { config: cfg },
        "A_OPUS" => Codec::Opus { config: cfg },
        "A_VORBIS" => Codec::Vorbis { config: cfg },
        "A_FLAC" => Codec::Flac { config: cfg },
        "A_MPEG/L3" => Codec::Mp3,
        "A_AC3" => Codec::Ac3 { config: cfg },
        "A_EAC3" => Codec::Eac3 { config: cfg },
        "A_PCM/INT/LIT" => Codec::Pcm { bits: t.bits, float: false, big_endian: false },
        "A_PCM/INT/BIG" => Codec::Pcm { bits: t.bits, float: false, big_endian: true },
        "A_PCM/FLOAT/IEEE" => Codec::Pcm { bits: t.bits, float: true, big_endian: false },
        _ if c.starts_with("A_AAC") => Codec::Aac { config: cfg },
        _ if on_a_curve(t).is_some() => Codec::Pcm { bits: 8, float: false, big_endian: false },
        _ => Codec::Other,
    }
}

fn fourcc_of(c: &str) -> [u8; 4] {
    match c {
        "V_MPEG4/ISO/AVC" => *b"avc1",
        "V_MPEGH/ISO/HEVC" => *b"hvc1",
        "V_VP9" => *b"vp09",
        "V_AV1" => *b"av01",
        "V_MPEG2" => *b"mpg2",
        "V_MPEG1" => *b"mpg1",
        "A_OPUS" => *b"Opus",
        "A_VORBIS" => *b"vorb",
        "A_FLAC" => *b"fLaC",
        "A_MPEG/L3" => *b".mp3",
        "A_MPEG/L2" => *b"mp2 ",
        "A_AC3" => *b"ac-3",
        "A_EAC3" => *b"ec-3",
        _ if c.starts_with("A_AAC") => *b"mp4a",
        _ if c.starts_with("A_PCM") => *b"lpcm",
        _ => *b"    ",
    }
}

// ------------------------------------------------------------------ blocks

/// A frame found in a cluster, before the track table is known.
struct Raw {
    track: u64,
    /// Time of the block (cluster time + relative time), in scale units.
    ts: i64,
    offset: u64,
    size: u32,
    key: bool,
    /// Position inside the lace and the lace's frame count.
    lace: (u32, u32),
    /// `BlockDuration` of the whole block, scale units.
    duration: Option<i64>,
    /// `DiscardPadding` (nanoseconds cut from the end of the block's sound).
    discard: Option<i64>,
}

/// Where the frames of one (Simple)Block are. Appends to `out`; `false` when it is unusable.
fn block<R: Read + Seek>(s: &mut Src<R>, pos: u64, size: u64, cluster_ts: i64, simple_key: Option<bool>, out: &mut Vec<Raw>) -> Result<bool> {
    let head = s.get(pos, 4 + 3)?;
    let Some((Some(track), tl)) = vint(head) else { return Ok(false) };
    if head.len() < tl + 3 || size < (tl + 3) as u64 {
        return Ok(false);
    }
    let rel = i16::from_be_bytes([head[tl], head[tl + 1]]) as i64;
    let flags = head[tl + 2];
    let key = simple_key.map(|_| flags & 0x80 != 0);
    let lacing = (flags >> 1) & 3;
    let mut at = pos + (tl + 3) as u64;
    let mut left = size - (tl + 3) as u64;
    let ts = cluster_ts + rel;
    let mk = |offset: u64, size: u32, i: u32, n: u32| Raw { track, ts, offset, size, key: key.unwrap_or(true), lace: (i, n), duration: None, discard: None };
    if lacing == 0 {
        if left > u32::MAX as u64 {
            return Ok(false);
        }
        out.push(mk(at, left as u32, 0, 1));
        return Ok(true);
    }
    let h = s.get(at, left.min(1 << 20) as usize)?.to_vec();
    let Some(&cnt) = h.first() else { return Ok(false) };
    let n = cnt as usize + 1;
    let mut p = 1usize;
    let mut sizes: Vec<u64> = Vec::with_capacity(n);
    match lacing {
        1 => {
            for _ in 0..n - 1 {
                let mut v = 0u64;
                loop {
                    let Some(&b) = h.get(p) else { return Ok(false) };
                    p += 1;
                    v += b as u64;
                    if b != 255 {
                        break;
                    }
                }
                sizes.push(v);
            }
        }
        3 if n > 1 => {
            let Some((Some(first), l)) = vint(&h[p.min(h.len())..]) else { return Ok(false) };
            p += l;
            sizes.push(first);
            let mut prev = first as i64;
            for _ in 1..n - 1 {
                let Some((Some(raw), l)) = vint(&h[p.min(h.len())..]) else { return Ok(false) };
                p += l;
                let bias = (1i64 << (7 * l - 1)) - 1;
                prev += raw as i64 - bias;
                if prev < 0 {
                    return Ok(false);
                }
                sizes.push(prev as u64);
            }
        }
        3 => {}
        _ => {
            let each = (left - 1) / n as u64;
            sizes.extend(std::iter::repeat_n(each, n - 1));
        }
    }
    at += p as u64;
    left = left.saturating_sub(p as u64);
    let used: u64 = sizes.iter().sum();
    if used > left {
        return Ok(false);
    }
    sizes.push(left - used);
    for (i, &sz) in sizes.iter().enumerate() {
        if sz > u32::MAX as u64 {
            return Ok(false);
        }
        out.push(mk(at, sz as u32, i as u32, n as u32));
        at += sz;
    }
    Ok(true)
}

/// Walks one cluster whose payload starts at `pos`; returns where the cluster ends.
fn cluster<R: Read + Seek>(s: &mut Src<R>, pos: u64, size: Option<u64>, out: &mut Vec<Raw>) -> Result<u64> {
    let end = size.map_or(s.len, |z| (pos + z).min(s.len));
    let mut p = pos;
    let mut ts = 0i64;
    while p < end {
        let Some((i, sz, hl)) = header(s.get(p, 12)?) else { return Ok(end) };
        if size.is_none() && !id::in_cluster(i) {
            return Ok(p);
        }
        let dp = p + hl as u64;
        let Some(z) = sz else { return Ok(end) };
        let next = dp.saturating_add(z);
        if next > s.len {
            // a cut file: the last element is incomplete
            return Ok(s.len);
        }
        match i {
            id::CLUSTER_TIMESTAMP => ts = uint(s.get(dp, z.min(8) as usize)?) as i64,
            id::SIMPLE_BLOCK => {
                block(s, dp, z, ts, Some(true), out)?;
            }
            id::BLOCK_GROUP => {
                let first = out.len();
                let (mut has_ref, mut duration, mut discard) = (false, None, None);
                let mut q = dp;
                let gend = next.min(end);
                while q < gend {
                    let Some((gi, gz, gh)) = header(s.get(q, 12)?) else { break };
                    let Some(gz) = gz else { break };
                    let gdp = q + gh as u64;
                    match gi {
                        id::BLOCK => {
                            block(s, gdp, gz, ts, None, out)?;
                        }
                        id::BLOCK_DURATION => duration = Some(uint(s.get(gdp, gz.min(8) as usize)?) as i64),
                        id::REFERENCE_BLOCK => has_ref = true,
                        id::DISCARD_PADDING => {
                            // signed, big endian, 1 to 8 bytes
                            let b = s.get(gdp, gz.min(8) as usize)?;
                            let mut v = if b.first().is_some_and(|x| x & 0x80 != 0) { -1i64 } else { 0 };
                            for x in b {
                                v = (v << 8) | *x as i64;
                            }
                            discard = Some(v);
                        }
                        _ => {}
                    }
                    q = gdp.saturating_add(gz);
                }
                for r in &mut out[first..] {
                    r.key = !has_ref;
                    r.duration = duration;
                    r.discard = discard;
                }
            }
            _ => {}
        }
        if next > end {
            return Ok(end);
        }
        p = next;
    }
    Ok(end)
}

// ------------------------------------------------------------------ the file

thread_local! {
    static HEAD_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Where the clusters read under `HEAD_ONLY` begin (0 the start of the file, 1 its end).
    static PLACE: std::cell::Cell<f64> = const { std::cell::Cell::new(0.0) };
}

/// How many clusters the head-only reading takes (a cluster holds seconds of video: enough for the first picture to come out).
const HEAD_CLUSTERS: usize = 2;

/// Runs `f` with [`read`] stopping after the first clusters on this thread: the sample tables are then only the start of the file.
/// WHY (issue 2116): walking every cluster of a 2 GB film's file took over 5 s on a drive, twice per video (the container and the
/// codec's own open), and a thumbnail needs the first picture only. Never for playback or anything that needs the whole table.
pub fn with_head_only<T>(f: impl FnOnce() -> T) -> T {
    let before = HEAD_ONLY.with(|h| h.replace(true));
    let r = f();
    HEAD_ONLY.with(|h| h.set(before));
    r
}

/// [`with_head_only`] for a picture from further in: the few clusters read are the ones at `place` (0 to 1 of the duration), found
/// through the file's own index (Cues) without walking the clusters before them. A file without such an index gives its start.
pub fn with_part_at<T>(place: f64, f: impl FnOnce() -> T) -> T {
    let before = PLACE.with(|p| p.replace(place));
    let r = with_head_only(f);
    PLACE.with(|p| p.set(before));
    r
}

/// Where the top level element `wanted` is, from a SeekHead's payload (positions count from the Segment's payload, `seg`).
pub(crate) fn listed_position(seek_head: &[u8], wanted: u32, seg: u64) -> Option<u64> {
    children(seek_head).into_iter().filter(|(i, _)| *i == id::SEEK).find_map(|(_, seek)| {
        let c = children(seek);
        let of = |want| c.iter().find(|(i, _)| *i == want).map(|(_, v)| uint(v));
        (of(id::SEEK_ID)? == wanted as u64).then_some(())?;
        seg.checked_add(of(id::SEEK_POSITION)?)
    })
}

/// The position of the cluster shown at `wanted` (in the file's ticks): the last index entry of `track` before it.
fn cue_cluster(cues: &[u8], track: u64, wanted: f64, seg: u64) -> Option<u64> {
    let mut best: Option<(u64, u64)> = None;
    for (_, point) in children(cues).into_iter().filter(|(i, _)| *i == id::CUE_POINT) {
        let c = children(point);
        let Some(time) = c.iter().find(|(i, _)| *i == id::CUE_TIME).map(|(_, v)| uint(v)) else { continue };
        if time as f64 > wanted || best.is_some_and(|(t, _)| t > time) {
            continue;
        }
        for (_, at) in c.iter().filter(|(i, _)| *i == id::CUE_TRACK_POSITIONS) {
            let at = children(at);
            let of = |want| at.iter().find(|(i, _)| *i == want).map(|(_, v)| uint(v));
            if of(id::CUE_TRACK) == Some(track) {
                best = of(id::CUE_CLUSTER_POSITION).and_then(|p| seg.checked_add(p)).map(|p| (time, p)).or(best);
            }
        }
    }
    best.map(|(_, p)| p)
}

/// The payload of the Cues element at `pos`.
fn cues_at<R: Read + Seek>(s: &mut Src<R>, pos: u64) -> Result<Option<Vec<u8>>> {
    let Some((id::CUES, Some(z), hl)) = header(s.get(pos, 12)?) else { return Ok(None) };
    if z > META_MAX {
        return Ok(None);
    }
    Ok(Some(s.get(pos + hl as u64, z as usize)?.to_vec()))
}

/// Reads the structure of a Matroska / WebM file.
pub fn read<R: Read + Seek>(r: &mut R) -> Result<Movie> {
    let len = r.seek(SeekFrom::End(0))?;
    let mut s = Src { r, len, buf: Vec::new(), base: 0 };
    let Some((i, ebml_size, hl)) = header(s.get(0, 12)?) else { return Err(Error::Invalid("not a Matroska file")) };
    if i != id::EBML {
        return Err(Error::Invalid("not a Matroska file"));
    }
    let mut pos = hl as u64 + ebml_size.ok_or(Error::Invalid("EBML header of unknown size"))?;
    // the Segment
    let seg_end;
    loop {
        let Some((i, sz, hl)) = header(s.get(pos, 12)?) else { return Err(Error::Invalid("no Segment")) };
        pos += hl as u64;
        if i == id::SEGMENT {
            seg_end = sz.map_or(len, |z| (pos + z).min(len));
            break;
        }
        pos = pos.saturating_add(sz.ok_or(Error::Invalid("no Segment"))?);
        if pos >= len {
            return Err(Error::Invalid("no Segment"));
        }
    }

    let mut scale = 1_000_000u64;
    let mut duration = 0f64;
    let mut tracks = Vec::new();
    let mut raws: Vec<Raw> = Vec::new();
    let mut clusters = 0usize;
    let head_only = HEAD_ONLY.with(|h| h.get());
    let seg = pos;
    // (taken once: at the first cluster, when a part further in is asked for)
    let mut place = Some(PLACE.with(|p| p.get())).filter(|p| head_only && *p > 0.0);
    let mut cues: Option<u64> = None;
    while pos < seg_end {
        let Some((i, sz, hl)) = header(s.get(pos, 12)?) else { break };
        let dp = pos + hl as u64;
        match i {
            id::CLUSTER => {
                // a thumbnail needs the first picture, not the table of a 2 GB film's every block (issue 2116)
                if head_only && clusters >= HEAD_CLUSTERS && !tracks.is_empty() {
                    break;
                }
                if let Some(place) = place.take()
                    && let Some(track) = tracks.iter().find(|t: &&RawTrack| t.kind == 1).map(|t| t.number)
                    && let Some(at) = cues
                    && let Some(b) = cues_at(&mut s, at)?
                    && let Some(to) = cue_cluster(&b, track, duration * place, seg)
                    && to > pos
                    && to < seg_end
                    && matches!(header(s.get(to, 12)?), Some((id::CLUSTER, _, _)))
                {
                    pos = to;
                    continue;
                }
                clusters += 1;
                pos = cluster(&mut s, dp, sz, &mut raws)?;
                if raws.len() > SAMPLES_MAX {
                    return Err(Error::Unsupported("more than 50 million frames"));
                }
                continue;
            }
            id::CUES => cues = Some(pos),
            id::SEEK_HEAD if place.is_some() && cues.is_none() && sz.is_some_and(|z| z <= META_MAX) => {
                cues = listed_position(s.get(dp, sz.unwrap_or(0) as usize)?, id::CUES, seg);
            }
            id::INFO | id::TRACKS => {
                let z = sz.ok_or(Error::Invalid("metadata of unknown size"))?;
                if z > META_MAX {
                    return Err(Error::Unsupported("Matroska header over 64 MB"));
                }
                let b = s.get(dp, z as usize)?.to_vec();
                if i == id::INFO {
                    for (i, v) in children(&b) {
                        match i {
                            id::TIMESTAMP_SCALE => scale = uint(v).max(1),
                            id::DURATION => duration = float(v),
                            _ => {}
                        }
                    }
                } else {
                    tracks.extend(parse_tracks(&b));
                }
            }
            _ => {}
        }
        match sz {
            Some(z) => pos = dp.saturating_add(z),
            None => break,
        }
    }

    let ticks = (1_000_000_000f64 / scale as f64).round().max(1.0) as u32;
    let mut out_tracks = Vec::new();
    for t in &tracks {
        if !t.enabled && tracks.len() > 1 {
            continue;
        }
        let kind = match t.kind {
            1 => Kind::Video,
            2 => Kind::Audio,
            _ => Kind::Other,
        };
        let dd = (t.default_duration_ns as f64 / scale as f64).round() as i64;
        // players start the sound CodecDelay (Opus pre-skip, AAC priming) before the block time
        let delay = if kind == Kind::Audio { (t.codec_delay_ns as f64 / scale as f64).round() as i64 } else { 0 };
        let mut samples = Vec::new();
        if !t.encoded && kind != Kind::Other {
            for r in raws.iter().filter(|r| r.track == t.number) {
                let ts = if r.lace.1 <= 1 || r.lace.0 == 0 {
                    r.ts
                } else if dd > 0 {
                    r.ts + r.lace.0 as i64 * dd
                } else if let Some(d) = r.duration {
                    r.ts + d * r.lace.0 as i64 / r.lace.1 as i64
                } else {
                    r.ts
                };
                let ts = ts - delay;
                samples.push(Sample { offset: r.offset, size: r.size.saturating_add(t.stripped.len() as u32), dts: ts, pts: ts, key: kind != Kind::Video || r.key });
            }
        }
        if kind == Kind::Video {
            // decode order is file order; decode times are the presentation times sorted
            let mut times: Vec<i64> = samples.iter().map(|s| s.pts).collect();
            times.sort_unstable();
            for (s, d) in samples.iter_mut().zip(times) {
                s.dts = d;
            }
        }
        let rate = t.rate.round() as u32;
        out_tracks.push(Track {
            id: t.number as u32,
            kind,
            // (8-bit sound is unsigned in Matroska)
            fourcc: match t.private.first_chunk::<4>() {
                // (which of the ProRes kinds it is stands in the private data)
                Some(kind) if t.codec_id == "V_PRORES" && !t.encoded => *kind,
                _ if t.codec_id.starts_with("A_PCM/INT") && t.bits == 8 => crate::mp4::PCM_U8,
                _ => on_a_curve(t).unwrap_or_else(|| fourcc_of(&t.codec_id)),
            },
            codec: if t.encoded { Codec::Other } else { codec_of(t) },
            timescale: ticks,
            width: t.width,
            height: t.height,
            rotation: t.rotation,
            channels: if kind == Kind::Audio { t.channels } else { 0 },
            sample_rate: if kind == Kind::Audio { rate } else { 0 },
            samples,
            colour: t.colour,
            default: t.default,
            codec_delay_ns: t.codec_delay_ns,
            par: pixel_aspect(t),
            storage: if t.stripped.is_empty() { crate::mp4::Storage::Plain } else { crate::mp4::Storage::Prefixed(t.stripped.as_slice().into()) },
            meta: crate::mp4::TrackMeta { language: if t.language_ietf.is_empty() { t.language.clone() } else { t.language_ietf.clone() }, name: t.name.clone() },
            discard_padding_ns: if kind == Kind::Audio { raws.iter().rev().find(|r| r.track == t.number).and_then(|r| r.discard).unwrap_or(0).max(0) as u64 } else { 0 },
        });
    }
    if out_tracks.iter().all(|t| t.samples.is_empty()) && raws.is_empty() && tracks.is_empty() {
        return Err(Error::Invalid("no tracks"));
    }
    let mut dur = (duration.max(0.0)) as u64;
    if dur == 0 {
        dur = out_tracks.iter().flat_map(|t| t.samples.iter().map(|s| s.pts.max(0) as u64)).max().unwrap_or(0);
    }
    Ok(Movie { timescale: ticks, duration: dur, tracks: out_tracks })
}
