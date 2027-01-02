//! From 8-bit sRGB to the XYB colour space JPEG XL codes lossy pictures in: a mix of the linear light into three
//! cone-like responses, a cube root (with a small bias so black is not infinitely steep), then X = (L - M) / 2,
//! Y = (L + M) / 2 and B = S.
//!
//! The mix is the inverse of the decoder's default matrix, which is how the format defines it.

use std::sync::OnceLock;

/// The decoder's default "opsin inverse" matrix: XYB's linear cone values back to linear RGB.
const INVERSE: [f64; 9] = [
    11.031566901960783,
    -9.866943921568629,
    -0.16462299647058826,
    -3.254147380392157,
    4.418770392156863,
    -0.16462299647058826,
    -3.6588512862745097,
    2.7129230470588235,
    1.9459282392156863,
];
const BIAS: f32 = 0.0037930732552754493;

struct Tables {
    /// sRGB byte to linear light.
    lin: [f32; 256],
    /// Linear RGB to the cone values (the inverse matrix, inverted).
    mat: [f32; 9],
    bias_cbrt: f32,
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| {
        let mut lin = [0f32; 256];
        for (i, v) in lin.iter_mut().enumerate() {
            let c = i as f64 / 255.0;
            *v = (if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }) as f32;
        }
        let m = &INVERSE;
        let det = m[0] * (m[4] * m[8] - m[5] * m[7]) - m[1] * (m[3] * m[8] - m[5] * m[6]) + m[2] * (m[3] * m[7] - m[4] * m[6]);
        let inv = [
            (m[4] * m[8] - m[5] * m[7]) / det,
            (m[2] * m[7] - m[1] * m[8]) / det,
            (m[1] * m[5] - m[2] * m[4]) / det,
            (m[5] * m[6] - m[3] * m[8]) / det,
            (m[0] * m[8] - m[2] * m[6]) / det,
            (m[2] * m[3] - m[0] * m[5]) / det,
            (m[3] * m[7] - m[4] * m[6]) / det,
            (m[1] * m[6] - m[0] * m[7]) / det,
            (m[0] * m[4] - m[1] * m[3]) / det,
        ];
        Tables { lin, mat: inv.map(|v| v as f32), bias_cbrt: BIAS.cbrt() }
    })
}

/// Cube root to a relative error of about 1e-6: a guess from the exponent bits, then Newton steps. The reference the
/// table below is made with and tested against.
fn cbrt_newton(x: f32) -> f32 {
    let bits = x.to_bits();
    let mut y = f32::from_bits(bits / 3 + 0x2a51_4c00);
    // y = (2y + x / y^2) / 3
    y = (2.0 * y + x / (y * y)) * (1.0 / 3.0);
    y = (2.0 * y + x / (y * y)) * (1.0 / 3.0);
    y = (2.0 * y + x / (y * y)) * (1.0 / 3.0);
    y
}

/// The cube root table: 256 steps per power of two from 2^-9 up to 2^3, read with linear interpolation.
const CBRT_BASE: u32 = 0x3b00_0000; // 2^-9
const CBRT_STEPS: usize = 12 * 256;

fn cbrt_table() -> &'static [f32] {
    static T: OnceLock<Vec<f32>> = OnceLock::new();
    T.get_or_init(|| (0..=CBRT_STEPS + 1).map(|i| cbrt_newton(f32::from_bits(CBRT_BASE + ((i as u32) << 15)))).collect())
}

/// Cube root for 2^-9 <= x < 2^3 (inputs here are never below the 0.0038 bias), to about 1e-6.
#[inline(always)]
fn cbrt_fast(t: &[f32], x: f32) -> f32 {
    let d = x.to_bits().wrapping_sub(CBRT_BASE);
    let i = ((d >> 15) as usize).min(CBRT_STEPS - 1);
    let frac = (d & 0x7fff) as f32 * (1.0 / 32768.0);
    let a = t[i];
    a + (t[i + 1] - a) * frac
}
/// Rows `y0..y1` of the picture in XYB, `pw` floats per row, the columns past `w` repeating the last pixel.
fn convert_rows(rgba: &[u8], w: usize, pw: usize, y0: usize, y1: usize, planes: [&mut [f32]; 3]) {
    let t = tables();
    let mut planes = planes;
    let [m0, m1, m2, m3, m4, m5, m6, m7, m8] = t.mat;
    let off = t.bias_cbrt.abs();
    let ct = cbrt_table();
    for y in y0..y1 {
        let src = &rgba[y * w * 4..(y + 1) * w * 4];
        let base = (y - y0) * pw;
        let [px, py, pb] = &mut planes;
        let (px, py, pb) = (&mut px[base..base + pw], &mut py[base..base + pw], &mut pb[base..base + pw]);
        for x in 0..w {
            let r = t.lin[src[x * 4] as usize];
            let g = t.lin[src[x * 4 + 1] as usize];
            let b = t.lin[src[x * 4 + 2] as usize];
            let lc = cbrt_fast(ct, m0 * r + m1 * g + m2 * b + BIAS) - off;
            let mc = cbrt_fast(ct, m3 * r + m4 * g + m5 * b + BIAS) - off;
            let sc = cbrt_fast(ct, m6 * r + m7 * g + m8 * b + BIAS) - off;
            px[x] = (lc - mc) * 0.5;
            py[x] = (lc + mc) * 0.5;
            pb[x] = sc;
        }
        for x in w..pw {
            px[x] = px[w - 1];
            py[x] = py[w - 1];
            pb[x] = pb[w - 1];
        }
    }
}

/// The picture as three planes (X, Y, B), `pw` floats per row, the rows past `h` and the columns past `w` filled by
/// repeating the edge up to `pw` x `ph`. `rgba` has 4 bytes per pixel.
pub fn to_xyb(rgba: &[u8], w: usize, h: usize, pw: usize, ph: usize, threads: usize) -> [Vec<f32>; 3] {
    const BAND: usize = 32;
    let mut planes = [vec![0f32; pw * ph], vec![0f32; pw * ph], vec![0f32; pw * ph]];
    if pw > 0 && h > 0 {
        let bands = h.div_ceil(BAND);
        let [p0, p1, p2] = &mut planes;
        let chunks: Vec<[&mut [f32]; 3]> = p0
            .chunks_mut(BAND * pw)
            .zip(p1.chunks_mut(BAND * pw))
            .zip(p2.chunks_mut(BAND * pw))
            .take(bands)
            .map(|((a, b), c)| [a, b, c])
            .collect();
        crate::par::par_chunks(chunks, threads, |i, chunk| {
            let (y0, y1) = (i * BAND, ((i + 1) * BAND).min(h).min(ph));
            let n = (y1 - y0) * pw;
            let [a, b, c] = chunk;
            convert_rows(rgba, w, pw, y0, y1, [&mut a[..n], &mut b[..n], &mut c[..n]]);
        });
    }
    for p in planes.iter_mut() {
        for y in if h == 0 { ph..ph } else { h..ph } {
            p.copy_within((h - 1) * pw..h * pw, y * pw);
        }
    }
    planes
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cube_root_is_close_enough() {
        for i in 0..2000 {
            let x = 0.0035 + i as f32 * 0.0006;
            let (a, b) = (cbrt_fast(cbrt_table(), x), x.cbrt());
            assert!((a - b).abs() < 2e-6, "{x}: {a} against {b}");
        }
    }

    #[test]
    fn grey_has_no_colour_in_it() {
        // a grey pixel has equal cone responses: X is zero, B follows Y
        let px = [128u8, 128, 128, 255];
        let p = to_xyb(&px, 1, 1, 8, 8, 1);
        assert!(p[0][0].abs() < 1e-4, "X {}", p[0][0]);
        assert!((p[1][0] - p[2][0]).abs() < 1e-3, "Y {} B {}", p[1][0], p[2][0]);
        // and the padding repeats the pixel
        assert_eq!(p[1][63], p[1][0]);
    }
}
