//! Kareyi istenen boyuta ölçekleyerek BGRA'ya çevirir (CPU, satırlar paralel). Parlaklık çift
//! doğrusal, renk en yakın örnekle; BT.601/709/2020, sınırlı/tam aralık, 8–16 bit.

use filmcraft_color::{Matrix, Range};
use rayon::prelude::*;

use crate::source::{Frame, Planes};

struct Coeffs {
    y_off: f32,
    y_scale: f32,
    c_off: f32,
    c_scale: f32,
    rv: f32,
    gu: f32,
    gv: f32,
    bu: f32,
}

fn coeffs(frame: &Frame, bits: u32) -> Coeffs {
    let (kr, kb) = match frame.color.matrix {
        Matrix::Bt601 => Matrix::Bt601.kr_kb(),
        Matrix::Bt709 => Matrix::Bt709.kr_kb(),
        Matrix::Bt2020Ncl => Matrix::Bt2020Ncl.kr_kb(),
    };
    let kg = 1.0 - kr - kb;
    let max = ((1u32 << bits.clamp(8, 16)) - 1) as f32;
    let unit = (1u32 << bits.clamp(8, 16).saturating_sub(8)) as f32 / max;
    let (y_off, y_scale, c_off, c_scale) = match frame.color.range {
        Range::Limited => (16.0 * unit, 1.0 / (219.0 * unit), 128.0 * unit, 1.0 / (224.0 * unit)),
        Range::Full => (0.0, 1.0, 128.0 * unit, 1.0),
    };
    Coeffs { y_off, y_scale, c_off, c_scale, rv: 2.0 * (1.0 - kr), gu: -2.0 * kb * (1.0 - kb) / kg, gv: -2.0 * kr * (1.0 - kr) / kg, bu: 2.0 * (1.0 - kb) }
}

#[inline]
fn u8c(v: f32) -> u8 {
    (v * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

/// Düzlemden normalleştirilmiş örnek okuyucu (boyutlar önceden doğrulanır).
trait Plane: Sync {
    fn len(&self) -> usize;
    fn at(&self, i: usize) -> f32;
}

struct P8<'a>(&'a [u8]);
struct P16<'a>(&'a [u16], f32);

impl Plane for P8<'_> {
    fn len(&self) -> usize {
        self.0.len()
    }
    #[inline(always)]
    fn at(&self, i: usize) -> f32 {
        // SAFETY: çağıran `i < len` olduğunu doğruladı
        unsafe { *self.0.get_unchecked(i) as f32 * (1.0 / 255.0) }
    }
}

impl Plane for P16<'_> {
    fn len(&self) -> usize {
        self.0.len()
    }
    #[inline(always)]
    fn at(&self, i: usize) -> f32 {
        // SAFETY: çağıran `i < len` olduğunu doğruladı
        unsafe { *self.0.get_unchecked(i) as f32 * self.1 }
    }
}

#[allow(clippy::too_many_arguments)]
fn yuv<P: Plane>(frame: &Frame, y: &P, u: &P, v: &P, shifts: (u32, u32), c: &Coeffs, w: u32, h: u32) -> Vec<u8> {
    let (fw, fh) = (frame.width as usize, frame.height as usize);
    let (sx, sy) = shifts;
    let (cw, ch) = ((fw + (1 << sx) - 1) >> sx, (fh + (1 << sy) - 1) >> sy);
    let mut out = vec![0u8; (w * h * 4) as usize];
    if fw == 0 || fh == 0 || y.len() < fw * fh || u.len() < cw * ch || v.len() < cw * ch {
        return out;
    }
    if w as usize == fw && h as usize == fh {
        // native size: the bilinear maths lands on the source pixel, so read it directly
        out.par_chunks_mut((w * 4) as usize).enumerate().for_each(|(oy, row)| {
            let crow = (oy >> sy).min(ch - 1) * cw;
            for (ox, px) in row.chunks_exact_mut(4).enumerate() {
                let cx = (ox >> sx).min(cw - 1);
                let luma = (y.at(oy * fw + ox) - c.y_off) * c.y_scale;
                let cb = (u.at(crow + cx) - c.c_off) * c.c_scale;
                let cr = (v.at(crow + cx) - c.c_off) * c.c_scale;
                px[0] = u8c(luma + c.bu * cb);
                px[1] = u8c(luma + c.gu * cb + c.gv * cr);
                px[2] = u8c(luma + c.rv * cr);
                px[3] = 255;
            }
        });
        return out;
    }
    let (kx, ky) = (fw as f32 / w as f32, fh as f32 / h as f32);
    // sütun başına: (x0, x1, ağırlık, renk sütunu)
    let cols: Vec<(usize, usize, f32, usize)> = (0..w as usize)
        .map(|ox| {
            let fx = ((ox as f32 + 0.5) * kx - 0.5).clamp(0.0, (fw - 1) as f32);
            let x0 = fx as usize;
            let cx = ((((ox as f32 + 0.5) * kx) as usize).min(fw - 1)) >> sx;
            (x0, (x0 + 1).min(fw - 1), fx - x0 as f32, cx.min(cw - 1))
        })
        .collect();
    out.par_chunks_mut((w * 4) as usize).enumerate().for_each(|(oy, row)| {
        let fy = ((oy as f32 + 0.5) * ky - 0.5).clamp(0.0, (fh - 1) as f32);
        let y0 = fy as usize;
        let (r0, r1) = (y0 * fw, (y0 + 1).min(fh - 1) * fw);
        let ty = fy - y0 as f32;
        let crow = (((((oy as f32 + 0.5) * ky) as usize).min(fh - 1)) >> sy).min(ch - 1) * cw;
        for (px, &(x0, x1, tx, cx)) in row.chunks_exact_mut(4).zip(cols.iter()) {
            let top = y.at(r0 + x0) + (y.at(r0 + x1) - y.at(r0 + x0)) * tx;
            let bot = y.at(r1 + x0) + (y.at(r1 + x1) - y.at(r1 + x0)) * tx;
            let luma = (top + (bot - top) * ty - c.y_off) * c.y_scale;
            let cb = (u.at(crow + cx) - c.c_off) * c.c_scale;
            let cr = (v.at(crow + cx) - c.c_off) * c.c_scale;
            px[0] = u8c(luma + c.bu * cb);
            px[1] = u8c(luma + c.gu * cb + c.gv * cr);
            px[2] = u8c(luma + c.rv * cr);
            px[3] = 255;
        }
    });
    out
}

/// `frame`'i `w`×`h` BGRA'ya çevirir (en-boy oranını çağıran korur).
pub fn to_bgra(frame: &Frame, w: u32, h: u32) -> Vec<u8> {
    let (w, h) = (w.max(1), h.max(1));
    // Shrinking: the converter below reads the 2×2 source pixels nearest to each output pixel, so
    // past half size it skips rows and columns, and above it beats against fine detail (thin lines
    // broke up and shimmered; a phone video in a 1440p screen's window is shown at 0.58). So a
    // frame larger than the window is converted at its own size and a resampling filter that
    // weighs every source pixel shrinks it.
    let (iw, ih) = (frame.width.max(w), frame.height.max(h));
    if (iw, ih) != (w, h) {
        if let Some(small) = shrink(&convert(frame, iw, ih), (iw, ih), (w, h)) {
            return small;
        }
    }
    convert(frame, w, h)
}

/// `bgra` (`from` pixels) resampled to `to`, every source pixel weighed in.
fn shrink(bgra: &[u8], from: (u32, u32), to: (u32, u32)) -> Option<Vec<u8>> {
    use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer, images};
    let src = images::ImageRef::new(from.0, from.1, bgra, PixelType::U8x4).ok()?;
    let mut dst = images::Image::new(to.0, to.1, PixelType::U8x4);
    let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::CatmullRom)).use_alpha(false);
    Resizer::new().resize(&src, &mut dst, &options).ok()?;
    Some(dst.into_vec())
}

fn convert(frame: &Frame, w: u32, h: u32) -> Vec<u8> {
    match &frame.planes {
        Planes::Yuv8 { planes, chroma, .. } => {
            let c = coeffs(frame, 8);
            yuv(frame, &P8(&planes[0]), &P8(&planes[1]), &P8(&planes[2]), chroma.shifts(), &c, w, h)
        }
        Planes::Yuv16 { planes, chroma, bits, .. } => {
            let c = coeffs(frame, *bits);
            let k = 1.0 / ((1u32 << (*bits).clamp(8, 16)) - 1) as f32;
            yuv(frame, &P16(&planes[0], k), &P16(&planes[1], k), &P16(&planes[2], k), chroma.shifts(), &c, w, h)
        }
        Planes::Rgba8(d) => rgba(frame, w, h, d.len(), |i| [d[i] as f32 / 255.0, d[i + 1] as f32 / 255.0, d[i + 2] as f32 / 255.0]),
        Planes::RgbaF32(d) => rgba(frame, w, h, d.len(), |i| {
            let a = d[i + 3].max(1e-5);
            [(d[i] / a).max(0.0).powf(1.0 / 2.2), (d[i + 1] / a).max(0.0).powf(1.0 / 2.2), (d[i + 2] / a).max(0.0).powf(1.0 / 2.2)]
        }),
    }
}

fn rgba(frame: &Frame, w: u32, h: u32, len: usize, at: impl Fn(usize) -> [f32; 3] + Sync) -> Vec<u8> {
    let (fw, fh) = (frame.width as usize, frame.height as usize);
    let mut out = vec![0u8; (w * h * 4) as usize];
    // (a frame that says one size and holds fewer pixels than that: blank, the way the YUV path answers, not a panic)
    if fw == 0 || fh == 0 || len < fw * fh * 4 {
        return out;
    }
    out.par_chunks_mut((w * 4) as usize).enumerate().for_each(|(oy, row)| {
        let sy = (((oy as f32 + 0.5) * fh as f32 / h as f32) as usize).min(fh - 1);
        for ox in 0..w as usize {
            let sx = (((ox as f32 + 0.5) * fw as f32 / w as f32) as usize).min(fw - 1);
            let [r, g, b] = at((sy * fw + sx) * 4);
            let o = ox * 4;
            row[o] = u8c(b);
            row[o + 1] = u8c(g);
            row[o + 2] = u8c(r);
            row[o + 3] = 255;
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    /// A 4:2:0 frame of one pixel wide black and white columns.
    fn stripes(w: u32, h: u32) -> Frame {
        let mut f = Frame::yuv420_solid(w, h, 16, 128, 128);
        if let Planes::Yuv8 { planes, .. } = &mut f.planes {
            planes[0] = Arc::new((0..w * h).map(|i| if i % w % 2 == 0 { 16 } else { 235 }).collect());
        }
        f
    }

    #[test]
    fn shrinking_averages_thin_lines_to_grey() {
        // 0.375×: the columns are finer than the output's pixels, so every output pixel is an even
        // mix of black and white (the 2×2 reads alone gave bands from black to white)
        let out = to_bgra(&stripes(400, 200), 150, 75);
        let row = &out[(37 * 150 * 4)..(38 * 150 * 4)];
        let (lo, hi) = row.chunks_exact(4).skip(2).take(146).fold((255u8, 0u8), |(lo, hi), p| (lo.min(p[1]), hi.max(p[1])));
        assert!(hi - lo < 24, "uneven grey: {lo}..{hi}");
        assert!((100..156).contains(&lo), "not mid grey: {lo}");
    }

    #[test]
    fn an_rgba_frame_shorter_than_it_says_is_blank_not_a_panic() {
        let mut f = Frame::yuv420_solid(4, 4, 16, 128, 128);
        f.planes = Planes::Rgba8(Arc::new(vec![255; 8]));
        assert_eq!(to_bgra(&f, 4, 4), vec![0; 64]);
        f.planes = Planes::RgbaF32(Arc::new(vec![1.0; 8]));
        assert_eq!(to_bgra(&f, 4, 4), vec![0; 64]);
        f.height = 0;
        f.planes = Planes::Rgba8(Arc::new(Vec::new()));
        assert_eq!(to_bgra(&f, 4, 4), vec![0; 64]);
    }

    #[test]
    fn same_size_and_larger_keep_every_column() {
        let out = to_bgra(&stripes(64, 8), 64, 8);
        assert!(out[1] < 10 && out[5] > 245, "{} {}", out[1], out[5]);
        assert_eq!(to_bgra(&stripes(64, 8), 128, 16).len(), 128 * 16 * 4);
    }
}
