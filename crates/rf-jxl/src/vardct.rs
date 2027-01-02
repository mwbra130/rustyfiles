//! The lossy transform: 8x8 DCT blocks of the XYB planes, quantized, and the tokens the coefficients become.
//!
//! Numbers here come from the decoder's way of undoing each step (dequantization with its default weights, the bias
//! it applies to small values, the colour-from-luma terms); the encoder just runs those steps forward.

use std::sync::OnceLock;

use crate::ans::Token;
use crate::modular::{Chan, pack_signed};

/// Blocks per group side (groups are 256 pixels).
pub const GROUP_BLOCKS: usize = 32;

/// How the decoder weighs the coefficients of the 8x8 DCT, X, Y and B (the "distance band" parameters of the
/// default library table).
pub const DCT8_BANDS: [[f32; 6]; 3] = [
    [3150.0, 0.0, -0.4, -0.4, -0.4, -2.0],
    [560.0, 0.0, -0.3, -0.3, -0.3, -0.3],
    [512.0, -2.0, -1.0, 0.0, -1.0, -2.0],
];

/// The low-frequency image's quantization factors, X, Y, B.
pub const LF_QUANT: [f32; 3] = [1.0 / 4096.0, 1.0 / 512.0, 1.0 / 256.0];
/// Where small quantized values land again (X, Y, B), and the pull toward zero of the bigger ones.
const QUANT_BIAS: [f32; 3] = [1.0 - 0.05465007330715401, 1.0 - 0.07005449891748593, 1.0 - 0.049935103337343655];
const QUANT_BIAS_NUM: f32 = 0.145;

pub const COEFF_FREQ_CONTEXT: [usize; 64] = [
    0xBAD, 0, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 22, 24, 26, 28, 30, 30, 32, 32, 34, 34, 36, 36, 38, 38, 40, 40, 42, 42, 44,
    44, 46, 46, 46, 46, 48, 48, 48, 48, 50, 50, 50, 50, 52, 52, 52, 52, 54, 54, 54, 54, 56, 56, 56, 56, 58, 58, 58, 58, 60, 60,
    60, 60,
];

pub const COEFF_NUM_NONZERO_CONTEXT: [usize; 64] = [
    0xBAD, 0, 62, 124, 124, 186, 186, 186, 186, 246, 246, 246, 246, 304, 304, 304, 304, 304, 304, 304, 304, 360, 360, 360, 360,
    360, 360, 360, 360, 360, 360, 360, 360, 412, 412, 412, 412, 412, 412, 412, 412, 412, 412, 412, 412, 412, 412, 412, 412, 412,
    412, 412, 412, 412, 412, 412, 412, 412, 412, 412, 412, 412, 412, 412,
];

const NON_ZERO_BUCKETS: usize = 37;
const ZERO_DENSITY_CONTEXT_COUNT: usize = 458;
/// Block contexts we use: one for Y, one shared by X and B.
pub const NUM_BLOCK_CONTEXTS: usize = 4;
pub const NUM_AC_CONTEXTS: usize = NUM_BLOCK_CONTEXTS * (NON_ZERO_BUCKETS + ZERO_DENSITY_CONTEXT_COUNT);

struct Tables {
    /// The order the 8x8 coefficients are coded in: position k holds the storage index (x * 8 + y).
    order8: Vec<u16>,
    /// The forward DCT matrix: row k is the k-th basis function, scaled so the DC is the mean.
    dct: [[f32; 8]; 8],
    /// The same for the 16x16 DCT: its coding order, matrix and 1 / weights (X, Y, B).
    order16: Vec<u16>,
    dct16: [[f32; 16]; 16],
    weight16: [[f32; 256]; 3],
}

/// 1 / the decoder's weight of each coefficient, from the band parameters (as the decoder reads them: the first value
/// of a channel is the weight of the DC corner, the rest are steps from one band to the next).
pub fn dct8_weights(params: &[[f32; 6]; 3]) -> [[f32; 64]; 3] {
    std::array::from_fn(|c| {
        let w = band_weights(8, &params[c]);
        std::array::from_fn(|i| w[i])
    })
}

/// 1 / weight of each coefficient of an `n` x `n` DCT for one channel: the bands (each the one before times a step) are
/// interpolated by the distance from the DC corner.
fn band_weights(n: usize, params: &[f32]) -> Vec<f32> {
    let mult = |v: f32| if v > 0.0 { 1.0 + v } else { 1.0 / (1.0 - v) };
    let mut bands = [0f32; 17];
    bands[0] = params[0];
    for i in 1..params.len() {
        bands[i] = bands[i - 1] * mult(params[i]);
    }
    let scale = (params.len() - 1) as f32 / (std::f32::consts::SQRT_2 + 1e-6);
    let rcp = scale / (n - 1) as f32;
    let mut weight = vec![0f32; n * n];
    for y in 0..n {
        for x in 0..n {
            let (dx, dy) = (x as f32 * rcp, y as f32 * rcp);
            let d = (dx * dx + dy * dy).sqrt();
            let idx = d.floor();
            let frac = d - idx;
            let idx = idx as usize;
            let (a, b) = (bands[idx], bands[idx + 1]);
            weight[y * n + x] = 1.0 / ((b / a).powf(frac) * a);
        }
    }
    weight
}

/// The decoder's default band parameters for the 16x16 DCT.
const DCT16_BANDS: [[f32; 7]; 3] = [
    [8996.8725711814115328, -1.3000777393353804, -0.49424529824571225, -0.439093774457103443, -0.6350101832695744, -0.90177264050827612, -1.6162099239887414],
    [3191.48366296844234752, -0.67424582104194355, -0.80745813428471001, -0.44925837484843441, -0.35865440981033403, -0.31322389111877305, -0.37615025315725483],
    [1157.50408145487200256, -2.0531423165804414, -1.4, -0.50687130033378396, -0.42708730624733904, -1.4856834539296244, -4.9209142884401604],
];

/// The decoder's natural coefficient order of a square block `side` blocks wide (1 or 2): position k holds the storage
/// index; the first `side * side` are the lowest frequencies, which the low-frequency image carries.
fn natural_order(side: usize) -> Vec<u16> {
    let n = 8 * side;
    let mut order = vec![0u16; n * n];
    let mut cur = side * side;
    for i in 0..n {
        for j in 0..=i {
            let (mut x, mut y) = (j, i - j);
            if i % 2 != 0 {
                std::mem::swap(&mut x, &mut y);
            }
            if x < side && y < side {
                order[y * side + x] = (y * n + x) as u16;
            } else {
                order[cur] = (y * n + x) as u16;
                cur += 1;
            }
        }
    }
    for ir in 1..n {
        let i = n - ir - 1;
        for j in 0..=i {
            let (mut x, mut y) = (n - 1 - (i - j), n - 1 - j);
            if i % 2 != 0 {
                std::mem::swap(&mut x, &mut y);
            }
            order[cur] = (y * n + x) as u16;
            cur += 1;
        }
    }
    order
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| {
        let mut dct = [[0f32; 8]; 8];
        for (k, row) in dct.iter_mut().enumerate() {
            let s = if k == 0 { 1.0 } else { std::f64::consts::SQRT_2 };
            for (n, v) in row.iter_mut().enumerate() {
                *v = (s / 8.0 * ((2 * n + 1) as f64 * k as f64 * std::f64::consts::PI / 16.0).cos()) as f32;
            }
        }
        let mut dct16 = [[0f32; 16]; 16];
        for (k, row) in dct16.iter_mut().enumerate() {
            let s = if k == 0 { 1.0 } else { std::f64::consts::SQRT_2 };
            for (n, v) in row.iter_mut().enumerate() {
                *v = (s / 16.0 * ((2 * n + 1) as f64 * k as f64 * std::f64::consts::PI / 32.0).cos()) as f32;
            }
        }
        let weight16 = std::array::from_fn(|c| {
            let w = band_weights(16, &DCT16_BANDS[c]);
            std::array::from_fn(|i| w[i])
        });
        Tables { dct, order8: natural_order(1), order16: natural_order(2), dct16, weight16 }
    })
}

/// Forward 8x8 DCT of `src` (row `stride`) into `out` (raster order, row = vertical frequency).
#[inline(always)]
fn dct8x8(m: &[[f32; 8]; 8], src: &[f32], stride: usize, out: &mut [f32; 64]) {
    // The basis functions are even or odd around the middle, so a pass needs sums and differences of mirrored inputs
    // and half the multiplications: m[k][7 - n] = (-1)^k m[k][n].
    // columns: t[ky][x] = sum_y m[ky][y] * src[y][x]
    let mut sum = [[0f32; 8]; 4];
    let mut dif = [[0f32; 8]; 4];
    for y in 0..4 {
        let (a, b) = (&src[y * stride..y * stride + 8], &src[(7 - y) * stride..(7 - y) * stride + 8]);
        for x in 0..8 {
            sum[y][x] = a[x] + b[x];
            dif[y][x] = a[x] - b[x];
        }
    }
    let mut t = [[0f32; 8]; 8];
    for ky in 0..8 {
        let v = if ky % 2 == 0 { &sum } else { &dif };
        for x in 0..8 {
            t[ky][x] = m[ky][0] * v[0][x] + m[ky][1] * v[1][x] + m[ky][2] * v[2][x] + m[ky][3] * v[3][x];
        }
    }
    // rows
    for ky in 0..8 {
        let r = &t[ky];
        let s = [r[0] + r[7], r[1] + r[6], r[2] + r[5], r[3] + r[4]];
        let d = [r[0] - r[7], r[1] - r[6], r[2] - r[5], r[3] - r[4]];
        for kx in 0..8 {
            let v = if kx % 2 == 0 { &s } else { &d };
            // the decoder keeps the horizontal frequency as the row of its coefficient array
            out[kx * 8 + ky] = m[kx][0] * v[0] + m[kx][1] * v[1] + m[kx][2] * v[2] + m[kx][3] * v[3];
        }
    }
}


/// Everything that is decided before the coefficients are looked at.
#[derive(Clone, Debug)]
pub struct Quant {
    /// The frame's global scale and the quant a block gets when nothing says otherwise.
    pub global_scale: u32,
    /// The low-frequency image's extra divisor.
    pub quant_lf: u32,
    /// The low-frequency image's factors for X, Y and B as the decoder will have them.
    pub lf_quant: [f32; 3],
    /// 1 / weight of every coefficient, X, Y, B (see `dct8_weights`).
    pub weight: [[f32; 64]; 3],
    /// How much of Y the decoder adds to X and B: [X high freq, B high freq, X low freq, B low freq].
    pub cfl: [f32; 4],
    /// Rounding: values below `round_offset` of a step become zero, the rest round to nearest.
    pub round_offset: f32,
    pub x_qm_scale: u32,
    pub b_qm_scale: u32,
}

/// The quantized picture, block by block.
pub struct Blocks {
    pub bw: usize,
    pub bh: usize,
    /// Low-frequency image in the order the format codes it: Y, X, B.
    pub dc: [Vec<i32>; 3],
    /// AC coefficients, `[block][channel X, Y, B][raster index]`, the DC position holding 0.
    pub ac: Vec<[[i16; 64]; 3]>,
    /// The quant of every block (1 to 256).
    pub quant: Vec<u16>,
    /// What each 8x8 position is: 0 a block of its own, 1 the top left of a 16x16 block, 2 another part of one.
    pub kind: Vec<u8>,
    /// For the positions of kind 1, where their coefficients are in `ac16` (the other entries are `u32::MAX`).
    pub idx16: Vec<u32>,
    /// The coefficients of the 16x16 blocks, `[channel X, Y, B][storage index]`, the lowest four holding 0.
    pub ac16: Vec<Box<[[i16; 256]; 3]>>,
}

impl Blocks {
    /// The block metadata of the blocks `x0..x1` by `y0..y1`, one entry per block that starts there, in raster order:
    /// its transform (0 for 8x8, 4 for 16x16) and quant - 1.
    pub fn meta(&self, x0: usize, y0: usize, x1: usize, y1: usize) -> (Vec<i32>, Vec<i32>) {
        let (mut types, mut quants) = (Vec::new(), Vec::new());
        for y in y0..y1 {
            for x in x0..x1 {
                let i = y * self.bw + x;
                if self.kind[i] != 2 {
                    types.push(if self.kind[i] == 1 { 4 } else { 0 });
                    quants.push(self.quant[i] as i32 - 1);
                }
            }
        }
        (types, quants)
    }
}

#[inline(always)]
fn dequant_value(q: i32, c: usize) -> f32 {
    let qf = q as f32;
    if q.abs() < 2 { qf * QUANT_BIAS[c] } else { qf - QUANT_BIAS_NUM / qf }
}

/// The DCT of every block, X, Y, B. `planes` have `bw * 8` columns.
pub fn analyze(planes: &[Vec<f32>; 3], bw: usize, bh: usize, threads: usize) -> Vec<[[f32; 64]; 3]> {
    let t = tables();
    let stride = bw * 8;
    let mut out = vec![[[0f32; 64]; 3]; bw * bh];
    if bw > 0 {
        let chunks: Vec<&mut [[[f32; 64]; 3]]> = out.chunks_mut(bw).collect();
        crate::par::par_chunks(chunks, threads, |by, row| {
            for (bx, blk) in row.iter_mut().enumerate() {
                for c in 0..3 {
                    dct8x8(&t.dct, &planes[c][by * 8 * stride + bx * 8..], stride, &mut blk[c]);
                }
            }
        });
    }
    out
}

/// Sums over a block's high frequencies of Y*Y, Y*X and Y*B (eight at a time, so the additions do not wait for each
/// other).
fn ac_sums(b: &[[f32; 64]; 3]) -> [f32; 3] {
    let mut acc = [[0f32; 8]; 3];
    for k in (8..64).step_by(8) {
        for l in 0..8 {
            let y = b[1][k + l];
            acc[0][l] += y * y;
            acc[1][l] += y * b[0][k + l];
            acc[2][l] += y * b[2][k + l];
        }
    }
    // the first eight, without the DC
    for l in 1..8 {
        let y = b[1][l];
        acc[0][l] += y * y;
        acc[1][l] += y * b[0][l];
        acc[2][l] += y * b[2][l];
    }
    [acc[0].iter().sum(), acc[1].iter().sum(), acc[2].iter().sum()]
}

/// The best factor of Y to take off X and B, as the decoder can store it: a least squares fit over all blocks of the
/// high frequencies and of the low ones, [X high, B high, X low, B low], and the per-tile high-frequency sums
/// `fit_cfl_tiles` needs, from the same pass over the coefficients. Addition order is the order the two
/// separate passes used, so the results are identical.
pub fn cfl_sums(co: &[[[f32; 64]; 3]], bw: usize, bh: usize) -> ([f32; 4], Vec<[f64; 3]>) {
    let (mut yy, mut yx, mut yb) = (0f64, 0f64, 0f64);
    let (mut dyy, mut dyx, mut dyb) = (0f64, 0f64, 0f64);
    let tw = bw.div_ceil(8);
    let mut sums = vec![[0f64; 3]; tw * bh.div_ceil(8)];
    for by in 0..bh {
        for bx in 0..bw {
            let b = &co[by * bw + bx];
            let p = ac_sums(b);
            yy += p[0] as f64;
            yx += p[1] as f64;
            yb += p[2] as f64;
            let s = &mut sums[(by / 8) * tw + bx / 8];
            for i in 0..3 {
                s[i] += p[i] as f64;
            }
            let y = b[1][0] as f64;
            dyy += y * y;
            dyx += y * b[0][0] as f64;
            dyb += y * b[2][0] as f64;
        }
    }
    let f = |num: f64, den: f64| if den > 1e-12 { (num / den).clamp(-3.9, 3.9) as f32 } else { 0.0 };
    ([f(yx, yy), f(yb, yy), f(dyx, dyy), f(dyb, dyy)], sums)
}

/// Per 64x64 pixel tile, how far (in 84ths) the factor of Y taken off X and B should be from `base`: the least squares
/// fit of the tile's high frequencies, from the sums `cfl_sums` worked out. Returns the tiles' (x, b) offsets, row by row.
pub fn fit_cfl_tiles(sums: &[[f64; 3]], base: [f32; 2]) -> Vec<[i32; 2]> {
    sums.iter()
        .map(|s| {
            if s[0] < 1e-9 {
                return [0, 0];
            }
            let f = |num: f64, base: f32| (((num / s[0]) as f32 - base) * 84.0).round().clamp(-128.0, 127.0) as i32;
            [f(s[1], base[0]), f(s[2], base[1])]
        })
        .collect()
}

/// Forward 16x16 DCT of `src` (row `stride`) into `out`: storage index kx * 16 + ky, as for the 8x8 one.
fn dct16x16(m: &[[f32; 16]; 16], src: &[f32], stride: usize, out: &mut [f32; 256]) {
    let mut sum = [[0f32; 16]; 8];
    let mut dif = [[0f32; 16]; 8];
    for y in 0..8 {
        let (a, b) = (&src[y * stride..y * stride + 16], &src[(15 - y) * stride..(15 - y) * stride + 16]);
        for x in 0..16 {
            sum[y][x] = a[x] + b[x];
            dif[y][x] = a[x] - b[x];
        }
    }
    let mut t = [[0f32; 16]; 16];
    for ky in 0..16 {
        let v = if ky % 2 == 0 { &sum } else { &dif };
        let mk = &m[ky];
        for x in 0..16 {
            let mut s = 0.0;
            for y in 0..8 {
                s += mk[y] * v[y][x];
            }
            t[ky][x] = s;
        }
    }
    for ky in 0..16 {
        let r = &t[ky];
        let mut s = [0f32; 8];
        let mut d = [0f32; 8];
        for n in 0..8 {
            s[n] = r[n] + r[15 - n];
            d[n] = r[n] - r[15 - n];
        }
        for kx in 0..16 {
            let v = if kx % 2 == 0 { &s } else { &d };
            let mk = &m[kx];
            let mut acc = 0.0;
            for n in 0..8 {
                acc += mk[n] * v[n];
            }
            out[kx * 16 + ky] = acc;
        }
    }
}

/// The 2x2 low-frequency values (the entries of the low-frequency image under a 16x16 block) that make the decoder's
/// own conversion give the block's lowest 2x2 coefficients `c` (storage index kx * 16 + ky). Returns [y][x].
fn lf_from_llf(c: &[f32; 256]) -> [[f32; 2]; 2] {
    // the decoder turns two values into a mean and a difference scaled by 0.554469 (the second is not the plain half
    // difference, which makes the low frequencies of the big block match the small blocks' means); this undoes it
    const K: f32 = 1.0 / (2.0 * 0.554469);
    let a = |ky: usize| [c[ky] + c[16 + ky] * K, c[ky] - c[16 + ky] * K]; // over x, for each vertical frequency
    let (a0, a1) = (a(0), a(1));
    let mut l = [[0f32; 2]; 2];
    for x in 0..2 {
        l[0][x] = a0[x] + a1[x] * K;
        l[1][x] = a0[x] - a1[x] * K;
    }
    l
}

/// Quantization of all blocks, `quant` the quant of each. With `big` blocks that are quiet enough are coded as one
/// 16x16 DCT when that looks cheaper.
#[allow(clippy::too_many_arguments)]
pub fn quantize(
    planes: &[Vec<f32>; 3],
    co: &[[[f32; 64]; 3]],
    bw: usize,
    bh: usize,
    quant: &[u16],
    tile_cfl: &[[i32; 2]],
    q: &Quant,
    big: Option<&BigParams>,
    threads: usize,
) -> Blocks {
    let t = tables();
    let tw = bw.div_ceil(8);
    let dm = [
        (1.0f32 / 1.25).powf(q.x_qm_scale as f32 - 2.0),
        1.0,
        (1.0f32 / 1.25).powf(q.b_qm_scale as f32 - 2.0),
    ];
    // 1 / quantization step of each coefficient for a block quant of 1
    let unit = q.global_scale as f32 / 65536.0;
    let mut inv_step1 = [[0f32; 64]; 3];
    let mut step1 = [[0f32; 64]; 3];
    let mut inv_step16 = [[0f32; 256]; 3];
    let mut step16 = [[0f32; 256]; 3];
    for c in 0..3 {
        for k in 0..64 {
            step1[c][k] = q.weight[c][k] * dm[c] / unit;
            inv_step1[c][k] = 1.0 / step1[c][k];
        }
        for k in 0..256 {
            step16[c][k] = t.weight16[c][k] * dm[c] / unit;
            inv_step16[c][k] = 1.0 / step16[c][k];
        }
    }
    // low-frequency steps
    let inv_quant_lf = 65536.0 / (q.global_scale as f32 * q.quant_lf as f32);
    let lf_fac = [q.lf_quant[0] * inv_quant_lf, q.lf_quant[1] * inv_quant_lf, q.lf_quant[2] * inv_quant_lf];

    let round = |v: f32| -> i32 {
        let a = v.abs();
        let r = (a + (1.0 - q.round_offset)) as i32; // a is not negative: truncating is flooring
        if v < 0.0 { -r } else { r }
    };
    // where a quantized luma value lands again (the decoder's bias applied), for the small ones
    let y_lut: Vec<f32> = (0..256).map(|a| dequant_value(a, 1)).collect();
    // the low-frequency values of a block: Y first, X and B are coded relative to it
    let lf_quant_of = |v: [f32; 3]| -> [i32; 3] {
        let qy = (v[1] / lf_fac[1]).round() as i32;
        let y_rec = qy as f32 * lf_fac[1];
        let qx = ((v[0] - y_rec * q.cfl[2]) / lf_fac[0]).round() as i32;
        let qb = ((v[2] - y_rec * q.cfl[3]) / lf_fac[2]).round() as i32;
        [qy, qx, qb]
    };
    // a rough price in bits of coded coefficients
    let price = |v: i16| if v == 0 { 0.0 } else { 6.0 + 2.0 * (15 - v.unsigned_abs().leading_zeros()) as f32 };

    // Two rows of blocks at a time, so that a 16x16 block can be chosen over four 8x8 ones.
    let pairs = crate::par::par_map(bh.div_ceil(2), threads, |pr| {
        let rows = if (2 * pr + 1) < bh { 2 } else { 1 };
        let mut dcs = vec![[0i32; 3]; bw * rows];
        let mut acs = vec![[[0i16; 64]; 3]; bw * rows];
        let mut kinds = vec![0u8; bw * rows];
        let mut bigs: Vec<(usize, Box<[[i16; 256]; 3]>)> = Vec::new();
        let (mut cur_rq, mut scaled_inv, mut scaled_step) = (0f32, [[0f32; 64]; 3], [[0f32; 64]; 3]);
        for r in 0..rows {
            let by = 2 * pr + r;
            for bx in 0..bw {
                let bi = by * bw + bx;
                let o = r * bw + bx;
                let co = &co[bi];
                let rq = quant[bi] as f32;
                if rq != cur_rq {
                    cur_rq = rq;
                    for c in 0..3 {
                        for k in 0..64 {
                            scaled_inv[c][k] = inv_step1[c][k] * rq;
                            scaled_step[c][k] = step1[c][k] / rq;
                        }
                    }
                }
                dcs[o] = lf_quant_of([co[0][0], co[1][0], co[2][0]]);
                // high frequencies
                let mut y_rec_ac = [0f32; 64];
                for k in 1..64 {
                    let qq = round(co[1][k] * scaled_inv[1][k]);
                    acs[o][1][k] = qq.clamp(-32000, 32000) as i16;
                    let a = qq.unsigned_abs() as usize;
                    let dq = if a < 256 { y_lut[a] } else { dequant_value(a as i32, 1) };
                    y_rec_ac[k] = if qq < 0 { -dq } else { dq } * scaled_step[1][k];
                }
                let tile = tile_cfl[(by / 8) * tw + bx / 8];
                let (cx, cb) = (q.cfl[0] + tile[0] as f32 / 84.0, q.cfl[1] + tile[1] as f32 / 84.0);
                for k in 1..64 {
                    let rx = co[0][k] - y_rec_ac[k] * cx;
                    let qq = round(rx * scaled_inv[0][k]);
                    acs[o][0][k] = qq.clamp(-32000, 32000) as i16;
                    let rb = co[2][k] - y_rec_ac[k] * cb;
                    let qq = round(rb * scaled_inv[2][k]);
                    acs[o][2][k] = qq.clamp(-32000, 32000) as i16;
                }
            }
        }
        // 16x16 blocks where the four 8x8 ones are quiet and one big one costs less
        if let (Some(bp), 2) = (big, rows) {
            let by = 2 * pr;
            for bx in (0..bw.saturating_sub(1)).step_by(2) {
                let (o0, o1) = (bx, bw + bx);
                let blocks = [o0, o0 + 1, o1, o1 + 1];
                let (mut nz, mut cost8) = (0usize, 0f32);
                for &o in &blocks {
                    for c in 0..3 {
                        for k in 1..64 {
                            let v = acs[o][c][k];
                            if v != 0 {
                                nz += 1;
                                cost8 += price(v);
                            }
                        }
                    }
                }
                if nz > bp.max_nonzero {
                    continue;
                }
                cost8 += 12.0 * 3.0; // the number-of-nonzeros tokens of the 12 channels of blocks
                let rq16 = quant[by * bw + bx] as f32;
                if (0..4).any(|i| quant[by * bw + bx + (i & 1) + (i >> 1) * bw] as f32 != rq16) {
                    continue;
                }
                let mut c16 = [[0f32; 256]; 3];
                for c in 0..3 {
                    dct16x16(&t.dct16, &planes[c][by * 8 * bw * 8 + bx * 8..], bw * 8, &mut c16[c]);
                }
                // low frequencies: the 2x2 entries that stand for the block's lowest coefficients
                let lf: [[[f32; 2]; 2]; 3] = std::array::from_fn(|c| lf_from_llf(&c16[c]));
                // high frequencies
                let mut a16 = Box::new([[0i16; 256]; 3]);
                let mut y_rec = [0f32; 256];
                let order = &t.order16;
                for &k in &order[4..] {
                    let k = k as usize;
                    let qq = round(c16[1][k] * inv_step16[1][k] * rq16);
                    a16[1][k] = qq.clamp(-32000, 32000) as i16;
                    let a = qq.unsigned_abs() as usize;
                    let dq = if a < 256 { y_lut[a] } else { dequant_value(a as i32, 1) };
                    y_rec[k] = if qq < 0 { -dq } else { dq } * step16[1][k] / rq16;
                }
                let tile = tile_cfl[(by / 8) * tw + bx / 8];
                let (cx, cb) = (q.cfl[0] + tile[0] as f32 / 84.0, q.cfl[1] + tile[1] as f32 / 84.0);
                let (mut nz16, mut cost16) = (0usize, 0f32);
                for &k in &order[4..] {
                    let k = k as usize;
                    let qx = round((c16[0][k] - y_rec[k] * cx) * inv_step16[0][k] * rq16);
                    a16[0][k] = qx.clamp(-32000, 32000) as i16;
                    let qb = round((c16[2][k] - y_rec[k] * cb) * inv_step16[2][k] * rq16);
                    a16[2][k] = qb.clamp(-32000, 32000) as i16;
                    for c in 0..3 {
                        if a16[c][k] != 0 {
                            nz16 += 1;
                            cost16 += price(a16[c][k]);
                        }
                    }
                }
                let _ = nz16;
                cost16 += 3.0 * 3.0;
                if cost16 * bp.bias >= cost8 {
                    continue;
                }
                // take it: the low-frequency entries of the four positions, the coefficients with the first one
                for (i, &o) in blocks.iter().enumerate() {
                    let (yy, xx) = (i >> 1, i & 1);
                    dcs[o] = lf_quant_of([lf[0][yy][xx], lf[1][yy][xx], lf[2][yy][xx]]);
                    kinds[o] = 2;
                    acs[o] = [[0; 64]; 3];
                }
                kinds[o0] = 1;
                bigs.push((bx, a16));
            }
        }
        (dcs, acs, kinds, bigs)
    });
    let mut dc = [Vec::with_capacity(bw * bh), Vec::with_capacity(bw * bh), Vec::with_capacity(bw * bh)];
    let mut ac = Vec::with_capacity(bw * bh);
    let mut kind = Vec::with_capacity(bw * bh);
    let mut idx16 = vec![u32::MAX; bw * bh];
    let mut ac16 = Vec::new();
    for (pr, (d, a, k, bigs)) in pairs.into_iter().enumerate() {
        for v in d {
            for c in 0..3 {
                dc[c].push(v[c]);
            }
        }
        ac.extend(a);
        kind.extend(k);
        for (bx, blk) in bigs {
            idx16[2 * pr * bw + bx] = ac16.len() as u32;
            ac16.push(blk);
        }
    }
    Blocks { bw, bh, dc, ac, quant: quant.to_vec(), kind, idx16, ac16 }
}

/// When to take a 16x16 block instead of four 8x8 ones.
#[derive(Clone, Copy, Debug)]
pub struct BigParams {
    /// Only where the four 8x8 blocks have at most this many nonzero coefficients.
    pub max_nonzero: usize,
    /// The big block must cost less than the small ones divided by this.
    pub bias: f32,
}

/// The three channels of the low-frequency image, coded in the order Y, X, B.
/// Only the blocks `x0..x1` by `y0..y1` (a low-frequency group).
pub fn dc_channels(b: &Blocks, x0: usize, y0: usize, x1: usize, y1: usize) -> Vec<Chan> {
    b.dc
        .iter()
        .map(|d| {
            let mut data = Vec::with_capacity((x1 - x0) * (y1 - y0));
            for y in y0..y1 {
                data.extend_from_slice(&d[y * b.bw + x0..y * b.bw + x1]);
            }
            Chan { w: x1 - x0, h: y1 - y0, data }
        })
        .collect()
}

fn nonzero_bucket(n: usize) -> usize {
    if n < 8 {
        n
    } else if n < 64 {
        4 + n / 2
    } else {
        36
    }
}

/// The tokens of one 256x256 group's coefficients, `gx`, `gy` its place in groups.
pub fn group_tokens(b: &Blocks, gx: usize, gy: usize, out: &mut Vec<Token>) {
    let t = tables();
    let x0 = gx * GROUP_BLOCKS;
    let y0 = gy * GROUP_BLOCKS;
    let x1 = (x0 + GROUP_BLOCKS).min(b.bw);
    let y1 = (y0 + GROUP_BLOCKS).min(b.bh);
    // the number of nonzero coefficients (in blocks' worth) of the block above and to the left, per channel
    let mut nz_row = [[0u8; GROUP_BLOCKS]; 3];
    for by in y0..y1 {
        for bx in x0..x1 {
            let bi = by * b.bw + bx;
            let kind = b.kind[bi];
            if kind == 2 {
                continue;
            }
            let (lx, ly) = (bx - x0, by - y0);
            for c in [1usize, 0, 2] {
                let predicted = if lx == 0 {
                    if ly == 0 { 32 } else { nz_row[c][0] as usize }
                } else if ly == 0 {
                    nz_row[c][lx - 1] as usize
                } else {
                    (nz_row[c][lx] as usize + nz_row[c][lx - 1] as usize).div_ceil(2)
                };
                let block_ctx = (if c == 1 { 0 } else { 1 }) + 2 * (kind as usize);
                // the coefficients in coding order, the number of the first coded one, and the size in blocks (log2)
                let (co, order, first, log_blocks): (&[i16], &[u16], usize, usize) = if kind == 1 {
                    (&b.ac16[b.idx16[bi] as usize][c], &t.order16, 4, 2)
                } else {
                    (&b.ac[bi][c], &t.order8, 1, 0)
                };
                let n = order.len();
                let nz = co.iter().filter(|&&v| v != 0).count();
                out.push(Token { ctx: (nonzero_bucket(predicted) * NUM_BLOCK_CONTEXTS + block_ctx) as u32, val: nz as u32 });
                let covered = 1 << (log_blocks / 2);
                let stored = nz.div_ceil(1 << log_blocks) as u8;
                for e in &mut nz_row[c][lx..lx + covered] {
                    *e = stored;
                }
                if nz == 0 {
                    continue;
                }
                let hist_off = NUM_BLOCK_CONTEXTS * NON_ZERO_BUCKETS + ZERO_DENSITY_CONTEXT_COUNT * block_ctx;
                let mut prev = if nz > n / 16 { 0 } else { 1 };
                let mut left = nz;
                for k in first..n {
                    let v = co[order[k] as usize] as i32;
                    let ctx = hist_off + COEFF_NUM_NONZERO_CONTEXT[((left - 1) >> log_blocks) + 1] + COEFF_FREQ_CONTEXT[k >> log_blocks] + prev;
                    out.push(Token { ctx: ctx as u32, val: pack_signed(v) });
                    if v == 0 {
                        prev = 0;
                    } else {
                        left -= 1;
                        if left == 0 {
                            break;
                        }
                        prev = 1;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order_matches_the_decoders() {
        let t = tables();
        let head = [0u16, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7];
        assert_eq!(&t.order8[..head.len()], &head);
        let tail = [58u16, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63];
        assert_eq!(&t.order8[48..], &tail);
    }
}
