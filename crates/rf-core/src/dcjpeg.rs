//! A JPEG's thumbnail from the average of each 8x8 block (its DC coefficient) alone: no inverse DCT, the AC coefficients only
//! skipped over. Baseline (SOF0/SOF1, 8-bit) Huffman files in one interleaved scan, grey or YCbCr; the restart intervals (DRI),
//! when the file has them, are decoded on several threads, and those holding no row the thumbnail needs are not decoded at all;
//! a file without restart intervals is cut into pieces that threads decode from a guessed start (see `spec`).
//!
//! Progressive files (SOF2) are served from their first scan, which carries the DC coefficients of every component: the AC
//! scans that make up the rest of the file are never read, which is where a progressive decode spends its time (measured
//! 2026-12-08: 20-30 ms here against 130-230 ms for a full decode of the same 6 MP file). Everything else (arithmetic, CMYK, an
//! RGB-coded file, 12-bit, odd sampling, a first scan that does not hold the DC of every component) answers `None` here and is
//! left to the old path. The picture comes out at 1/8 of its size (the DC values), so it only serves a thumbnail that is at most
//! that big (`decode` answers `None` for a bigger one).

pub struct DcJpeg {
    /// RGB at one pixel per 8x8 block of the largest sampling (the picture at 1/8 of its size, or 1/16 with 2x2 sampling)
    pub rgb: Vec<u8>,
    pub bw: usize,
    pub bh: usize,
    /// the thumbnail's size; each of its rows is taken from one block row (`sample_row`)
    pub ow: usize,
    pub oh: usize,
    pub segments_total: usize,
    pub segments_decoded: usize,
}

/// The thumbnail as RGB, `ow` x `oh`: each output row is one block row (`sample_row`), each output pixel the mean of the block columns
/// it covers.
pub fn to_rgb(d: &DcJpeg) -> (usize, usize, Vec<u8>) {
    let (ow, oh) = (d.ow, d.oh);
    let mut out = vec![0u8; ow * oh * 3];
    for j in 0..oh {
        let br = sample_row(j, oh, d.bh);
        let row = &d.rgb[br * d.bw * 3..(br + 1) * d.bw * 3];
        for i in 0..ow {
            let (a, b) = (i * d.bw / ow, ((i + 1) * d.bw / ow).max(i * d.bw / ow + 1));
            for c in 0..3 {
                let sum: u32 = (a..b).map(|x| row[x * 3 + c] as u32).sum();
                out[(j * ow + i) * 3 + c] = (sum / (b - a) as u32) as u8;
            }
        }
    }
    (ow, oh, out)
}

/// The block row output row `j` (of `oh`) is taken from. `j` is below `oh`, `oh` and `block_rows` are not 0, and `oh * 2`
/// and `(2 * j + 1) * block_rows` fit a usize.
pub fn sample_row(j: usize, oh: usize, block_rows: usize) -> usize {
    // The min changes nothing for j < oh, where the quotient is already below block_rows. It lets the Kani proof (proofs.rs)
    // see that bound: working it out from the multiplication and division ran until the nightly job timed out.
    (((j * 2 + 1) * block_rows) / (oh * 2)).min(block_rows.saturating_sub(1))
}

struct Huff {
    lut: Vec<u16>,
    /// for AC tables: what one code means for skipping, read from AC_BITS bits at once (see `ac_entry`)
    aclut: Vec<u32>,
    maxcode: [i32; 18],
    valptr: [i32; 17],
    mincode: [i32; 17],
    vals: Vec<u8>,
}

const LUT_BITS: u32 = 9;
const AC_BITS: u32 = 11;

/// An AC skipping entry: bits 0-4 the bits to consume, 5-11 how far k moves (64: end of block), 12-16 extra bits still to
/// skip after that, bit 31 set when the entry is valid (codes longer than AC_BITS have none and go the slow way).
fn ac_entry(consume: u32, adv: u32, extra: u32) -> u32 {
    (1 << 31) | consume | (adv << 5) | (extra << 12)
}

/// Whether the counts describe a prefix code at all; a table nobody uses is checked this
/// far and no further, so a damaged file is still turned away as it was.
fn valid_counts(counts: &[u8]) -> bool {
    let mut code: i32 = 0;
    for len in 1..=16usize {
        // more codes of this length than there are bit patterns: not a prefix code
        if code + counts[len - 1] as i32 > (1 << len) {
            return false;
        }
        code = (code + counts[len - 1] as i32) << 1;
    }
    true
}

/// Builds the lookups one table needs: a DC table never skips AC coefficients, so it gets
/// no AC lookup; an AC table keeps its small lookup for the slow path.
fn build(counts: &[u8], vals: &[u8], ac: bool) -> Option<Huff> {
    let mut h = Huff {
        lut: vec![0; 1 << LUT_BITS],
        aclut: if ac { vec![0; 1 << AC_BITS] } else { Vec::new() },
        maxcode: [-1; 18],
        valptr: [0; 17],
        mincode: [0; 17],
        vals: vals.to_vec(),
    };
    let mut code: i32 = 0;
    let mut k: i32 = 0;
    for len in 1..=16usize {
        let n = counts[len - 1] as i32;
        // more codes of this length than there are bit patterns: not a prefix code, and the tables below would be indexed past their end
        if code + n > (1 << len) {
            return None;
        }
        if n > 0 {
            h.valptr[len] = k;
            h.mincode[len] = code;
            for i in 0..n {
                let c = code + i;
                if ac && len as u32 <= AC_BITS {
                    let rs = vals[(k + i) as usize] as u32;
                    let (r, sz, l) = (rs >> 4, rs & 15, len as u32);
                    let e = if sz == 0 {
                        if r == 15 { ac_entry(l, 16, 0) } else { ac_entry(l, 64, 0) }
                    } else if l + sz <= AC_BITS {
                        ac_entry(l + sz, r + 1, 0)
                    } else {
                        ac_entry(l, r + 1, sz)
                    };
                    let shift = AC_BITS - l;
                    let base = (c as usize) << shift;
                    for j in 0..(1usize << shift) {
                        h.aclut[base + j] = e;
                    }
                }
                if len as u32 <= LUT_BITS {
                    let shift = LUT_BITS - len as u32;
                    let base = (c as usize) << shift;
                    for j in 0..(1usize << shift) {
                        h.lut[base + j] = ((len as u16) << 8) | vals[(k + i) as usize] as u16;
                    }
                }
            }
            code += n;
            k += n;
            h.maxcode[len] = code - 1;
        }
        code <<= 1;
    }
    h.maxcode[17] = i32::MAX;
    Some(h)
}

struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
    buf: u64,
    n: u32,
}

impl<'a> Bits<'a> {
    #[inline(always)]
    fn fill(&mut self) {
        if self.pos + 8 <= self.d.len() {
            let w = u64::from_be_bytes(self.d[self.pos..self.pos + 8].try_into().unwrap());
            let x = !w;
            let has_ff = (x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080) != 0;
            if !has_ff {
                let take = ((64 - self.n) / 8).min(7);
                self.buf |= (w >> (64 - take * 8)) << (64 - take * 8 - self.n);
                self.pos += take as usize;
                self.n += take * 8;
                return;
            }
        }
        while self.n <= 56 {
            let mut b = 0u8;
            if self.pos < self.d.len() {
                b = self.d[self.pos];
                if b == 0xFF {
                    if self.d.get(self.pos + 1) == Some(&0) {
                        self.pos += 2;
                    } else {
                        b = 0; // a marker: zeros from here on
                    }
                } else {
                    self.pos += 1;
                }
            }
            self.buf |= (b as u64) << (56 - self.n);
            self.n += 8;
        }
    }
    #[inline(always)]
    fn consume(&mut self, k: u32) {
        self.buf <<= k;
        self.n -= k;
    }
    #[inline(always)]
    fn decode(&mut self, h: &Huff) -> u8 {
        if self.n < 16 {
            self.fill();
        }
        let e = h.lut[(self.buf >> (64 - LUT_BITS)) as usize];
        if e != 0 {
            self.consume((e >> 8) as u32);
            return e as u8;
        }
        for len in (LUT_BITS as usize + 1)..=16 {
            let code = (self.buf >> (64 - len)) as i32;
            if code <= h.maxcode[len] {
                self.consume(len as u32);
                return h.vals.get((h.valptr[len] + code - h.mincode[len]) as usize).copied().unwrap_or(0);
            }
        }
        self.consume(16);
        0
    }
    #[inline(always)]
    fn receive_extend(&mut self, s: u32) -> i32 {
        if s == 0 {
            return 0;
        }
        if self.n < s {
            self.fill();
        }
        let v = (self.buf >> (64 - s)) as i32;
        self.consume(s);
        if v < (1 << (s - 1)) { v - (1 << s) + 1 } else { v }
    }
}

struct Comp {
    h: usize,
    v: usize,
    q: i32,
    dc: usize,
    ac: usize,
}

/// Decodes the picture's blocks for a thumbnail of `size` px (its longer side); `None` for a file this does not handle (see the
/// module's notes) or one whose 1/8 picture is smaller than `size`. `prep` runs at the start of every thread this starts
/// (the caller lowers their priority there).
///
/// A damaged file must not panic here: the release build aborts on a panic (`panic = "abort"`), so there is no `catch_unwind` to
/// lean on. Every read of the file's bytes is checked, and a test feeds the decoder damaged files.
pub fn decode(bytes: &[u8], size: u32, threads: usize, skip_rows: bool, prep: &(dyn Fn() + Sync)) -> Option<DcJpeg> {
    if !bytes.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut qt = [[0i32; 1]; 4];
    // the tables as defined, built only once the scan says which of them are used: a
    // progressive file's AC tables and tables no component references are never built
    let mut dc_defs: Vec<Option<(Vec<u8>, Vec<u8>)>> = (0..4).map(|_| None).collect();
    let mut ac_defs: Vec<Option<(Vec<u8>, Vec<u8>)>> = (0..4).map(|_| None).collect();
    let mut comps: Vec<(u8, Comp)> = Vec::new();
    let (mut w, mut h) = (0usize, 0usize);
    let mut dri = 0usize;
    // a progressive file: its first scan's parameters (Ss, Se, Ah, Al), and whether the frame was one
    let mut progressive = false;
    let scan;
    let mut i = 2;
    let data_start;
    loop {
        if i + 4 > bytes.len() || bytes[i] != 0xFF {
            return None;
        }
        let m = bytes[i + 1];
        if m == 0xFF {
            i += 1;
            continue;
        }
        let len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
        if len < 2 {
            return None;
        }
        let seg = bytes.get(i + 4..i + 2 + len)?;
        match m {
            0xDB => {
                let mut j = 0;
                while j < seg.len() {
                    let (pq, tq) = (seg[j] >> 4, (seg[j] & 15) as usize);
                    if pq > 1 || tq > 3 {
                        return None;
                    }
                    let t = seg.get(j + 1..j + 1 + if pq == 0 { 64 } else { 128 })?;
                    qt[tq][0] = if pq == 0 { t[0] as i32 } else { u16::from_be_bytes([t[0], t[1]]) as i32 };
                    j += 1 + t.len();
                }
            }
            0xC4 => {
                let mut j = 0;
                while j < seg.len() {
                    let (tc, th) = (seg[j] >> 4, (seg[j] & 15) as usize);
                    if tc > 1 || th > 3 {
                        return None;
                    }
                    let counts = seg.get(j + 1..j + 17)?;
                    let total: usize = counts.iter().map(|&c| c as usize).sum();
                    let vals = seg.get(j + 17..j + 17 + total)?;
                    if !valid_counts(counts) {
                        return None;
                    }
                    let def = Some((counts.to_vec(), vals.to_vec()));
                    if tc == 0 { dc_defs[th] = def } else { ac_defs[th] = def }
                    j += 17 + total;
                }
            }
            0xEE => {
                // Adobe's marker: a transform of 0 on three components is RGB stored as it is, not YCbCr (four components, CMYK,
                // are turned away below); this colour conversion would get its colours wrong.
                if seg.starts_with(b"Adobe") && seg.len() >= 12 && seg[11] == 0 {
                    return None;
                }
            }
            0xC0..=0xC2 => {
                if seg.len() < 6 || seg[0] != 8 || !comps.is_empty() {
                    return None; // 12-bit samples, or a second frame header
                }
                progressive = m == 0xC2;
                h = u16::from_be_bytes([seg[1], seg[2]]) as usize;
                w = u16::from_be_bytes([seg[3], seg[4]]) as usize;
                let n = seg[5] as usize;
                if n > 4 {
                    return None;
                }
                for c in 0..n {
                    let b = seg.get(6 + c * 3..9 + c * 3)?;
                    comps.push((b[0], Comp { h: (b[1] >> 4) as usize, v: (b[1] & 15) as usize, q: b[2] as i32, dc: 0, ac: 0 }));
                }
            }
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => return None, // lossless, arithmetic
            0xDD => dri = u16::from_be_bytes([*seg.first()?, *seg.get(1)?]) as usize,
            0xDA => {
                let n = *seg.first()? as usize;
                if n != comps.len() {
                    return None; // not one interleaved scan
                }
                for c in 0..n {
                    let (id, t) = (*seg.get(1 + c * 2)?, *seg.get(2 + c * 2)?);
                    let comp = comps.iter_mut().find(|(cid, _)| *cid == id)?;
                    comp.1.dc = (t >> 4) as usize & 3;
                    comp.1.ac = (t & 15) as usize & 3;
                }
                let tail = seg.get(1 + n * 2..1 + n * 2 + 3)?;
                scan = [tail[0], tail[1], tail[2] >> 4, tail[2] & 15];
                data_start = i + 2 + len;
                break;
            }
            _ => {}
        }
        i += 2 + len;
    }
    if w == 0 || h == 0 || !(comps.len() == 1 || comps.len() == 3) {
        return None;
    }
    // a three-component file named R, G, B is not YCbCr
    if comps.len() == 3 && comps[0].0 == b'R' && comps[1].0 == b'G' && comps[2].0 == b'B' {
        return None;
    }
    if comps.iter().any(|(_, c)| c.h == 0 || c.v == 0 || c.h > 4 || c.v > 4) {
        return None;
    }
    let mut comps: Vec<Comp> = comps.into_iter().map(|(_, c)| c).collect();
    if comps.len() == 1 {
        comps[0].h = 1;
        comps[0].v = 1;
    }
    for c in comps.iter_mut() {
        c.q = qt[(c.q as usize) & 3][0];
    }
    let hmax = comps.iter().map(|c| c.h).max()?;
    let vmax = comps.iter().map(|c| c.v).max()?;
    let (mcux, mcuy) = (w.div_ceil(8 * hmax), h.div_ceil(8 * vmax));
    // every component's sampling has to divide the largest one (4:4:4, 4:2:2, 4:2:0, 4:1:1, ...); and a picture so big that its
    // coefficients would not fit in 16 MB (half a gigapixel) is left alone
    if comps.iter().any(|c| hmax % c.h != 0 || vmax % c.v != 0) {
        return None;
    }
    let total = mcux * mcuy;
    let per_mcu: usize = comps.iter().map(|c| c.h * c.v).sum();
    if total.checked_mul(per_mcu)? > 8 << 20 {
        return None;
    }
    if (mcux * hmax).max(mcuy * vmax) < size as usize {
        return None; // the 1/8 picture would be smaller than the thumbnail
    }
    let mut dc_tables: Vec<Option<Huff>> = (0..4).map(|_| None).collect();
    let mut ac_tables: Vec<Option<Huff>> = (0..4).map(|_| None).collect();
    for c in &comps {
        if dc_tables[c.dc].is_none() {
            let (counts, vals) = dc_defs[c.dc].as_ref()?;
            dc_tables[c.dc] = build(counts, vals, false);
            dc_tables[c.dc].as_ref()?;
        }
        // a progressive file's AC tables come with the AC scans, which are never reached here
        if !progressive && ac_tables[c.ac].is_none() {
            let (counts, vals) = ac_defs[c.ac].as_ref()?;
            ac_tables[c.ac] = build(counts, vals, true);
            ac_tables[c.ac].as_ref()?;
        }
    }

    // the block grid of the largest sampling, and the thumbnail inside it
    let (bw0, bh0) = (mcux * hmax, mcuy * vmax);
    let long = bw0.max(bh0);
    let (ow, oh) = ((bw0 * size as usize / long).clamp(1, bw0), (bh0 * size as usize / long).clamp(1, bh0));

    if progressive {
        // the first scan has to be the DC of every component, at its full strength (no successive approximation from below)
        if scan[0] != 0 || scan[1] != 0 || scan[2] != 0 || scan[3] > 4 {
            return None;
        }
        let out = prog::dc_scan(&bytes[data_start..], &comps, &dc_tables, mcux, mcuy, per_mcu, dri, scan[3])?;
        let all = vec![true; mcuy];
        let (rgb, bw, bh) = planes_to_rgb(&comps, &out, mcux, mcuy, hmax, vmax, &all);
        return Some(DcJpeg { rgb, bw, bh, ow, oh, segments_total: 1, segments_decoded: 1 });
    }

    // the restart intervals: where each begins in the entropy-coded data
    let data = &bytes[data_start..];
    let mut starts = vec![0usize];
    if dri > 0 {
        let mut j = 0;
        while let Some(k) = memchr::memchr(0xFF, &data[j..]) {
            let at = j + k;
            match data.get(at + 1) {
                Some(&(0xD0..=0xD7)) => {
                    starts.push(at + 2);
                    j = at + 2;
                }
                Some(&0) | Some(&0xFF) => j = at + 1,
                _ => break,
            }
        }
    }
    let seg_mcus = if dri > 0 { dri } else { total };
    let nseg = if dri > 0 { total.div_ceil(dri) } else { 1 };
    if starts.len() < nseg {
        return None;
    }

    // which intervals hold a row the thumbnail needs (one block row per output row)
    let out_rows = oh;
    let mut need = vec![!skip_rows; nseg];
    // block rows wanted: `out_rows` of them, spread evenly; an MCU row holds `vmax` block rows
    let mut wanted_mcu_rows = vec![false; mcuy];
    let block_rows = mcuy * vmax;
    for j in 0..out_rows {
        wanted_mcu_rows[sample_row(j, out_rows, block_rows) / vmax] = true;
    }
    if skip_rows {
        for (s, n) in need.iter_mut().enumerate() {
            let (a, b) = (s * seg_mcus, ((s + 1) * seg_mcus).min(total));
            *n = (a / mcux..=(b - 1) / mcux).any(|r| wanted_mcu_rows[r]);
        }
    }
    let decoded = need.iter().filter(|&&n| n).count();

    let dcs: Vec<&Huff> = comps.iter().map(|c| dc_tables[c.dc].as_ref().unwrap()).collect();
    let acs: Vec<&Huff> = comps.iter().map(|c| ac_tables[c.ac].as_ref().unwrap()).collect();
    let slot_comp: Vec<usize> = comps.iter().enumerate().flat_map(|(ci, c)| std::iter::repeat_n(ci, c.h * c.v)).collect();
    let speculative = dri == 0 && threads > 1;
    let mut out = if speculative { spec::decode(data, &slot_comp, &dcs, &acs, total * per_mcu, threads, prep)? } else { vec![0i16; total * per_mcu] };
    let decode_seg = |s: usize, dst: &mut [i16]| {
        let end = if s + 1 < starts.len() { starts[s + 1] } else { data.len() };
        let mut b = Bits { d: &data[starts[s]..end], pos: 0, buf: 0, n: 0 };
        let mut pred = [0i32; 4];
        let mcus = dst.len() / per_mcu;
        let mut o = 0;
        for _ in 0..mcus {
            for (ci, c) in comps.iter().enumerate() {
                for _ in 0..c.h * c.v {
                    let s = b.decode(dcs[ci]) as u32 & 15;
                    pred[ci] = pred[ci].wrapping_add(b.receive_extend(s));
                    dst[o] = pred[ci] as i16;
                    o += 1;
                    let mut k = 1;
                    let ac = acs[ci];
                    while k < 64 {
                        if b.n < 16 {
                            b.fill();
                        }
                        let e = ac.aclut[(b.buf >> (64 - AC_BITS)) as usize];
                        if e != 0 {
                            b.consume(e & 31);
                            let adv = (e >> 5) & 127;
                            if adv == 64 {
                                break;
                            }
                            let extra = (e >> 12) & 31;
                            if extra != 0 {
                                if b.n < extra {
                                    b.fill();
                                }
                                b.consume(extra);
                            }
                            k += adv as usize;
                            continue;
                        }
                        let rs = b.decode(ac);
                        let (r, sz) = ((rs >> 4) as usize, (rs & 15) as u32);
                        if sz == 0 {
                            if r == 15 {
                                k += 16;
                                continue;
                            }
                            break;
                        }
                        k += r;
                        if b.n < sz {
                            b.fill();
                        }
                        b.consume(sz);
                        k += 1;
                    }
                }
            }
        }
    };
    if !speculative {
        let mut chunks: Vec<(usize, &mut [i16])> = out.chunks_mut(seg_mcus * per_mcu).enumerate().filter(|(s, _)| need[*s]).collect();
        let threads = threads.max(1).min(chunks.len().max(1));
        if threads == 1 {
            for (s, dst) in chunks.iter_mut() {
                decode_seg(*s, dst);
            }
        } else {
            let per = chunks.len().div_ceil(threads);
            std::thread::scope(|sc| {
                for group in chunks.chunks_mut(per) {
                    let decode_seg = &decode_seg;
                    sc.spawn(move || {
                        prep();
                        for (s, dst) in group.iter_mut() {
                            decode_seg(*s, dst);
                        }
                    });
                }
            });
        }
    }

    // blocks to an RGB picture at block resolution of the largest sampling
    let (rgb, bw, bh) = planes_to_rgb(&comps, &out, mcux, mcuy, hmax, vmax, &wanted_mcu_rows);
    Some(DcJpeg { rgb, bw, bh, ow, oh, segments_total: nseg, segments_decoded: decoded })
}

/// The blocks to an RGB picture at the block resolution of the largest sampling: a pixel a block, the chroma of a block taken
/// from the block of its own sampling that covers it. MCU rows not marked in `wanted` are left black; the thumbnail never reads
/// them (see `sample_row`).
#[allow(clippy::too_many_arguments)]
fn planes_to_rgb(comps: &[Comp], out: &[i16], mcux: usize, mcuy: usize, hmax: usize, vmax: usize, wanted: &[bool]) -> (Vec<u8>, usize, usize) {
    let (bw, bh) = (mcux * hmax, mcuy * vmax);
    let per_mcu: usize = comps.iter().map(|c| c.h * c.v).sum();
    let mut rgb = vec![0u8; bw * bh * 3];
    let avg = |v: i32, q: i32| (v * q) as f32 / 8.0 + 128.0;
    // Which block of each component covers each output pixel, worked out once: dividing
    // for it per pixel, and converting a chroma block again for every pixel it covers,
    // was the conversion's cost. The colour sums themselves are the same operations in
    // the same order, so the rounding is unchanged.
    let mut picks = [[0usize; 16]; 3];
    for (ci, c) in comps.iter().enumerate() {
        for by in 0..vmax {
            for bx in 0..hmax {
                picks[ci][by * hmax + bx] = (by * c.v / vmax) * c.h + bx * c.h / hmax;
            }
        }
    }
    for my in 0..mcuy {
        if !wanted.get(my).copied().unwrap_or(false) {
            continue;
        }
        for mx in 0..mcux {
            let m = my * mcux + mx;
            let base = m * per_mcu;
            let mut off = 0;
            let mut planes = [[0f32; 16]; 3];
            for (ci, c) in comps.iter().enumerate() {
                for k in 0..c.h * c.v {
                    planes[ci][k] = avg(out[base + off + k] as i32, c.q);
                }
                off += c.h * c.v;
            }
            // the chroma parts of the colour sums, once per output pixel position
            let mut chroma = [(0f32, 0f32, 0f32, 0f32); 16];
            if comps.len() > 1 {
                for p in 0..hmax * vmax {
                    let cb = planes[1][picks[1][p]] - 128.0;
                    let cr = planes[2][picks[2][p]] - 128.0;
                    chroma[p] = (1.402 * cr, 0.344136 * cb, 0.714136 * cr, 1.772 * cb);
                }
            }
            for by in 0..vmax {
                for bx in 0..hmax {
                    let px = (my * vmax + by) * bw + mx * hmax + bx;
                    let p = by * hmax + bx;
                    let y = planes[0][picks[0][p]];
                    let (r, g, b) = if comps.len() == 1 {
                        (y, y, y)
                    } else {
                        let (ro, go1, go2, bo) = chroma[p];
                        (y + ro, y - go1 - go2, y + bo)
                    };
                    rgb[px * 3] = r.clamp(0.0, 255.0) as u8;
                    rgb[px * 3 + 1] = g.clamp(0.0, 255.0) as u8;
                    rgb[px * 3 + 2] = b.clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
    (rgb, bw, bh)
}

/// A progressive file's DC coefficients, from its first scan alone.
///
/// A progressive file spreads its coefficients over ten or so scans: the first one carries the DC of every component, the
/// rest refine the AC coefficients of one component at a time. A block average needs the DC only, so the scan is decoded and
/// the file is left there — the bytes after it are never read.
mod prog {
    use super::{Bits, Comp, Huff};

    /// The DC values of the first scan, laid out as the baseline decoder lays its blocks out (MCU by MCU, component by
    /// component inside one); `al` is how many low bits the scan leaves out (its successive approximation).
    pub fn dc_scan(data: &[u8], comps: &[Comp], dc: &[Option<Huff>], mcux: usize, mcuy: usize, per_mcu: usize, dri: usize, al: u8) -> Option<Vec<i16>> {
        let total = mcux * mcuy;
        let mut out = vec![0i16; total * per_mcu];
        let mut offs = [0usize; 4];
        for (ci, c) in comps.iter().enumerate() {
            offs[ci + 1] = offs[ci] + c.h * c.v;
        }
        // restart intervals cut the scan's data into pieces, each with the predictors back at zero
        let mut starts = vec![0usize];
        if dri > 0 {
            let mut j = 0;
            while let Some(k) = memchr::memchr(0xFF, &data[j..]) {
                let at = j + k;
                match data.get(at + 1) {
                    Some(&(0xD0..=0xD7)) => {
                        starts.push(at + 2);
                        j = at + 2;
                    }
                    Some(&0) | Some(&0xFF) => j = at + 1,
                    _ => break,
                }
            }
        }
        let tables: Vec<&Huff> = comps.iter().map(|c| dc[c.dc].as_ref()).collect::<Option<_>>()?;
        let mut m = 0usize;
        for (s, &from) in starts.iter().enumerate() {
            let end = starts.get(s + 1).copied().unwrap_or(data.len());
            let mut b = Bits { d: data.get(from..end)?, pos: 0, buf: 0, n: 0 };
            let mut pred = [0i32; 4];
            let here = if dri > 0 { dri.min(total - m) } else { total };
            for _ in 0..here {
                let base = m * per_mcu;
                for (ci, c) in comps.iter().enumerate() {
                    for k in 0..c.h * c.v {
                        let sz = b.decode(tables[ci]) as u32 & 15;
                        pred[ci] = pred[ci].wrapping_add(b.receive_extend(sz));
                        out[base + offs[ci] + k] = (pred[ci] << al) as i16;
                    }
                }
                m += 1;
            }
        }
        (m == total).then_some(out)
    }
}

/// Decoding one restart-less scan on several threads at once.
///
/// The entropy-coded data is cut into equal pieces; every thread but the first starts at its piece's first byte and
/// GUESSES that a block begins there. Huffman codes resynchronise quickly: a wrong start decodes garbage for a short
/// while and then falls into step with the true block boundaries. Each thread notes where every block it decoded began
/// (bit position, and which block of the MCU it took it for). Then each thread goes on past its piece's end, decoding
/// correctly (by induction from the first thread, which started right), until it reaches a block start that the next
/// thread also noted, with the same block-of-MCU: from there on the next thread's work is right, and the pieces are
/// joined there. The DC values are kept as differences and summed up at the end, once the order is known.
mod spec {
    use super::{AC_BITS, Huff, LUT_BITS};

    const PAD: usize = 512;

    #[derive(Clone, Copy)]
    struct Rec {
        bit: u64,
        slot: u8,
        diff: i16,
    }

    /// The data with the stuffed zero bytes (0xFF 0x00) taken out, up to the first marker, and PAD zero bytes after it (more
    /// than one block can read past its start).
    fn unstuff(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len() + 16);
        let mut j = 0;
        while let Some(k) = memchr::memchr(0xFF, &data[j..]) {
            out.extend_from_slice(&data[j..j + k + 1]);
            match data.get(j + k + 1) {
                Some(0) => j = j + k + 2,
                _ => {
                    out.pop();
                    break;
                }
            }
        }
        if memchr::memchr(0xFF, &data[j..]).is_none() {
            out.extend_from_slice(&data[j..]);
        }
        out.extend_from_slice(&[0; PAD]);
        out
    }

    struct Reader<'a> {
        d: &'a [u8],
        bit: u64,
    }

    impl Reader<'_> {
        #[inline(always)]
        fn peek(&self) -> u64 {
            let b = (self.bit >> 3) as usize;
            let w = u64::from_be_bytes(self.d[b..b + 8].try_into().unwrap());
            w << (self.bit & 7)
        }
        #[inline(always)]
        fn sym(&mut self, h: &Huff) -> u8 {
            let p = self.peek();
            let e = h.lut[(p >> (64 - LUT_BITS)) as usize];
            if e != 0 {
                self.bit += (e >> 8) as u64;
                return e as u8;
            }
            for len in (LUT_BITS as usize + 1)..=16 {
                let code = (p >> (64 - len)) as i32;
                if code <= h.maxcode[len] {
                    self.bit += len as u64;
                    return h.vals.get((h.valptr[len] + code - h.mincode[len]) as usize).copied().unwrap_or(0);
                }
            }
            self.bit += 16;
            0
        }
        /// One block: its DC difference, its AC coefficients skipped.
        #[inline(always)]
        fn block(&mut self, dc: &Huff, ac: &Huff) -> i16 {
            let s = self.sym(dc) as u32 & 15;
            let diff = if s == 0 {
                0
            } else {
                let v = (self.peek() >> (64 - s)) as i32;
                self.bit += s as u64;
                if v < (1 << (s - 1)) { v - (1 << s) + 1 } else { v }
            };
            let mut k = 1;
            while k < 64 {
                let p = self.peek();
                let e = ac.aclut[(p >> (64 - AC_BITS)) as usize];
                if e != 0 {
                    self.bit += (e & 31) as u64 + ((e >> 12) & 31) as u64;
                    let adv = (e >> 5) & 127;
                    if adv == 64 {
                        break;
                    }
                    k += adv as usize;
                    continue;
                }
                let rs = self.sym(ac);
                let (r, sz) = ((rs >> 4) as usize, (rs & 15) as u64);
                if sz == 0 {
                    if r == 15 {
                        k += 16;
                        continue;
                    }
                    break;
                }
                self.bit += sz;
                k += r + 1;
            }
            diff as i16
        }
    }

    pub fn decode(data: &[u8], slot_comp: &[usize], dcs: &[&Huff], acs: &[&Huff], blocks: usize, threads: usize, prep: &(dyn Fn() + Sync)) -> Option<Vec<i16>> {
        let d = unstuff(data);
        let bits = ((d.len() - PAD) * 8) as u64;
        let per_mcu = slot_comp.len();
        let t = threads.max(1);
        let piece = bits.div_ceil(t as u64).div_ceil(8) * 8;
        let start = |i: usize| (i as u64 * piece).min(bits);

        // pass 1: each thread its own piece, from a guessed block start
        let mut own: Vec<(Vec<Rec>, u64, usize)> = Vec::new();
        std::thread::scope(|sc| {
            let hs: Vec<_> = (0..t)
                .map(|i| {
                    let d = &d;
                    sc.spawn(move || {
                        prep();
                        let (from, to) = (start(i), start(i + 1));
                        let mut r = Reader { d, bit: from };
                        let mut slot = 0usize;
                        let mut recs = Vec::with_capacity(((to - from) / 40) as usize);
                        while r.bit < to {
                            let at = r.bit;
                            let ci = slot_comp[slot];
                            let diff = r.block(dcs[ci], acs[ci]);
                            recs.push(Rec { bit: at, slot: slot as u8, diff });
                            slot = (slot + 1) % per_mcu;
                        }
                        (recs, r.bit, slot)
                    })
                })
                .collect();
            own = hs.into_iter().map(|h| h.join().unwrap()).collect();
        });

        // pass 2: each thread carries on until it meets a block start a later thread noted (same position, same slot)
        let mut joins: Vec<(Vec<Rec>, Option<(usize, usize)>)> = Vec::new();
        std::thread::scope(|sc| {
            let hs: Vec<_> = (0..t)
                .map(|i| {
                    let (d, own) = (&d, &own);
                    sc.spawn(move || {
                        prep();
                        let (_, end, end_slot) = &own[i];
                        let mut r = Reader { d, bit: *end };
                        let mut slot = *end_slot;
                        let mut ext = Vec::new();
                        let (mut k, mut j) = (i + 1, 0usize);
                        loop {
                            while k < t {
                                let recs = &own[k].0;
                                while j < recs.len() && recs[j].bit < r.bit {
                                    j += 1;
                                }
                                if j < recs.len() {
                                    break;
                                }
                                k += 1;
                                j = 0;
                            }
                            if k < t {
                                let rec = own[k].0[j];
                                if rec.bit == r.bit && rec.slot as usize == slot {
                                    return (ext, Some((k, j)));
                                }
                            }
                            if r.bit >= bits {
                                return (ext, None);
                            }
                            let at = r.bit;
                            let ci = slot_comp[slot];
                            let diff = r.block(dcs[ci], acs[ci]);
                            ext.push(Rec { bit: at, slot: slot as u8, diff });
                            slot = (slot + 1) % per_mcu;
                        }
                    })
                })
                .collect();
            joins = hs.into_iter().map(|h| h.join().unwrap()).collect();
        });

        // the chain: thread 0's blocks and its carry-on, then from where it joined the next, and so on
        let mut out = Vec::with_capacity(blocks);
        let mut pred = [0i32; 4];
        let (mut i, mut from) = (0usize, 0usize);
        loop {
            for rec in own[i].0[from..].iter().chain(joins[i].0.iter()) {
                if out.len() == blocks {
                    break;
                }
                let slot = out.len() % per_mcu;
                if rec.slot as usize != slot {
                    return None;
                }
                let ci = slot_comp[slot];
                pred[ci] = pred[ci].wrapping_add(rec.diff as i32);
                out.push(pred[ci] as i16);
            }
            match joins[i].1 {
                Some((k, j)) if out.len() < blocks => {
                    i = k;
                    from = j;
                }
                _ => break,
            }
        }
        (out.len() == blocks).then_some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::sample_row;

    // the min in sample_row must not hide a wrong formula: for j < oh the result is the plain quotient
    #[test]
    fn bounding_the_sampled_row_does_not_change_it() {
        for oh in 1..=256 {
            for rows in 1..=256 {
                for j in 0..oh {
                    assert_eq!(sample_row(j, oh, rows), (j * 2 + 1) * rows / (oh * 2), "j {j}, oh {oh}, rows {rows}");
                }
            }
        }
        // JPEG-sized pictures and the top of the Kani proof's range: the first, middle and last rows
        let top = (1 << 20) - 1;
        for (oh, rows) in [(1024, 8192), (8192, 8192), (1, top), (top, 1), (top, top)] {
            for j in [0, oh / 2, oh - 1] {
                assert_eq!(sample_row(j, oh, rows), (j * 2 + 1) * rows / (oh * 2), "j {j}, oh {oh}, rows {rows}");
            }
        }
    }
}
