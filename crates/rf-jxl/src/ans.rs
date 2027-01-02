//! Entropy coding of JPEG XL: values become tokens ("hybrid uint": small values as they are, bigger ones as an
//! exponent and the top two bits, the rest raw), the tokens are coded with asymmetric numeral systems (rANS) with
//! one distribution per cluster of contexts. This writes the part the decoder reads in `Histograms::decode` and the
//! symbol stream after it.
//!
//! The decoder is the reference for every detail here (the alias table that maps a state to a symbol, the way a
//! distribution is stored); the encoder only has to produce what that decoder reads back.

use crate::bits::{BitWriter, ceil_log2};

/// log2 of the token alphabet's size. 64 tokens hold values up to 2^16, enough for everything we write.
const LOG_ALPHA: usize = 6;
const ALPHA: usize = 1 << LOG_ALPHA;
const LOG_BUCKET: usize = 12 - LOG_ALPHA;
const SUM: u32 = 1 << 12;
/// What the decoder expects the state to be after it has read everything.
const ANS_SIGNATURE: u32 = 0x13_0000;

#[derive(Clone, Copy, Debug)]
pub struct Token {
    pub ctx: u32,
    pub val: u32,
}

/// The value as (token, number of raw bits, the raw bits). Split exponent 4, two top bits in the token, no low bits.
#[inline(always)]
pub fn split_value(v: u32) -> (u32, u32, u32) {
    if v < 16 {
        (v, 0, 0)
    } else {
        let n = 31 - v.leading_zeros();
        let nbits = n - 2;
        (16 + ((n - 4) << 2) + ((v >> nbits) & 3), nbits, v & ((1 << nbits) - 1))
    }
}

/// `v * log2(v)`, the building block of every entropy estimate here.
fn xlogx_table() -> &'static [f32] {
    use std::sync::OnceLock;
    static T: OnceLock<Vec<f32>> = OnceLock::new();
    T.get_or_init(|| (0..8192u32).map(|c| if c == 0 { 0.0 } else { c as f32 * (c as f32).log2() }).collect())
}

#[inline(always)]
fn xlogx(t: &[f32], c: u32) -> f32 {
    if (c as usize) < t.len() { t[c as usize] } else { c as f32 * (c as f32).log2() }
}

/// Bits an ideal coder needs for the counts as one distribution.
fn entropy_bits(t: &[f32], counts: &[u32; ALPHA]) -> f32 {
    let mut total = 0u32;
    let mut s = 0.0;
    for &c in counts {
        total += c;
        s += xlogx(t, c);
    }
    xlogx(t, total) - s
}

/// Bits an ideal coder needs for the counts of `a` and `b` added, looking at the first `n` symbols only.
fn merged_bits(t: &[f32], a: &[u32; ALPHA], b: &[u32; ALPHA], n: usize) -> f32 {
    let mut total = 0u32;
    let mut s = 0.0;
    for k in 0..n {
        let c = a[k] + b[k];
        total += c;
        s += xlogx(t, c);
    }
    xlogx(t, total) - s
}

fn num_symbols(counts: &[u32; ALPHA]) -> u32 {
    counts.iter().filter(|&&c| c > 0).count() as u32
}

/// How a cluster's distribution is written in the header.
#[derive(Clone, Debug)]
enum Form {
    Single(u8),
    Two(u8, u8, u16),
    /// `omit` is the symbol whose count is left out of the header (it gets what the others leave of 4096); the header
    /// still names it by `omit_class`, the biggest class of all.
    Complex { shift: u32, alphabet: usize, omit: usize, omit_class: u32 },
}

#[derive(Clone)]
struct ClusterCode {
    /// Distribution summing to 4096.
    dist: [u16; ALPHA],
    form: Form,
    /// For each symbol where its offsets start in `inv`.
    inv_start: [u16; ALPHA],
    /// Maps (symbol, offset within the symbol's share) to the state slot the decoder turns back into them.
    inv: Vec<u16>,
    /// Multipliers that divide a 32-bit state by each symbol's count with a multiplication and a shift (the shift is
    /// `ceil(log2(count))` plus 32).
    recip: [u64; ALPHA],
}

pub struct Codes {
    context_map: Vec<u8>,
    clusters: Vec<ClusterCode>,
}

// --- the distribution of one cluster ----------------------------------------------------------------------------

/// Counts scaled to a total of 4096, each used symbol keeping at least 1.
fn normalize(counts: &[u32; ALPHA]) -> [u16; ALPHA] {
    let total: u64 = counts.iter().map(|&c| c as u64).sum();
    let mut d = [0u16; ALPHA];
    let mut sum = 0i32;
    for i in 0..ALPHA {
        if counts[i] > 0 {
            let v = ((counts[i] as u64 * SUM as u64 + total / 2) / total).max(1) as u16;
            d[i] = v;
            sum += v as i32;
        }
    }
    let mut diff = SUM as i32 - sum;
    // The excess or the shortage goes to the biggest symbols, one at a time when it does not fit in one.
    while diff != 0 {
        let mut b = 0;
        for i in 0..ALPHA {
            if d[i] > d[b] {
                b = i;
            }
        }
        let take = if diff > 0 { diff } else { -((d[b] as i32 - 1).min(-diff)) };
        d[b] = (d[b] as i32 + take) as u16;
        diff -= take;
        if take == 0 {
            break;
        }
    }
    d
}

/// The class a stored count has: 0 for none, 1 for one, else 1 + floor(log2) (its "prefix" symbol in the header).
fn class_of(d: u16) -> u32 {
    if d == 0 { 0 } else if d == 1 { 1 } else { 16 - d.leading_zeros() }
}

/// How many mantissa bits a count of that class is stored with at this `shift`.
fn mantissa_bits(class: u32, shift: u32) -> u32 {
    let zeros = class as i32 - 1;
    (shift as i32 - ((12 - zeros) >> 1)).clamp(0, zeros) as u32
}

/// The distribution rounded to what `shift` can store, the biggest class's symbol taking what is left over.
/// None when that does not work out.
fn quantize(dist: &[u16; ALPHA], shift: u32) -> Option<([u16; ALPHA], usize, u32)> {
    let mut q = *dist;
    let mut omit = usize::MAX;
    let mut omit_class = 0;
    for i in 0..ALPHA {
        let c = class_of(q[i]);
        if c > 1 {
            let keep = mantissa_bits(c, shift);
            let drop = (c - 1) - keep;
            q[i] = (q[i] >> drop) << drop;
        }
        if c > omit_class {
            omit_class = c;
            omit = i;
        }
    }
    if omit == usize::MAX {
        return None;
    }
    let others: u32 = q.iter().enumerate().filter(|&(i, _)| i != omit).map(|(_, &v)| v as u32).sum();
    if others >= SUM {
        return None;
    }
    q[omit] = (SUM - others) as u16;
    Some((q, omit, omit_class))
}

/// Bits the header spends on a "complex" distribution.
fn complex_header_bits(q: &[u16; ALPHA], shift: u32, alphabet: usize, omit: usize, omit_class: u32) -> u32 {
    let len = shift_len(shift);
    let mut bits = len + if len < 3 { 1 } else { 0 } + len;
    bits += u8_bits(alphabet as u32 - 3);
    for (i, &v) in q.iter().enumerate().take(alphabet) {
        let c = if i == omit { omit_class } else { class_of(v) };
        bits += PREFIX_CODES[c as usize].1;
        if i != omit && c > 1 {
            bits += mantissa_bits(c, shift);
        }
    }
    bits
}

fn shift_len(shift: u32) -> u32 {
    match shift {
        0 => 0,
        1..=2 => 1,
        3..=6 => 2,
        _ => 3,
    }
}

fn u8_bits(v: u32) -> u32 {
    if v == 0 { 1 } else { 1 + 3 + (31 - v.leading_zeros()) }
}

fn put_u8(bw: &mut BitWriter, v: u32) {
    if v == 0 {
        bw.put(0, 1);
    } else {
        let n = 31 - v.leading_zeros();
        bw.put(1, 1);
        bw.put(n as u64, 3);
        bw.put((v - (1 << n)) as u64, n);
    }
}

/// (code, bit count) of the prefix code that stores a count's class, read off the decoder's lookup table.
const PREFIX_CODES: [(u32, u32); 14] = [
    (17, 5),
    (11, 4),
    (15, 4),
    (3, 4),
    (9, 4),
    (7, 4),
    (4, 3),
    (2, 3),
    (5, 3),
    (6, 3),
    (0, 3),
    (33, 6),
    (1, 7),
    (65, 7),
];

impl ClusterCode {
    fn new(counts: &[u32; ALPHA]) -> ClusterCode {
        let nsym = num_symbols(counts);
        let max_sym = counts.iter().rposition(|&c| c > 0).unwrap_or(0);
        let mut dist = [0u16; ALPHA];
        let form;
        if nsym <= 1 {
            dist[max_sym] = SUM as u16;
            form = Form::Single(max_sym as u8);
        } else if nsym == 2 {
            let first = counts.iter().position(|&c| c > 0).unwrap();
            let total = counts[first] + counts[max_sym];
            let p = ((counts[first] as u64 * SUM as u64 + total as u64 / 2) / total as u64).clamp(1, SUM as u64 - 1) as u16;
            dist[first] = p;
            dist[max_sym] = SUM as u16 - p;
            form = Form::Two(first as u8, max_sym as u8, p);
        } else {
            let norm = normalize(counts);
            let alphabet = max_sym + 1;
            // The cheapest shift: each count's precision against the header's size.
            let mut best: Option<(f32, u32, [u16; ALPHA], usize, u32)> = None;
            let t = xlogx_table();
            for shift in 0..=13u32 {
                let Some((q, omit, omit_class)) = quantize(&norm, shift) else { continue };
                let mut bits = complex_header_bits(&q, shift, alphabet.max(3), omit, omit_class) as f32;
                for i in 0..ALPHA {
                    if counts[i] > 0 {
                        bits += counts[i] as f32 * (12.0 - xlogx(t, q[i] as u32) / q[i] as f32);
                    }
                }
                if best.as_ref().is_none_or(|b| bits < b.0) {
                    best = Some((bits, shift, q, omit, omit_class));
                }
            }
            let (_, shift, q, omit, omit_class) = best.expect("some shift always works");
            dist = q;
            form = Form::Complex { shift, alphabet: alphabet.max(3), omit, omit_class };
        }
        let mut recip = [0u64; ALPHA];
        for (r, &d) in recip.iter_mut().zip(dist.iter()) {
            if d > 0 {
                let l = 32 - (d as u32 - 1).leading_zeros(); // ceil(log2 d)
                *r = ((1u128 << (32 + l)) / d as u128) as u64 + 1;
            }
        }
        let mut c = ClusterCode { dist, form, inv_start: [0; ALPHA], inv: Vec::new(), recip };
        c.build_inverse();
        c
    }

    /// The decoder's alias table, turned around: for each symbol and offset the state slot that decodes to it.
    fn build_inverse(&mut self) {
        if let Form::Single(_) = self.form {
            return;
        }
        #[derive(Clone, Copy, Default)]
        struct B {
            dist: u16,
            alias_symbol: u16,
            alias_offset: u16,
            alias_cutoff: u16,
        }
        let bucket_size = 1u16 << LOG_BUCKET;
        let mut b = [B::default(); ALPHA];
        for i in 0..ALPHA {
            b[i] = B { dist: self.dist[i], alias_symbol: i as u16, alias_offset: 0, alias_cutoff: self.dist[i] };
        }
        let mut under = Vec::new();
        let mut over = Vec::new();
        for (i, x) in b.iter().enumerate() {
            match x.dist.cmp(&bucket_size) {
                std::cmp::Ordering::Less => under.push(i),
                std::cmp::Ordering::Greater => over.push(i),
                _ => {}
            }
        }
        while !under.is_empty() && !over.is_empty() {
            let o = over.pop().unwrap();
            let u = under.pop().unwrap();
            let by = bucket_size - b[u].alias_cutoff;
            b[o].alias_cutoff -= by;
            b[u].alias_symbol = o as u16;
            b[u].alias_offset = b[o].alias_cutoff;
            match b[o].alias_cutoff.cmp(&bucket_size) {
                std::cmp::Ordering::Less => under.push(o),
                std::cmp::Ordering::Greater => over.push(o),
                _ => {}
            }
        }
        let mut start = 0u16;
        for s in 0..ALPHA {
            self.inv_start[s] = start;
            start += self.dist[s];
        }
        self.inv = vec![0; SUM as usize];
        for idx in 0..SUM as usize {
            let i = idx >> LOG_BUCKET;
            let pos = (idx & (bucket_size as usize - 1)) as u16;
            let (sym, off) = if b[i].alias_cutoff == bucket_size || pos < b[i].alias_cutoff {
                (i, pos)
            } else {
                (b[i].alias_symbol as usize, b[i].alias_offset - b[i].alias_cutoff + pos)
            };
            debug_assert!(off < self.dist[sym]);
            self.inv[(self.inv_start[sym] + off) as usize] = idx as u16;
        }
    }

    fn write(&self, bw: &mut BitWriter) {
        match &self.form {
            Form::Single(s) => {
                bw.put(0b01, 2); // bits 1, 0
                put_u8(bw, *s as u32);
            }
            Form::Two(a, b, p) => {
                bw.put(0b11, 2);
                put_u8(bw, *a as u32);
                put_u8(bw, *b as u32);
                bw.put(*p as u64, 12);
            }
            Form::Complex { shift, alphabet, omit, omit_class } => {
                let (omit, omit_class) = (*omit, *omit_class);
                bw.put(0, 2);
                let len = shift_len(*shift);
                for _ in 0..len {
                    bw.put(1, 1);
                }
                if len < 3 {
                    bw.put(0, 1);
                }
                bw.put((*shift - ((1 << len) - 1)) as u64, len);
                put_u8(bw, *alphabet as u32 - 3);
                for i in 0..*alphabet {
                    let c = if i == omit { omit_class } else { class_of(self.dist[i]) };
                    let (code, n) = PREFIX_CODES[c as usize];
                    bw.put(code as u64, n);
                }
                for i in 0..*alphabet {
                    let c = class_of(self.dist[i]);
                    if i != omit && c > 1 {
                        let keep = mantissa_bits(c, *shift);
                        let drop = (c - 1) - keep;
                        let m = (self.dist[i] >> drop) & ((1 << keep) - 1);
                        bw.put(m as u64, keep);
                    }
                }
            }
        }
    }
}

// --- clustering the contexts --------------------------------------------------------------------------------------

/// Builds the codes for `num_contexts` contexts from all the tokens that will be coded with them.
pub fn build_codes(num_contexts: usize, streams: &[&[Token]]) -> Codes {
    // counts past the shared table would pay a log2 per clustering comparison; cover the
    // counts this call can reach (up to a cap) with a table of its own, same formula
    let tokens: usize = streams.iter().map(|s| s.len()).sum();
    let owned: Vec<f32> = if tokens >= 8192 {
        (0..=(tokens.min(1 << 20) as u32)).map(|c| if c == 0 { 0.0 } else { c as f32 * (c as f32).log2() }).collect()
    } else {
        Vec::new()
    };
    let t: &[f32] = if owned.is_empty() { xlogx_table() } else { &owned };
    // Counts for the contexts in use, found through a slot table (most contexts are never used).
    let mut slot = vec![u16::MAX; num_contexts];
    let mut used: Vec<(usize, [u32; ALPHA])> = Vec::new();
    for s in streams {
        for tok in s.iter() {
            let c = tok.ctx as usize;
            let k = split_value(tok.val).0 as usize;
            debug_assert!(k < ALPHA, "token {k} out of the alphabet");
            let k = k.min(ALPHA - 1);
            if slot[c] == u16::MAX {
                slot[c] = used.len() as u16;
                used.push((c, [0; ALPHA]));
            }
            used[slot[c] as usize].1[k] += 1;
        }
    }
    if used.is_empty() {
        used.push((0, {
            let mut c = [0; ALPHA];
            c[0] = 1;
            c
        }));
    }
    // Biggest first, each joins the cluster it costs the least or starts one when joining would cost more than a
    // histogram's header.
    let mut order: Vec<usize> = (0..used.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(used[i].1.iter().sum::<u32>()));
    let mut clusters: Vec<[u32; ALPHA]> = Vec::new();
    let mut cluster_ent: Vec<f32> = Vec::new();
    let mut assign = vec![0usize; used.len()];
    // how many symbols (the highest one in use, plus one) each cluster spans, so loops need not run over the empty rest
    let mut cluster_hi: Vec<usize> = Vec::new();
    for &i in &order {
        let h = &used[i].1;
        let hi = h.iter().rposition(|&c| c > 0).map_or(1, |p| p + 1);
        let own = entropy_bits(t, h);
        // what a histogram of its own would cost in the header, about: a base and some bits per symbol
        let header = 24.0 + 5.0 * num_symbols(h) as f32;
        let mut best = (f32::MAX, usize::MAX);
        for (j, c) in clusters.iter().enumerate() {
            let inc = merged_bits(t, c, h, hi.max(cluster_hi[j])) - cluster_ent[j] - own;
            if inc < best.0 {
                best = (inc, j);
            }
        }
        if best.1 != usize::MAX && (best.0 < header || clusters.len() >= 250) {
            let j = best.1;
            for k in 0..hi {
                clusters[j][k] += h[k];
            }
            cluster_hi[j] = cluster_hi[j].max(hi);
            cluster_ent[j] = entropy_bits(t, &clusters[j]);
            assign[i] = j;
        } else {
            clusters.push(*h);
            cluster_ent.push(own);
            cluster_hi.push(hi);
            assign[i] = clusters.len() - 1;
        }
    }
    // Contexts that are never used take the neighbour's cluster, which keeps the map in long runs.
    let mut context_map = vec![0u8; num_contexts];
    let mut filled = vec![false; num_contexts];
    for (i, (c, _)) in used.iter().enumerate() {
        context_map[*c] = assign[i] as u8;
        filled[*c] = true;
    }
    let mut prev = None;
    for c in 0..num_contexts {
        if filled[c] {
            prev = Some(context_map[c]);
        } else if let Some(p) = prev {
            context_map[c] = p;
        }
    }
    if let Some(first) = filled.iter().position(|&f| f) {
        for c in 0..first {
            context_map[c] = context_map[first];
        }
    }
    let clusters = clusters.iter().map(ClusterCode::new).collect();
    Codes { context_map, clusters }
}

impl Codes {
    /// What the decoder's `Histograms::decode` reads: no LZ77, the context map, ANS with the 64-token alphabet, the
    /// uint configuration and the distributions.
    pub fn write_header(&self, bw: &mut BitWriter) {
        bw.put(0, 1); // no LZ77
        if self.context_map.len() > 1 {
            write_context_map(bw, &self.context_map, self.clusters.len());
        }
        bw.put(0, 1); // ANS, not prefix codes
        bw.put((LOG_ALPHA - 5) as u64, 2);
        for _ in &self.clusters {
            // split exponent 4, 2 bits of the exponent's mantissa in the token, none of the low bits
            bw.put(4, ceil_log2(LOG_ALPHA + 1));
            bw.put(2, ceil_log2(5));
            bw.put(0, ceil_log2(3));
        }
        for c in &self.clusters {
            c.write(bw);
        }
    }

    /// The tokens as a stream: the ANS state the decoder starts from, then for each token the 16 bits its state
    /// takes in (when it does) and the raw bits.
    pub fn write_stream(&self, bw: &mut BitWriter, tokens: &[Token]) {
        const NONE: u32 = 1 << 16;
        let mut words = vec![NONE; tokens.len()];
        let mut state: u32 = ANS_SIGNATURE;
        for (i, tok) in tokens.iter().enumerate().rev() {
            let (sym, _, _) = split_value(tok.val);
            let c = &self.clusters[self.context_map[tok.ctx as usize] as usize];
            if let Form::Single(_) = c.form {
                continue;
            }
            let f = c.dist[sym as usize] as u32;
            debug_assert!(f > 0, "symbol {sym} has no probability");
            if (state as u64) >= ((f as u64) << 20) {
                words[i] = state & 0xffff;
                state >>= 16;
            }
            let l = 32 - (f - 1).leading_zeros();
            let q = ((state as u64 * c.recip[sym as usize]) >> (32 + l)) as u32;
            let r = state - q * f;
            debug_assert_eq!(q, state / f);
            state = (q << 12) + c.inv[(c.inv_start[sym as usize] as u32 + r) as usize] as u32;
        }
        bw.put(state as u64, 32);
        for (i, tok) in tokens.iter().enumerate() {
            if words[i] != NONE {
                bw.put(words[i] as u64, 16);
            }
            let (_, n, bits) = split_value(tok.val);
            if n > 0 {
                bw.put(bits as u64, n);
            }
        }
    }
}

// --- the context map ----------------------------------------------------------------------------------------------

fn move_to_front(map: &[u8]) -> Vec<u8> {
    let mut mtf: Vec<u8> = (0..=255).collect();
    map.iter()
        .map(|&v| {
            let i = mtf.iter().position(|&x| x == v).unwrap();
            mtf.remove(i);
            mtf.insert(0, v);
            i as u8
        })
        .collect()
}

pub fn write_context_map(bw: &mut BitWriter, map: &[u8], num_clusters: usize) {
    if num_clusters == 1 {
        bw.put(1, 1);
        bw.put(0, 2);
        return;
    }
    let bits_per = ceil_log2(num_clusters);
    let simple_cost = 3 + map.len() as u32 * bits_per;
    // The general way: the entries as tokens of a small code of their own, with or without move to front.
    let mut best: Option<BitWriter> = None;
    for mtf in [false, true] {
        let vals: Vec<u8> = if mtf { move_to_front(map) } else { map.to_vec() };
        let toks: Vec<Token> = vals.iter().map(|&v| Token { ctx: 0, val: v as u32 }).collect();
        let codes = build_codes(1, &[&toks]);
        let mut w = BitWriter::new();
        w.put(0, 1); // not simple
        w.put(mtf as u64, 1);
        codes.write_header(&mut w);
        codes.write_stream(&mut w, &toks);
        if best.as_ref().is_none_or(|b| w.bit_len() < b.bit_len()) {
            best = Some(w);
        }
    }
    let best = best.unwrap();
    if bits_per <= 3 && simple_cost <= best.bit_len() as u32 {
        bw.put(1, 1);
        bw.put(bits_per as u64, 2);
        for &v in map {
            bw.put(v as u64, bits_per);
        }
    } else {
        bw.append(&best);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the decoder makes of a token and its raw bits.
    fn join(token: u32, nbits: u32, bits: u32) -> u32 {
        if token < 16 {
            token
        } else {
            let hi = (token & 3) | 4;
            let n = ((token - 16) >> 2) + 2;
            assert_eq!(n, nbits);
            (hi << n) | bits
        }
    }

    #[test]
    fn values_split_into_tokens_and_back() {
        for v in (0..70000u32).chain([1 << 20, u32::MAX >> 1]) {
            let (t, n, b) = split_value(v);
            assert_eq!(join(t, n, b), v);
            if v < 65536 {
                assert!(t < 64, "{v} needs token {t}");
            }
        }
    }

    #[test]
    fn distributions_add_up_to_4096_with_each_symbol_kept() {
        let mut counts = [0u32; ALPHA];
        for (i, c) in counts.iter_mut().enumerate().take(40) {
            *c = 1 + (i as u32 * i as u32) % 97;
        }
        counts[39] = 100_000;
        let code = ClusterCode::new(&counts);
        assert_eq!(code.dist.iter().map(|&d| d as u32).sum::<u32>(), SUM);
        assert!(counts.iter().zip(code.dist.iter()).all(|(&c, &d)| c == 0 || d > 0));
    }

    #[test]
    fn the_inverse_alias_table_covers_every_slot_once() {
        let mut counts = [0u32; ALPHA];
        counts[0] = 700;
        counts[1] = 200;
        counts[5] = 90;
        counts[17] = 9;
        counts[40] = 1;
        let code = ClusterCode::new(&counts);
        let mut seen = vec![false; SUM as usize];
        for &slot in &code.inv {
            assert!(!seen[slot as usize], "slot {slot} used twice");
            seen[slot as usize] = true;
        }
        assert!(seen.iter().all(|&s| s));
    }
}
