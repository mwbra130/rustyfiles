//! Minimal header-only media probe for ISO BMFF (MP4/MOV/M4V/M4A/3GP) and Matroska/WebM (MKV/WebM/MKA):
//! duration, and for the video track its frame size and frame rate.
//!
//! Those two containers account for the vast majority of large video clip folders (camera/phone/export MP4 & MOV,
//! OBS/web MKV & WebM). Reading their duration headers directly avoids queueing hundreds of sequential COM calls on
//! `rf-shell-sta` (and handles MKV/WebM even when Windows' optional Web Media Extensions property handler is slow or
//! absent). Every other format (MP3, WAV, FLAC, OGG, AVI, WMV, TS, …) and any ambiguous or non-standard file returns
//! `None` so callers fall back to Windows' `System.Media.Duration` (`rf_win::propcols::SystemSource`).
//!
//! Never scans multi-GB payloads: seeks straight past `mdat` boxes and stops immediately at Matroska `Cluster`.
//!
//! The frame size and rate exist for the video property columns (issue 2852): those columns read
//! Windows' property handlers, and a file whose handler is missing (MKV without the optional Web
//! Media Extensions, ProRes in MOV) shows blank cells although its own header carries the values.

#![forbid(unsafe_code)]

use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;

/// Windows 100-nanosecond ticks per second (`System.Media.Duration` unit).
const TICKS_PER_SEC: u128 = 10_000_000;

/// What a file's own header says about it, in the units Windows' video properties use, so a value
/// from here can stand in for one the property handler did not give (issue 2852). A field is `None`
/// when the header does not carry it or the file is not a container read here.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MediaProbe {
    /// `System.Media.Duration`: 100-nanosecond ticks.
    pub duration_100ns: Option<u64>,
    /// `System.Video.FrameWidth`: pixels.
    pub width: Option<u32>,
    /// `System.Video.FrameHeight`: pixels.
    pub height: Option<u32>,
    /// `System.Video.FrameRate`: frames per second times 1000 (29.97 fps is 29970).
    pub frame_rate_milli: Option<u32>,
}

impl MediaProbe {
    pub fn is_empty(&self) -> bool {
        *self == MediaProbe::default()
    }
}

/// Exact duration in 100-nanosecond ticks from MP4/MOV or MKV/WebM headers, or `None` to fall back to the OS.
pub fn duration_100ns(path: &Path) -> Option<u64> {
    let Ok(mut f) = File::open(path) else { return None };
    let Ok(md) = f.metadata() else { return None };
    probe_reader_mode(&mut f, md.len(), true).duration_100ns
}

/// Exact duration in 100-nanosecond ticks from any seekable reader of known byte length `file_len`.
pub fn duration_100ns_reader<R: Read + Seek>(r: &mut R, file_len: u64) -> Option<u64> {
    probe_reader_mode(r, file_len, true).duration_100ns
}

/// The header probe of a file; every field `None` for a container not read here.
pub fn probe(path: &Path) -> MediaProbe {
    let Ok(mut f) = File::open(path) else { return MediaProbe::default() };
    let Ok(md) = f.metadata() else { return MediaProbe::default() };
    probe_reader(&mut f, md.len())
}

/// The header probe from any seekable reader of known byte length `file_len`.
pub fn probe_reader<R: Read + Seek>(r: &mut R, file_len: u64) -> MediaProbe {
    probe_reader_mode(r, file_len, false)
}

fn probe_reader_mode<R: Read + Seek>(r: &mut R, file_len: u64, duration_only: bool) -> MediaProbe {
    if file_len < 16 {
        return MediaProbe::default();
    }
    let mut head = [0u8; 16];
    if r.seek(SeekFrom::Start(0)).is_err() || r.read_exact(&mut head).is_err() {
        return MediaProbe::default();
    }
    if head[0..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        return parse_matroska(r, file_len, duration_only);
    }
    if matches!(&head[4..8], b"ftyp" | b"moov" | b"mdat" | b"free" | b"skip" | b"wide" | b"pnot" | b"uuid") {
        return parse_isobmff(r, file_len, duration_only);
    }
    MediaProbe::default()
}

/// Frames per second times 1000 from a ratio, rounded; nothing for a rate no video has, which a
/// broken or placeholder header field would otherwise invent.
fn frame_rate_milli(num: u128, den: u128) -> Option<u32> {
    if num == 0 || den == 0 {
        return None;
    }
    let milli = (num + den / 2) / den;
    (1..=1_000_000u128).contains(&milli).then(|| milli as u32)
}

fn read_at<R: Read + Seek>(r: &mut R, pos: u64, buf: &mut [u8]) -> Option<()> {
    r.seek(SeekFrom::Start(pos)).ok()?;
    r.read_exact(buf).ok()
}

fn u32_at<R: Read + Seek>(r: &mut R, pos: u64) -> Option<u32> {
    let mut b = [0u8; 4];
    read_at(r, pos, &mut b)?;
    Some(u32::from_be_bytes(b))
}

#[inline]
fn ratio_to_ticks(num: u128, den: u128) -> Option<u64> {
    if num == 0 || den == 0 {
        return None;
    }
    let ticks = num / den;
    (ticks > 0).then(|| u64::try_from(ticks).ok()).flatten()
}

// -----------------------------------------------------------------------------
// ISO BMFF (MP4 / MOV / M4V / M4A / 3GP / 3G2): `moov` -> `mvhd` (or `mvex/mehd`)
// -----------------------------------------------------------------------------

fn read_iso_box<R: Read + Seek>(r: &mut R, pos: u64, limit: u64) -> Option<([u8; 4], u64, u64)> {
    if pos.checked_add(8)? > limit {
        return None;
    }
    r.seek(SeekFrom::Start(pos)).ok()?;
    let mut hdr = [0u8; 8];
    r.read_exact(&mut hdr).ok()?;
    let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    let kind = [hdr[4], hdr[5], hdr[6], hdr[7]];

    let (payload, end) = match size32 {
        0 => (pos.checked_add(8)?, limit),
        1 => {
            if pos.checked_add(16)? > limit {
                return None;
            }
            let mut ext = [0u8; 8];
            r.read_exact(&mut ext).ok()?;
            let size64 = u64::from_be_bytes(ext);
            if size64 < 16 {
                return None;
            }
            let end = pos.checked_add(size64)?;
            (pos.checked_add(16)?, end)
        }
        2..=7 => return None,
        n => (pos.checked_add(8)?, pos.checked_add(u64::from(n))?),
    };
    (end <= limit && end > pos && payload <= end).then_some((kind, payload, end))
}

fn parse_isobmff<R: Read + Seek>(r: &mut R, file_len: u64, duration_only: bool) -> MediaProbe {
    let mut pos = 0u64;
    for _ in 0..128 {
        if pos >= file_len {
            break;
        }
        let Some((kind, payload, end)) = read_iso_box(r, pos, file_len) else { break };
        if &kind == b"moov" {
            return parse_moov(r, payload, end, duration_only);
        }
        pos = end;
    }
    MediaProbe::default()
}

/// The payload range of the first child box of `want` between `start` and `end`.
fn find_iso_box<R: Read + Seek>(r: &mut R, start: u64, end: u64, want: &[u8; 4]) -> Option<(u64, u64)> {
    let mut pos = start;
    for _ in 0..64 {
        if pos >= end {
            break;
        }
        let (kind, payload, box_end) = read_iso_box(r, pos, end)?;
        if &kind == want {
            return Some((payload, box_end));
        }
        pos = box_end;
    }
    None
}

fn parse_moov<R: Read + Seek>(r: &mut R, start: u64, end: u64, duration_only: bool) -> MediaProbe {
    let mut probe = MediaProbe::default();
    let mut timescale: Option<u32> = None;
    let mut fragmented = false;
    let mut mehd_dur: Option<u64> = None;

    let mut pos = start;
    for _ in 0..256 {
        if pos >= end {
            break;
        }
        let Some((kind, payload, box_end)) = read_iso_box(r, pos, end) else { break };
        match &kind {
            b"mvhd" => {
                if let Some((ts, dur)) = parse_mvhd(r, payload, box_end) {
                    timescale = Some(ts);
                    probe.duration_100ns = dur.and_then(|d| ratio_to_ticks(u128::from(d) * TICKS_PER_SEC, u128::from(ts)));
                }
            }
            b"mvex" => {
                fragmented = true;
                if mehd_dur.is_none() {
                    mehd_dur = parse_mvex_mehd(r, payload, box_end);
                }
            }
            b"trak" if !duration_only => {
                // the first video track that says anything wins; an audio track's empty tkhd
                // size must not stand in for the picture (issue 2852)
                let t = parse_trak(r, payload, box_end);
                if t.is_video {
                    if probe.width.is_none() {
                        probe.width = t.width;
                    }
                    if probe.height.is_none() {
                        probe.height = t.height;
                    }
                    if probe.frame_rate_milli.is_none() {
                        probe.frame_rate_milli = t.frame_rate_milli;
                    }
                }
            }
            _ => {}
        }
        pos = box_end;
    }
    // The initial movie header may describe just the samples before the fragments. Only mehd
    // gives the whole fragmented movie's duration without scanning the fragments.
    if fragmented {
        probe.duration_100ns = timescale.zip(mehd_dur).and_then(|(ts, dur)| ratio_to_ticks(u128::from(dur) * TICKS_PER_SEC, u128::from(ts)));
    }
    probe
}

/// `mvhd`'s (timescale, duration); the all-ones duration is unknown, but the timescale still applies.
fn parse_mvhd<R: Read + Seek>(r: &mut R, payload: u64, end: u64) -> Option<(u32, Option<u64>)> {
    let len = end - payload;
    if len < 20 {
        return None;
    }
    let mut v = [0u8; 1];
    read_at(r, payload, &mut v)?;
    let (ts, dur) = match v[0] {
        0 => {
            let ts = u32_at(r, payload + 12)?;
            let d = u32_at(r, payload + 16)?;
            (ts, (d != u32::MAX).then_some(u64::from(d)))
        }
        1 => {
            if len < 32 {
                return None;
            }
            let ts = u32_at(r, payload + 20)?;
            let mut b = [0u8; 8];
            read_at(r, payload + 24, &mut b)?;
            let d = u64::from_be_bytes(b);
            (ts, (d != u64::MAX).then_some(d))
        }
        _ => return None,
    };
    (ts > 0).then_some((ts, dur))
}

#[derive(Default)]
struct TrackInfo {
    is_video: bool,
    width: Option<u32>,
    height: Option<u32>,
    frame_rate_milli: Option<u32>,
}

fn parse_trak<R: Read + Seek>(r: &mut R, start: u64, end: u64) -> TrackInfo {
    let mut t = TrackInfo::default();
    let mut pos = start;
    for _ in 0..64 {
        if pos >= end {
            break;
        }
        let Some((kind, payload, box_end)) = read_iso_box(r, pos, end) else { break };
        match &kind {
            // width and height are tkhd's last two fields, 16.16 fixed-point display size
            b"tkhd" if box_end - payload >= 8 => {
                t.width = u32_at(r, box_end - 8).map(|v| v >> 16).filter(|&v| v > 0);
                t.height = u32_at(r, box_end - 4).map(|v| v >> 16).filter(|&v| v > 0);
            }
            b"mdia" => parse_mdia(r, payload, box_end, &mut t),
            _ => {}
        }
        pos = box_end;
    }
    t
}

fn parse_mdia<R: Read + Seek>(r: &mut R, start: u64, end: u64, t: &mut TrackInfo) {
    let mut timescale: Option<u32> = None;
    let mut first_delta: Option<u32> = None;
    let mut pos = start;
    for _ in 0..64 {
        if pos >= end {
            break;
        }
        let Some((kind, payload, box_end)) = read_iso_box(r, pos, end) else { break };
        match &kind {
            // hdlr: version/flags, a reserved word, then the handler type ('vide', 'soun', ...)
            b"hdlr" if box_end - payload >= 12 => {
                let mut h = [0u8; 4];
                if read_at(r, payload + 8, &mut h).is_some() {
                    t.is_video = &h == b"vide";
                }
            }
            b"mdhd" => timescale = parse_mdhd_timescale(r, payload, box_end),
            b"minf" => first_delta = parse_minf_first_delta(r, payload, box_end),
            _ => {}
        }
        pos = box_end;
    }
    // the first stts entry is one frame's length in mdhd timescale units for the constant-rate
    // files cameras and editors write; a variable-rate file gets its opening rate (issue 2852)
    if let (Some(ts), Some(delta)) = (timescale, first_delta) {
        t.frame_rate_milli = frame_rate_milli(u128::from(ts) * 1000, u128::from(delta));
    }
}

fn parse_mdhd_timescale<R: Read + Seek>(r: &mut R, payload: u64, end: u64) -> Option<u32> {
    let len = end - payload;
    let mut v = [0u8; 1];
    read_at(r, payload, &mut v)?;
    let ts = match v[0] {
        0 if len >= 16 => u32_at(r, payload + 12)?,
        1 if len >= 24 => u32_at(r, payload + 20)?,
        _ => return None,
    };
    (ts > 0).then_some(ts)
}

/// `minf/stbl/stts`'s first entry delta: how long the first run of frames lasts, in timescale units.
fn parse_minf_first_delta<R: Read + Seek>(r: &mut R, start: u64, end: u64) -> Option<u32> {
    let (stbl, stbl_end) = find_iso_box(r, start, end, b"stbl")?;
    let (stts, stts_end) = find_iso_box(r, stbl, stbl_end, b"stts")?;
    // version/flags, entry count, then (sample count, delta) pairs
    if stts_end - stts < 16 || u32_at(r, stts + 4)? == 0 {
        return None;
    }
    let delta = u32_at(r, stts + 12)?;
    (delta > 0).then_some(delta)
}

fn parse_mvex_mehd<R: Read + Seek>(r: &mut R, start: u64, end: u64) -> Option<u64> {
    let mut pos = start;
    for _ in 0..64 {
        if pos >= end {
            break;
        }
        let (kind, payload, box_end) = read_iso_box(r, pos, end)?;
        if &kind == b"mehd" {
            let len = box_end - payload;
            if len < 8 {
                return None;
            }
            r.seek(SeekFrom::Start(payload)).ok()?;
            let mut hdr = [0u8; 4];
            r.read_exact(&mut hdr).ok()?;
            return match hdr[0] {
                0 => {
                    let mut d = [0u8; 4];
                    r.read_exact(&mut d).ok()?;
                    let v = u32::from_be_bytes(d);
                    (v > 0 && v != u32::MAX).then_some(u64::from(v))
                }
                1 if len >= 12 => {
                    let mut d = [0u8; 8];
                    r.read_exact(&mut d).ok()?;
                    let v = u64::from_be_bytes(d);
                    (v > 0 && v != u64::MAX).then_some(v)
                }
                _ => None,
            };
        }
        pos = box_end;
    }
    None
}

// -----------------------------------------------------------------------------
// Matroska / WebM (MKV / WEBM / MKA): `Segment` -> `Info` before `Cluster`
// -----------------------------------------------------------------------------

const EBML_ID_HEADER: u32 = 0x1A45_DFA3;
const EBML_ID_SEGMENT: u32 = 0x1853_8067;
const EBML_ID_INFO: u32 = 0x1549_A966;
const EBML_ID_TIMESTAMP_SCALE: u32 = 0x2AD7_B1;
const EBML_ID_DURATION: u32 = 0x4489;
const EBML_ID_CLUSTER: u32 = 0x1F43_B675;
const EBML_ID_TRACKS: u32 = 0x1654_AE6B;
const EBML_ID_TRACK_ENTRY: u32 = 0xAE;
const EBML_ID_TRACK_TYPE: u32 = 0x83;
const EBML_ID_DEFAULT_DURATION: u32 = 0x23E3_83;
const EBML_ID_VIDEO: u32 = 0xE0;
const EBML_ID_PIXEL_WIDTH: u32 = 0xB0;
const EBML_ID_PIXEL_HEIGHT: u32 = 0xBA;

fn read_ebml_id<R: Read>(r: &mut R) -> Option<(u32, u64)> {
    let mut b0 = [0u8; 1];
    r.read_exact(&mut b0).ok()?;
    let lz = b0[0].leading_zeros() as usize;
    if b0[0] == 0 || lz > 3 {
        return None;
    }
    let mut id = u32::from(b0[0]);
    if lz > 0 {
        let mut rest = [0u8; 3];
        r.read_exact(&mut rest[..lz]).ok()?;
        for &b in &rest[..lz] {
            id = (id << 8) | u32::from(b);
        }
    }
    Some((id, (lz + 1) as u64))
}

fn read_ebml_size<R: Read>(r: &mut R) -> Option<(Option<u64>, u64)> {
    let mut b0 = [0u8; 1];
    r.read_exact(&mut b0).ok()?;
    if b0[0] == 0 {
        return None;
    }
    let lz = b0[0].leading_zeros() as usize;
    let len = lz + 1;
    let mut val = u64::from(b0[0] & (0x7Fu8 >> lz));
    if lz > 0 {
        let mut rest = [0u8; 7];
        r.read_exact(&mut rest[..lz]).ok()?;
        for &b in &rest[..lz] {
            val = (val << 8) | u64::from(b);
        }
    }
    let all_ones = (1u64 << (7 * len)) - 1;
    Some(((val != all_ones).then_some(val), len as u64))
}

fn read_ebml_uint<R: Read>(r: &mut R, size: u64) -> Option<u64> {
    if size > 8 {
        return None;
    }
    let mut buf = [0u8; 8];
    let n = size as usize;
    if n > 0 {
        r.read_exact(&mut buf[..n]).ok()?;
    }
    Some(buf[..n].iter().fold(0u64, |acc, &b| (acc << 8) | u64::from(b)))
}

fn read_ebml_float<R: Read>(r: &mut R, size: u64) -> Option<f64> {
    match size {
        4 => {
            let mut b = [0u8; 4];
            r.read_exact(&mut b).ok()?;
            Some(f64::from(f32::from_be_bytes(b)))
        }
        8 => {
            let mut b = [0u8; 8];
            r.read_exact(&mut b).ok()?;
            Some(f64::from_be_bytes(b))
        }
        _ => None,
    }
}

/// One EBML element at `pos`: (id, data start, element end). An unknown size is no element here:
/// what follows it cannot be found without reading the payload, which this reader never does.
fn ebml_elem_at<R: Read + Seek>(r: &mut R, pos: u64, limit: u64) -> Option<(u32, u64, u64)> {
    if pos >= limit {
        return None;
    }
    r.seek(SeekFrom::Start(pos)).ok()?;
    let (id, il) = read_ebml_id(r)?;
    let (sz_opt, sl) = read_ebml_size(r)?;
    let data = pos.checked_add(il)?.checked_add(sl)?;
    let elem_end = data.checked_add(sz_opt?)?;
    (data <= limit && elem_end <= limit && elem_end > pos).then_some((id, data, elem_end))
}

fn ebml_uint_at<R: Read + Seek>(r: &mut R, data: u64, elem_end: u64) -> Option<u64> {
    r.seek(SeekFrom::Start(data)).ok()?;
    read_ebml_uint(r, elem_end - data)
}

fn parse_matroska<R: Read + Seek>(r: &mut R, file_len: u64, duration_only: bool) -> MediaProbe {
    let mut probe = MediaProbe::default();
    if r.seek(SeekFrom::Start(0)).is_err() {
        return probe;
    }
    let Some((id, il)) = read_ebml_id(r) else { return probe };
    if id != EBML_ID_HEADER {
        return probe;
    }
    let Some((sz, sl)) = read_ebml_size(r) else { return probe };
    let Some(mut pos) = il.checked_add(sl).and_then(|p| sz.and_then(|sz| p.checked_add(sz))) else { return probe };

    // Find Segment (normally immediately after the EBML header).
    let mut seg_start = None;
    let mut seg_end = file_len;
    for _ in 0..8 {
        if pos >= file_len {
            break;
        }
        if r.seek(SeekFrom::Start(pos)).is_err() {
            return probe;
        }
        let Some((id, il)) = read_ebml_id(r) else { return probe };
        let Some((sz_opt, sl)) = read_ebml_size(r) else { return probe };
        let Some(data) = pos.checked_add(il).and_then(|p| p.checked_add(sl)) else { return probe };
        if data > file_len {
            return probe;
        }
        if id == EBML_ID_SEGMENT {
            seg_start = Some(data);
            if let Some(sz) = sz_opt {
                seg_end = data.saturating_add(sz).min(file_len);
            }
            break;
        }
        let Some(next) = sz_opt.and_then(|sz| data.checked_add(sz)) else { return probe };
        pos = next;
    }

    // Walk direct children of Segment for Info (duration) and Tracks (frame size and rate);
    // stop immediately at Cluster so we never scan payloads. Either may come first.
    let Some(mut pos) = seg_start else { return probe };
    for _ in 0..64 {
        if pos >= seg_end {
            break;
        }
        let Some((id, data, elem_end)) = ebml_elem_at(r, pos, seg_end) else { break };
        if id == EBML_ID_CLUSTER {
            break;
        }
        match id {
            EBML_ID_INFO if probe.duration_100ns.is_none() => {
                let sz = elem_end - data;
                probe.duration_100ns = if sz <= 256 * 1024 {
                    let mut buf = vec![0u8; sz as usize];
                    read_at(r, data, &mut buf).and_then(|()| parse_mkv_info(&mut Cursor::new(buf.as_slice()), 0, sz))
                } else {
                    parse_mkv_info(r, data, elem_end)
                };
            }
            EBML_ID_TRACKS if !duration_only && probe.width.is_none() && probe.height.is_none() && probe.frame_rate_milli.is_none() => {
                let (w, h, fps) = parse_mkv_tracks(r, data, elem_end);
                probe.width = w;
                probe.height = h;
                probe.frame_rate_milli = fps;
            }
            _ => {}
        }
        if probe.duration_100ns.is_some() && (duration_only || (probe.width.is_some() && probe.height.is_some() && probe.frame_rate_milli.is_some())) {
            break;
        }
        pos = elem_end;
    }
    probe
}

/// The first video track's (width, height, frame rate), from `Tracks`.
fn parse_mkv_tracks<R: Read + Seek>(r: &mut R, start: u64, end: u64) -> (Option<u32>, Option<u32>, Option<u32>) {
    let mut pos = start;
    for _ in 0..64 {
        let Some((id, data, elem_end)) = ebml_elem_at(r, pos, end) else { break };
        if id == EBML_ID_TRACK_ENTRY && let Some(found) = parse_mkv_track(r, data, elem_end) {
            return found;
        }
        pos = elem_end;
    }
    (None, None, None)
}

/// One `TrackEntry`, when it is the video track. A track with a `Video` element but no
/// `TrackType` (the type is mandatory, some writers still leave it out) counts as video.
fn parse_mkv_track<R: Read + Seek>(r: &mut R, start: u64, end: u64) -> Option<(Option<u32>, Option<u32>, Option<u32>)> {
    let mut track_type: Option<u64> = None;
    let mut default_duration: Option<u64> = None;
    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    let mut has_video = false;
    let mut pos = start;
    for _ in 0..128 {
        let Some((id, data, elem_end)) = ebml_elem_at(r, pos, end) else { break };
        match id {
            EBML_ID_TRACK_TYPE => track_type = ebml_uint_at(r, data, elem_end),
            // nanoseconds one frame lasts, for a constant-rate track
            EBML_ID_DEFAULT_DURATION => default_duration = ebml_uint_at(r, data, elem_end),
            EBML_ID_VIDEO => {
                has_video = true;
                let mut vpos = data;
                for _ in 0..64 {
                    let Some((vid, vdata, vend)) = ebml_elem_at(r, vpos, elem_end) else { break };
                    let px = ebml_uint_at(r, vdata, vend).and_then(|v| u32::try_from(v).ok()).filter(|&v| v > 0);
                    match vid {
                        EBML_ID_PIXEL_WIDTH => width = px,
                        EBML_ID_PIXEL_HEIGHT => height = px,
                        _ => {}
                    }
                    vpos = vend;
                }
            }
            _ => {}
        }
        pos = elem_end;
    }
    if track_type != Some(1) && !(track_type.is_none() && has_video) {
        return None;
    }
    let fps = default_duration.and_then(|ns| frame_rate_milli(1_000_000_000_000, u128::from(ns)));
    Some((width, height, fps))
}

fn parse_mkv_info<R: Read + Seek>(r: &mut R, start: u64, end: u64) -> Option<u64> {
    let mut scale: u64 = 1_000_000;
    let mut duration: Option<f64> = None;
    let mut pos = start;

    for _ in 0..256 {
        if pos >= end {
            break;
        }
        r.seek(SeekFrom::Start(pos)).ok()?;
        let (id, il) = read_ebml_id(r)?;
        let (sz_opt, sl) = read_ebml_size(r)?;
        let data = pos.checked_add(il)?.checked_add(sl)?;
        let elem_end = data.checked_add(sz_opt?)?;
        if elem_end > end || elem_end <= pos {
            break;
        }
        match id {
            EBML_ID_TIMESTAMP_SCALE => scale = read_ebml_uint(r, elem_end - data)?,
            EBML_ID_DURATION => duration = read_ebml_float(r, elem_end - data),
            _ => {}
        }
        pos = elem_end;
    }

    let dur = duration?;
    if !dur.is_finite() || dur <= 0.0 || scale == 0 {
        return None;
    }
    let ticks = (dur * (scale as f64) / 100.0).round();
    (ticks.is_finite() && ticks > 0.0 && ticks < u64::MAX as f64).then_some(ticks as u64)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::{
        EBML_ID_CLUSTER, EBML_ID_DEFAULT_DURATION, EBML_ID_DURATION, EBML_ID_HEADER, EBML_ID_INFO, EBML_ID_PIXEL_HEIGHT,
        EBML_ID_PIXEL_WIDTH, EBML_ID_SEGMENT, EBML_ID_TIMESTAMP_SCALE, EBML_ID_TRACKS, EBML_ID_TRACK_ENTRY, EBML_ID_TRACK_TYPE,
        EBML_ID_VIDEO, MediaProbe, duration_100ns_reader, probe_reader,
    };

    fn parse(bytes: &[u8]) -> Option<u64> {
        let mut cur = Cursor::new(bytes);
        duration_100ns_reader(&mut cur, bytes.len() as u64)
    }

    fn probe_of(bytes: &[u8]) -> MediaProbe {
        let mut cur = Cursor::new(bytes);
        probe_reader(&mut cur, bytes.len() as u64)
    }

    fn iso_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + payload.len());
        out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    fn iso_box64(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(16 + payload.len());
        out.extend_from_slice(&1u32.to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(&((16 + payload.len()) as u64).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn mvhd_v0(timescale: u32, duration: u32) -> Vec<u8> {
        let mut p = vec![0u8; 20];
        p[12..16].copy_from_slice(&timescale.to_be_bytes());
        p[16..20].copy_from_slice(&duration.to_be_bytes());
        iso_box(b"mvhd", &p)
    }

    fn mvhd_v1(timescale: u32, duration: u64) -> Vec<u8> {
        let mut p = vec![0u8; 32];
        p[0] = 1;
        p[20..24].copy_from_slice(&timescale.to_be_bytes());
        p[24..32].copy_from_slice(&duration.to_be_bytes());
        iso_box(b"mvhd", &p)
    }

    fn ebml_elem(id: u32, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let id_bytes = id.to_be_bytes();
        let start = id_bytes.iter().position(|&b| b != 0).unwrap_or(3);
        out.extend_from_slice(&id_bytes[start..]);
        let sz = payload.len() as u64;
        if sz < 0x7F {
            out.push((0x80 | sz) as u8);
        } else {
            out.push((0x40 | ((sz >> 8) & 0x3F)) as u8);
            out.push((sz & 0xFF) as u8);
        }
        out.extend_from_slice(payload);
        out
    }

    fn mkv_file(seg_children: &[Vec<u8>]) -> Vec<u8> {
        let mut body = Vec::new();
        for c in seg_children {
            body.extend_from_slice(c);
        }
        let mut out = ebml_elem(EBML_ID_HEADER, &[0x42, 0x86, 0x81, 0x01]);
        out.extend_from_slice(&ebml_elem(EBML_ID_SEGMENT, &body));
        out
    }

    #[test]
    fn isobmff_v0_v1_trailing_moov_mehd_and_unknown_sentinels() {
        // v0: 90_000 / 1_000 = 90s
        let mut mp4 = iso_box(b"ftyp", b"isom\0\0\0\0");
        mp4.extend_from_slice(&iso_box(b"moov", &mvhd_v0(1_000, 90_000)));
        assert_eq!(parse(&mp4), Some(900_000_000));

        // v1 with 64-bit mdat before trailing moov: 5000s at 48 kHz
        let mut mov = iso_box(b"ftyp", b"qt  \0\0\0\0");
        mov.extend_from_slice(&iso_box64(b"mdat", &[0xAA; 64]));
        mov.extend_from_slice(&iso_box(b"moov", &mvhd_v1(48_000, 48_000 * 5_000)));
        assert_eq!(parse(&mov), Some(5_000 * 10_000_000));

        // Fragmented MP4: mvhd duration == 0 -> mvex/mehd v0 (12.5s at timescale 1000)
        let mut mehd_p = vec![0u8; 8];
        mehd_p[4..8].copy_from_slice(&12_500u32.to_be_bytes());
        let mut moov_p = mvhd_v0(1_000, 0);
        moov_p.extend_from_slice(&iso_box(b"mvex", &iso_box(b"mehd", &mehd_p)));
        let mut fmp4 = iso_box(b"ftyp", b"iso5\0\0\0\0");
        fmp4.extend_from_slice(&iso_box(b"moov", &moov_p));
        assert_eq!(parse(&fmp4), Some(125_000_000));

        // Unknown sentinel u32::MAX / u64::MAX -> None
        let mut unk = iso_box(b"ftyp", b"isom\0\0\0\0");
        unk.extend_from_slice(&iso_box(b"moov", &mvhd_v0(1_000, u32::MAX)));
        assert_eq!(parse(&unk), None);
        let mut unk64 = iso_box(b"ftyp", b"isom\0\0\0\0");
        unk64.extend_from_slice(&iso_box(b"moov", &mvhd_v1(1_000, u64::MAX)));
        assert_eq!(parse(&unk64), None);
    }

    #[test]
    fn fragmented_movie_uses_the_overall_duration_not_the_initial_part() {
        let mut mehd = vec![0; 8];
        mehd[4..8].copy_from_slice(&12_500u32.to_be_bytes());
        let mvex = iso_box(b"mvex", &iso_box(b"mehd", &mehd));
        let mut moov = mvhd_v0(1000, 1000);
        moov.extend_from_slice(&mvex);
        let mut mp4 = iso_box(b"ftyp", b"iso5\0\0\0\0");
        mp4.extend_from_slice(&iso_box(b"moov", &moov));
        assert_eq!(parse(&mp4), Some(125_000_000));
    }

    #[test]
    fn fragmented_movie_with_no_known_overall_duration_leaves_it_blank() {
        for mvex in [iso_box(b"mvex", &[]), iso_box(b"mvex", &iso_box(b"mehd", &[0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff]))] {
            let mut moov = mvhd_v0(1000, 1000);
            moov.extend_from_slice(&mvex);
            let mut mp4 = iso_box(b"ftyp", b"iso5\0\0\0\0");
            mp4.extend_from_slice(&iso_box(b"moov", &moov));
            assert_eq!(parse(&mp4), None);
        }
    }

    #[test]
    fn fragmented_movie_with_an_unknown_header_duration_still_has_a_timescale() {
        for mvhd in [mvhd_v0(1000, u32::MAX), mvhd_v1(1000, u64::MAX), mvhd_v1(1000, 0)] {
            let mut mehd = vec![0; 12];
            mehd[0] = 1;
            mehd[4..12].copy_from_slice(&12_500u64.to_be_bytes());
            let mut moov = iso_box(b"mvex", &iso_box(b"mehd", &mehd));
            moov.extend_from_slice(&mvhd);
            let mut mp4 = iso_box(b"ftyp", b"iso5\0\0\0\0");
            mp4.extend_from_slice(&iso_box(b"moov", &moov));
            assert_eq!(parse(&mp4), Some(125_000_000));
        }
    }

    #[test]
    fn matroska_f64_f32_custom_scale_and_cluster_bailout() {
        // f64 + custom TimestampScale (500_000 ns = 0.5 ms; duration 12_000.0 => 6.0s)
        let mut info = ebml_elem(EBML_ID_TIMESTAMP_SCALE, &500_000u32.to_be_bytes()[1..]);
        info.extend_from_slice(&ebml_elem(EBML_ID_DURATION, &12_000.0f64.to_be_bytes()));
        let mkv = mkv_file(&[ebml_elem(EBML_ID_INFO, &info)]);
        assert_eq!(parse(&mkv), Some(60_000_000));

        // f32 + default TimestampScale (1 ms; 3_500.0 => 3.5s)
        let webm = mkv_file(&[ebml_elem(EBML_ID_INFO, &ebml_elem(EBML_ID_DURATION, &3_500.0f32.to_be_bytes()))]);
        assert_eq!(parse(&webm), Some(35_000_000));

        // Info placed after Cluster: bail immediately -> None (fallback to OS)
        let after_cluster = mkv_file(&[
            ebml_elem(EBML_ID_CLUSTER, &[0u8; 16]),
            ebml_elem(EBML_ID_INFO, &ebml_elem(EBML_ID_DURATION, &5_000.0f64.to_be_bytes())),
        ]);
        assert_eq!(parse(&after_cluster), None);
    }

    #[test]
    fn non_target_containers_and_corrupt_inputs_return_none() {
        assert_eq!(parse(&[]), None);
        assert_eq!(parse(&[0u8; 64]), None);
        assert_eq!(parse(b"RIFF\x24\0\0\0WAVEfmt \x10\0\0\0"), None);
        assert_eq!(parse(b"fLaC\0\0\0\x220123456789012345678901234567890123"), None);
        // Zero-size box looping guard
        let mut loop_box = iso_box(b"ftyp", b"isom\0\0\0\0");
        loop_box.extend_from_slice(&[0, 0, 0, 0, b'f', b'r', b'e', b'e']);
        assert_eq!(parse(&loop_box), None);
        // Bad box size (< 8)
        let mut bad = iso_box(b"ftyp", b"isom\0\0\0\0");
        bad.extend_from_slice(&[0, 0, 0, 4, b'm', b'o', b'o', b'v']);
        assert_eq!(parse(&bad), None);
    }

    fn tkhd(width: u32, height: u32) -> Vec<u8> {
        let mut p = vec![0u8; 84];
        p[76..80].copy_from_slice(&(width << 16).to_be_bytes());
        p[80..84].copy_from_slice(&(height << 16).to_be_bytes());
        iso_box(b"tkhd", &p)
    }

    fn trak(handler: &[u8; 4], width: u32, height: u32, timescale: u32, delta: u32) -> Vec<u8> {
        let mut hdlr_p = vec![0u8; 24];
        hdlr_p[8..12].copy_from_slice(handler);
        let mut mdhd_p = vec![0u8; 24];
        mdhd_p[12..16].copy_from_slice(&timescale.to_be_bytes());
        let mut stts_p = vec![0u8; 16];
        stts_p[4..8].copy_from_slice(&1u32.to_be_bytes());
        stts_p[8..12].copy_from_slice(&100u32.to_be_bytes());
        stts_p[12..16].copy_from_slice(&delta.to_be_bytes());
        let stbl = iso_box(b"stbl", &iso_box(b"stts", &stts_p));
        let mut mdia_p = iso_box(b"hdlr", &hdlr_p);
        mdia_p.extend_from_slice(&iso_box(b"mdhd", &mdhd_p));
        mdia_p.extend_from_slice(&iso_box(b"minf", &stbl));
        let mut trak_p = tkhd(width, height);
        trak_p.extend_from_slice(&iso_box(b"mdia", &mdia_p));
        iso_box(b"trak", &trak_p)
    }

    fn ebml_uint_elem(id: u32, value: u64) -> Vec<u8> {
        let bytes = value.to_be_bytes();
        let start = bytes.iter().position(|&b| b != 0).unwrap_or(7);
        ebml_elem(id, &bytes[start..])
    }

    /// The video columns' fallback values (issue 2852) from an MP4 header: the audio track in
    /// front must not give its empty size or its sample rate as the picture's.
    #[test]
    fn isobmff_probe_reads_the_video_tracks_size_and_rate() {
        let mut moov_p = mvhd_v0(1_000, 90_000);
        moov_p.extend_from_slice(&trak(b"soun", 0, 0, 48_000, 1_024));
        moov_p.extend_from_slice(&trak(b"vide", 1_920, 1_080, 30_000, 1_001));
        let mut mp4 = iso_box(b"ftyp", b"isom\0\0\0\0");
        mp4.extend_from_slice(&iso_box(b"moov", &moov_p));
        assert_eq!(
            probe_of(&mp4),
            MediaProbe { duration_100ns: Some(900_000_000), width: Some(1_920), height: Some(1_080), frame_rate_milli: Some(29_970) }
        );

        // a zero stts delta and a zero tkhd size are no value, not a rate or a size of nothing
        let mut moov_p = mvhd_v0(1_000, 5_000);
        moov_p.extend_from_slice(&trak(b"vide", 0, 0, 25, 0));
        let mut bad = iso_box(b"ftyp", b"isom\0\0\0\0");
        bad.extend_from_slice(&iso_box(b"moov", &moov_p));
        assert_eq!(probe_of(&bad), MediaProbe { duration_100ns: Some(50_000_000), ..MediaProbe::default() });

        // cut short inside moov: nothing is invented from half a header
        assert_eq!(probe_of(&mp4[..mp4.len() / 2]), MediaProbe::default());
        assert_eq!(probe_of(&[0u8; 64]), MediaProbe::default());
    }

    #[test]
    fn matroska_probe_reads_the_video_tracks_size_and_rate() {
        let audio = ebml_elem(EBML_ID_TRACK_ENTRY, &ebml_uint_elem(EBML_ID_TRACK_TYPE, 2));
        let mut video_p = ebml_uint_elem(EBML_ID_TRACK_TYPE, 1);
        video_p.extend_from_slice(&ebml_uint_elem(EBML_ID_DEFAULT_DURATION, 33_333_333));
        let mut video_elem_p = ebml_uint_elem(EBML_ID_PIXEL_WIDTH, 1_280);
        video_elem_p.extend_from_slice(&ebml_uint_elem(EBML_ID_PIXEL_HEIGHT, 720));
        video_p.extend_from_slice(&ebml_elem(EBML_ID_VIDEO, &video_elem_p));
        let mut tracks_p = audio;
        tracks_p.extend_from_slice(&ebml_elem(EBML_ID_TRACK_ENTRY, &video_p));
        let info = ebml_elem(EBML_ID_INFO, &ebml_elem(EBML_ID_DURATION, &5_000.0f64.to_be_bytes()));
        let mkv = mkv_file(&[info.clone(), ebml_elem(EBML_ID_TRACKS, &tracks_p)]);
        assert_eq!(
            probe_of(&mkv),
            MediaProbe { duration_100ns: Some(50_000_000), width: Some(1_280), height: Some(720), frame_rate_milli: Some(30_000) }
        );

        // Tracks behind the first Cluster are payload territory: the duration still reads, the
        // size and rate stay unknown rather than scanning the file for them
        let behind = mkv_file(&[info, ebml_elem(EBML_ID_CLUSTER, &[0u8; 16]), ebml_elem(EBML_ID_TRACKS, &tracks_p)]);
        assert_eq!(probe_of(&behind), MediaProbe { duration_100ns: Some(50_000_000), ..MediaProbe::default() });

        // cut short: no panic, no invented size
        assert_eq!(probe_of(&mkv[..mkv.len() / 2]).width, None);
    }
}
