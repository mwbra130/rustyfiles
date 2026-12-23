//! The New Year's decorations: a cap of snow resting on the top edge of each Dock island's glass, and frost in the corners of the search fields.
//!
//! WHAT IT COSTS. Nothing moves: both are drawn in the frames the views draw anyway, from numbers that depend only on the shape they
//! sit on, so no frame is asked for and no timer runs. A view that grows (the middle island under the pointer) redraws its snow with
//! the same pattern, anchored at the island's centre, so the snow does not crawl while the island widens.
//!
//! WHEN. Settings > General > Seasonal > "New Year's decorations" (`seasonal_decor`, off by default and offered by a notice strip), and only while [`SEASON`] holds today. The season
//! is a flag in the code: an update sets it for the next season, and its
//! last day ends it by itself in a copy that is never updated.

use gpui::*;

use crate::settings::{Settings, SnowConfig};

/// A season of decorations: its first and its last day (year, month, day), both included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Season {
    pub first: (i32, u32, u32),
    pub last: (i32, u32, u32),
}

impl Season {
    /// Whether `date` is one of the season's days.
    pub fn holds(&self, date: chrono::NaiveDate) -> bool {
        let day = |(y, m, d): (i32, u32, u32)| chrono::NaiveDate::from_ymd_opt(y, m, d);
        matches!((day(self.first), day(self.last)), (Some(a), Some(b)) if a <= date && date <= b)
    }
}

/// THE FLAG: the season an update turned on, or `None`. Set it for the next one in the update that should bring it.
pub const SEASON: Option<Season> = Some(Season { first: (2026, 12, 10), last: (2027, 1, 7) });

/// The season that holds today, if any.
pub fn season_now() -> Option<Season> {
    SEASON.filter(|s| s.holds(chrono::Local::now().date_naive()))
}

/// Whether the decorations are drawn now: the switch is on and a season holds today.
pub fn on(cx: &App) -> bool {
    cx.try_global::<Settings>().is_some_and(|s| s.seasonal_decor) && season_now().is_some()
}

/// Whether the Dock is decorated by these settings: the decorations are on and not kept off the Dock (`seasonal_decor_no_dock`).
pub fn dock_decorated(s: &Settings) -> bool {
    s.seasonal_decor && !s.seasonal_decor_no_dock
}

/// Whether snow falls over the desktop now: its own switch is on and a season holds today. Apart from [`on`]: the resting
/// decorations can stay off while the falling snow is on, and the other way round.
pub fn desktop_snow_on(cx: &App) -> bool {
    cx.try_global::<Settings>().is_some_and(|s| s.seasonal_desktop_snow) && season_now().is_some()
}

/// [`on`] for the Dock and its Start menu: the snow and the frost there can be turned off on their own, while the windows keep theirs.
pub fn on_dock(cx: &App) -> bool {
    cx.try_global::<Settings>().is_some_and(dock_decorated) && season_now().is_some()
}

// ------------------------------------------------------------------------------------------------ snow on the Dock

/// A cap of snow on the top edge of a glass. `glass`: the glass in the element's own coordinates (logical px: x, y, width, height);
/// `None`: the glass is the element itself (a side island's box, which is exactly as big as its glass). `radius`: the glass's corner
/// radius, logical px. `dark`: the glass's tone is dark (the snow's shade under it is lighter there).
pub fn snow_cap(glass: Option<[f32; 4]>, radius: f32, dark: bool) -> AnyElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let (ox, oy) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
            let [gx, gy, gw, gh] = glass.unwrap_or([0.0, 0.0, f32::from(bounds.size.width), f32::from(bounds.size.height)]);
            let Some((top, bottom)) = snow_outline(gw, gh, radius) else { return };
            let at = |p: &(f32, f32), dy: f32| point(px(ox + gx + p.0), px(oy + gy + p.1 + dy));
            // the shade under the snow: the same shape a little lower, bluish grey, so the cap reads on a light glass too
            let shade: Vec<Point<Pixels>> = top.iter().map(|p| at(p, 0.0)).chain(bottom.iter().rev().map(|p| at(p, 1.3))).collect();
            let body: Vec<Point<Pixels>> = top.iter().map(|p| at(p, 0.0)).chain(bottom.iter().rev().map(|p| at(p, 0.0))).collect();
            let shade_colour = if dark { hsla(210. / 360., 0.30, 0.78, 0.32) } else { hsla(212. / 360., 0.32, 0.58, 0.38) };
            if let Some(path) = fill(&shade) {
                window.paint_path(path, shade_colour);
            }
            if let Some(path) = fill(&body) {
                window.paint_path(path, hsla(200. / 360., 0.30, 0.985, if dark { 0.90 } else { 0.96 }));
            }
            // a thin brighter line along the top: light caught by the snow's crest, only where the snow has some depth (over the thin
            // ends at the corners it read as a white outline of the glass)
            let deep = |t: &(f32, f32), b: &(f32, f32)| ((b.0 - t.0).powi(2) + (b.1 - t.1).powi(2)).sqrt() > 1.6;
            let crest: Vec<Point<Pixels>> = top.iter().zip(&bottom).filter(|(t, b)| deep(t, b)).map(|(t, _)| at(t, 0.4)).collect();
            if let Some(path) = stroke(&crest, 0.8) {
                window.paint_path(path, hsla(0., 0., 1., 0.85));
            }
        },
    )
    .absolute()
    .left(px(0.))
    .top(px(0.))
    .size_full()
    .into_any_element()
}

/// The snow's shape on a glass `w` x `h` with corners of `radius` (logical px, the glass's own coordinates): the top line (on the
/// glass's outline, from the left corner over the top to the right corner) and the bottom line (the same points moved inwards by the
/// snow's depth there), left to right. `None` for a glass too small to carry any.
pub fn snow_outline(w: f32, h: f32, radius: f32) -> Option<(Vec<(f32, f32)>, Vec<(f32, f32)>)> {
    if w < 24.0 || h < 12.0 {
        return None;
    }
    let r = radius.clamp(0.0, (w.min(h) / 2.0).max(0.0));
    // the depth at its fullest: about a tenth of the glass's height, never more than 5.5 px (a 48 px island carries ~4 px)
    let depth = (h * 0.09).clamp(2.5, 5.5);
    let centre = w / 2.0;
    let mut top: Vec<(f32, f32)> = Vec::new();
    let mut inward: Vec<(f32, f32)> = Vec::new();
    // The left corner from 205 degrees (a little down its side: snow slides off a steeper slope) to the top (270), the straight top, and
    // the right corner from 270 to 335. Angles in screen terms: y grows downwards.
    let corner = |cx_: f32, a0: f32, a1: f32, top: &mut Vec<(f32, f32)>, inward: &mut Vec<(f32, f32)>| {
        let steps = ((a1 - a0).abs() * r / 2.0).ceil().max(2.0) as usize;
        for k in 0..=steps {
            let a = (a0 + (a1 - a0) * k as f32 / steps as f32).to_radians();
            top.push((cx_ + r * a.cos(), r + r * a.sin()));
            inward.push((-a.cos(), -a.sin()));
        }
    };
    if r > 0.5 {
        corner(r, 205.0, 270.0, &mut top, &mut inward);
    }
    let (x0, x1) = (r, w - r);
    let mut x = x0;
    while x < x1 {
        top.push((x, 0.0));
        inward.push((0.0, 1.0));
        x += 2.0;
    }
    top.push((x1, 0.0));
    inward.push((0.0, 1.0));
    if r > 0.5 {
        corner(w - r, 270.0, 335.0, &mut top, &mut inward);
    }
    // how deep the snow is along its length: lumps measured from the centre (so a widening island keeps its pattern), a few drips, and
    // thinning out over the last stretch at both ends
    let first = top.first().map_or(0.0, |p| p.0);
    let last = top.last().map_or(w, |p| p.0);
    let span = (last - first).max(1.0);
    let bottom = top
        .iter()
        .zip(&inward)
        .map(|(&(x, y), &(nx, ny))| {
            let d = x - centre;
            let lumps = 0.78 + 0.16 * (d * 0.11 + 0.7).sin() + 0.10 * (d * 0.27 + 2.1).sin();
            let drips = drip(d);
            let u = ((x - first) / span).clamp(0.0, 1.0);
            let ends = smoothstep((u / 0.16).min((1.0 - u) / 0.16).clamp(0.0, 1.0));
            let t = (depth * lumps + drips) * ends;
            (x + nx * t, y + ny * t)
        })
        .collect();
    Some((top, bottom))
}

/// Snow along a bar's flat top edge (the one bar: `dock/snow_strip.rs`), drawn in the whole element: flat on the top line, lumps and
/// drips measured from the centre as the islands' caps are, no thinning at the ends (the bar runs off the screen's edges).
pub fn snow_strip(dark: bool) -> AnyElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let (ox, oy) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
            let w = f32::from(bounds.size.width);
            let (top, bottom) = flat_outline(w);
            let at = |p: &(f32, f32), dy: f32| point(px(ox + p.0), px(oy + p.1 + dy));
            let shade: Vec<Point<Pixels>> = top.iter().map(|p| at(p, 0.0)).chain(bottom.iter().rev().map(|p| at(p, 1.3))).collect();
            let body: Vec<Point<Pixels>> = top.iter().map(|p| at(p, 0.0)).chain(bottom.iter().rev().map(|p| at(p, 0.0))).collect();
            let shade_colour = if dark { hsla(210. / 360., 0.30, 0.78, 0.32) } else { hsla(212. / 360., 0.32, 0.58, 0.38) };
            if let Some(path) = fill(&shade) {
                window.paint_path(path, shade_colour);
            }
            if let Some(path) = fill(&body) {
                window.paint_path(path, hsla(200. / 360., 0.30, 0.985, if dark { 0.90 } else { 0.96 }));
            }
            let crest: Vec<Point<Pixels>> = top.iter().map(|p| at(p, 0.4)).collect();
            if let Some(path) = stroke(&crest, 0.8) {
                window.paint_path(path, hsla(0., 0., 1., 0.85));
            }
        },
    )
    .absolute()
    .left(px(0.))
    .top(px(0.))
    .size_full()
    .into_any_element()
}

/// The flat snow's top line (y 0) and bottom line over a width `w`, every 2 px, with the islands' depth, lumps and drips.
pub fn flat_outline(w: f32) -> (Vec<(f32, f32)>, Vec<(f32, f32)>) {
    let depth = 4.0;
    let centre = w / 2.0;
    let mut top = Vec::new();
    let mut x = 0.0;
    while x < w {
        top.push((x, 0.0));
        x += 2.0;
    }
    top.push((w, 0.0));
    let bottom = top
        .iter()
        .map(|&(x, _)| {
            let d = x - centre;
            (x, depth * (0.78 + 0.16 * (d * 0.11 + 0.7).sin() + 0.10 * (d * 0.27 + 2.1).sin()) + drip(d.rem_euclid(420.0) - 210.0))
        })
        .collect();
    (top, bottom)
}

/// A little mound of snow on a square's top edge (the Start button's logo: its two top squares). `x`, `y`, `side`: the square in the
/// parent's coordinates, logical px. Plain shapes, as the squares themselves are: a dome a third of the square high that reaches a hair
/// past its sides, a bluish shade along its foot, and a drip hanging over the edge.
pub fn snow_on_square(x: f32, y: f32, side: f32, dark: bool) -> AnyElement {
    let over = (side * 0.07).max(0.6);
    let rise = (side * 0.32).max(1.6);
    let white = hsla(200. / 360., 0.30, 0.99, 0.97);
    let shade = if dark { hsla(210. / 360., 0.30, 0.78, 0.45) } else { hsla(212. / 360., 0.32, 0.55, 0.55) };
    let drip = (side * 0.16).max(1.0);
    div()
        .absolute()
        .left(px(0.))
        .top(px(0.))
        .size_full()
        // the shade, a hair lower than the dome's foot
        .child(div().absolute().left(px(x - over)).top(px(y - rise + 0.9)).w(px(side + 2.0 * over)).h(px(rise + 0.4)).rounded_t(px(rise)).rounded_b(px(over)).bg(shade))
        .child(div().absolute().left(px(x - over)).top(px(y - rise)).w(px(side + 2.0 * over)).h(px(rise + 0.5)).rounded_t(px(rise)).rounded_b(px(over)).bg(white))
        .child(div().absolute().left(px(x + side * 0.24)).top(px(y)).w(px(drip * 0.8)).h(px(drip)).rounded_b(px(drip * 0.4)).bg(white))
        .child(div().absolute().left(px(x + side * 0.68)).top(px(y)).w(px(drip * 0.6)).h(px(drip * 0.7)).rounded_b(px(drip * 0.3)).bg(white))
        .into_any_element()
}

/// Where the snow hangs a little lower: a soft bump every 37 to 61 px from the centre, at most 2.4 px deep.
fn drip(d: f32) -> f32 {
    const AT: [f32; 8] = [-118.0, -71.0, -34.0, 9.0, 47.0, 96.0, 141.0, 190.0];
    const DEEP: [f32; 8] = [1.6, 2.4, 1.1, 1.9, 2.2, 1.3, 2.0, 1.5];
    AT.iter().zip(DEEP).map(|(&c, deep)| deep * (-((d - c) / 3.2).powi(2)).exp()).sum()
}

fn smoothstep(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

fn fill(points: &[Point<Pixels>]) -> Option<Path> {
    let mut b = PathBuilder::fill();
    b.add_polygon(points, true);
    b.build().ok()
}

fn stroke(points: &[Point<Pixels>], width: f32) -> Option<Path> {
    if points.len() < 2 {
        return None;
    }
    let mut b = PathBuilder::stroke(px(width));
    b.add_polygon(points, false);
    b.build().ok()
}


// ------------------------------------------------------------------------------------------------ snow falling over the desktop

/// One flake at one moment: place (logical px in the desktop), radius and strength (0 to 1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Flake {
    pub x: f32,
    pub y: f32,
    pub r: f32,
    pub a: f32,
}

/// The flakes over a `w` x `h` desktop at `t` seconds, plain Rust and no shader: each flake's path is worked out from its
/// number alone (a fixed hash, as the frost's grains are), so nothing is kept between frames and nothing is allocated but
/// the list itself. Bigger flakes are nearer: they fall faster, sway wider and show stronger. The count follows the area
/// (the amount names the count on 1920x1080) and never passes 320 on one desktop, however big the monitor or the amount.
pub fn flakes(w: f32, h: f32, snow: SnowConfig, t: f32) -> Vec<Flake> {
    if w < 8.0 || h < 8.0 {
        return Vec::new();
    }
    let snow = snow.clamped();
    let count = ((f32::from(snow.amount) * (w * h) / (1920.0 * 1080.0)).round() as usize).clamp(12, 320);
    (0..count)
        .map(|i| {
            // a fixed sequence per flake (xorshift on its number): the same flake keeps its size and its lane
            let mut seed = 0x9E37_79B9u32 ^ (i as u32).wrapping_mul(0x85EB_CA6B);
            let mut next = move || {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                (seed % 10_000) as f32 / 10_000.0
            };
            let lane = next();
            let start = next();
            let depth = next();
            let phase = next() * std::f32::consts::TAU;
            let r = (1.5 + depth * 3.5) * f32::from(snow.size) / 100.0;
            let fall = (26.0 + depth * 46.0) * f32::from(snow.speed) / 100.0;
            // wrapped over a little more than the height, so a flake leaves at the bottom before it is back at the top
            let y = (start * (h + 24.0) + fall * t).rem_euclid(h + 24.0) - 12.0;
            let sway = (t * (0.35 + depth * 0.4) + phase).sin() * (6.0 + depth * 14.0) * f32::from(snow.sway) / 100.0;
            let drift = t * 4.0;
            let x = (lane * (w + 40.0) + sway + drift).rem_euclid(w + 40.0) - 20.0;
            Flake { x, y, r, a: 0.45 + depth * 0.50 }
        })
        .collect()
}

/// The falling snow as one canvas over the wallpaper (the desktop puts it under its icons): white discs with a soft edge
/// faked by a second, larger, fainter disc, no picture and no texture of its own. It takes no clicks.
pub fn falling_snow(snow: SnowConfig, t: f32) -> AnyElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let (ox, oy) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
            let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            for f in flakes(w, h, snow, t) {
                let mut disc = |r: f32, a: f32| {
                    let b = Bounds::new(point(px(ox + f.x - r), px(oy + f.y - r)), size(px(r * 2.0), px(r * 2.0)));
                    window.paint_quad(gpui::fill(b, hsla(205. / 360., 0.25, 0.99, a)).corner_radii(px(r)));
                };
                disc(f.r * 1.9, f.a * 0.16);
                disc(f.r, f.a);
            }
        },
    )
    .absolute()
    .left(px(0.))
    .top(px(0.))
    .size_full()
    .into_any_element()
}

// ------------------------------------------------------------------------------------------------ ice on the search fields

/// Frost on a search field, as rime sits on a cold pane (crystals and cracks were tried first and read as damage): a pale icy sheet from each
/// end and a fine grain of frost over it, dense at the ends and thinning out towards the middle. No lines. Put it as a child of the
/// field (which must be `relative()`); it takes no clicks. `radius`: the field's corner radius.
pub fn frost(radius: f32, dark: bool) -> AnyElement {
    frost_corners(radius, radius, dark)
}

/// [`frost`] with one radius for the top corners and another for the bottom ones, as HyperSearch's band needs.
pub fn frost_corners(top: f32, bottom: f32, dark: bool) -> AnyElement {
    let ice = if dark { hsla(198. / 360., 0.45, 0.86, 0.18) } else { hsla(200. / 360., 0.55, 0.97, 0.75) };
    let sheet = |angle: f32| {
        div()
            .absolute()
            .inset_0()
            .rounded_t(px(top))
            .rounded_b(px(bottom))
            .bg(linear_gradient(angle, linear_color_stop(ice, 0.0), linear_color_stop(ice.opacity(0.0), 0.36)))
    };
    let grain = if dark { hsla(195. / 360., 0.40, 0.95, 1.0) } else { hsla(204. / 360., 0.35, 0.62, 1.0) };
    let strength = if dark { 0.60 } else { 0.50 };
    div()
        .absolute()
        .inset_0()
        .child(sheet(90.))
        .child(sheet(270.))
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let (ox, oy) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
                    let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                    for (x, y, r, a) in grains(w, h, top, bottom) {
                        let mut pts = Vec::with_capacity(6);
                        for k in 0..6 {
                            let t = (k as f32 * 60.0).to_radians();
                            pts.push(point(px(ox + x + t.cos() * r), px(oy + y + t.sin() * r)));
                        }
                        if let Some(path) = fill(&pts) {
                            window.paint_path(path, grain.opacity(strength * a));
                        }
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
        .into_any_element()
}

/// The frost's grains: place (px in the field), radius (px) and strength (0 to 1), the same for the same field every time. Each end
/// gets a patch about two and a half heights deep, densest at the end; grains that would fall outside the rounded corners (`top`
/// and `bottom` their radii) are left out.
pub fn grains(w: f32, h: f32, top: f32, bottom: f32) -> Vec<(f32, f32, f32, f32)> {
    if w < 8.0 || h < 8.0 {
        return Vec::new();
    }
    // a small fixed sequence of numbers between 0 and 1 (no randomness: the frost must not shimmer from frame to frame)
    let mut seed: u32 = 0x9E37_79B9;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        (seed % 10_000) as f32 / 10_000.0
    };
    let depth = (2.5 * h).min(w * 0.45);
    let mut out = Vec::new();
    for end in 0..2 {
        for _ in 0..70 {
            // denser at the end: the distance from it is a random number to a power
            let d = next().powf(2.2) * depth;
            let y = 1.5 + next() * (h - 3.0);
            let x = if end == 0 { d + 1.0 } else { w - d - 1.0 };
            if !in_field(x, y, w, h, top, bottom) {
                continue;
            }
            let fade = 1.0 - d / depth;
            let size = 0.35 + next() * 0.75;
            out.push((x, y, size, fade * (0.35 + 0.65 * next())));
        }
    }
    out
}

/// Whether (`x`, `y`) lies inside a `w` x `h` field with corner radii `top` and `bottom`, a pixel in from the edge.
fn in_field(x: f32, y: f32, w: f32, h: f32, top: f32, bottom: f32) -> bool {
    // the radius never passes half of either side: on a field narrower than two radii `clamp(r, w - r)` has min > max and
    // panics (issue 2306: the shell host died at once with min = 12.8, max = 12.307693 on a thin Dock)
    let r = if y < h / 2.0 { top } else { bottom }.min(h / 2.0).min(w / 2.0);
    let cx_ = x.clamp(r, w - r);
    let cy_ = y.clamp(r, h - r);
    (x - cx_).powi(2) + (y - cy_).powi(2) <= (r - 1.0).max(0.0).powi(2) + 0.01 || (x >= r && x <= w - r && y >= 1.0 && y <= h - 1.0)
}

#[cfg(test)]
mod tests {
    use super::{Season, flakes, snow_outline};
    use crate::settings::SnowConfig;

    #[test]
    fn the_dock_can_be_left_undecorated_while_the_windows_keep_their_frost() {
        // as before the switch: the Dock is decorated whenever the decorations are on
        let mut s = crate::settings::Settings { seasonal_decor: true, ..Default::default() };
        assert!(!s.seasonal_decor_no_dock);
        assert!(super::dock_decorated(&s));
        // "Not on the Dock": the Dock goes plain, the switch for the windows stays as it is
        s.seasonal_decor_no_dock = true;
        assert!(!super::dock_decorated(&s));
        assert!(s.seasonal_decor);
        // with the decorations off nothing is decorated, whatever the Dock's switch says
        s.seasonal_decor = false;
        assert!(!super::dock_decorated(&s));
        s.seasonal_decor_no_dock = false;
        assert!(!super::dock_decorated(&s));
    }

    #[test]
    fn the_falling_snow_falls_wraps_and_stays_in_bounds() {
        let (w, h) = (1920.0, 1080.0);
        let snow = SnowConfig::default();
        let now = flakes(w, h, snow, 10.0);
        assert_eq!(now.len(), 180, "the amount names the count on 1920x1080");
        assert_eq!(flakes(w, h, SnowConfig { amount: 60, ..snow }, 10.0).len(), 60);
        assert_eq!(flakes(w, h, SnowConfig { amount: 320, ..snow }, 10.0).len(), 320);
        assert!(flakes(7680.0, 4320.0, SnowConfig { amount: 320, ..snow }, 0.0).len() <= 320, "capped on a huge monitor");
        assert!(flakes(4.0, 1080.0, snow, 0.0).is_empty());
        for f in &now {
            assert!(f.x >= -20.0 && f.x <= w + 20.0 && f.y >= -12.0 && f.y <= h + 12.0, "{f:?}");
            assert!(f.r >= 1.5 && f.r <= 5.0 && (0.45..=0.95).contains(&f.a), "{f:?}");
        }
        // a second later every flake is lower, or has wrapped to the top; sizes and strengths do not change
        let later = flakes(w, h, snow, 11.0);
        for (a, b) in now.iter().zip(&later) {
            assert_eq!(a.r, b.r);
            assert!(b.y > a.y || b.y < 80.0, "fell or wrapped: {a:?} -> {b:?}");
        }
        // the same moment is the same snow (no randomness between frames)
        assert_eq!(now, flakes(w, h, snow, 10.0));
    }

    #[test]
    fn the_snow_sliders_change_size_speed_and_sway_and_are_cut_to_their_ranges() {
        let (w, h) = (1920.0, 1080.0);
        let snow = SnowConfig::default();
        // size: every radius scales with the setting
        let big = flakes(w, h, SnowConfig { size: 200, ..snow }, 10.0);
        for (a, b) in flakes(w, h, snow, 10.0).iter().zip(&big) {
            assert!((b.r - a.r * 2.0).abs() < 0.001, "{a:?} -> {b:?}");
        }
        // speed: at double speed a flake is where the shipped snow is at double the time
        let fast = flakes(w, h, SnowConfig { speed: 200, sway: 0, ..snow }, 10.0);
        let slow = flakes(w, h, SnowConfig { sway: 0, ..snow }, 20.0);
        for (a, b) in fast.iter().zip(&slow) {
            assert!((a.y - b.y).abs() < 0.01, "{a:?} -> {b:?}");
        }
        // a hand-edited file past every range is cut back, never drawn as asked
        let wild = SnowConfig { amount: 10_000, size: 10_000, speed: 10_000, sway: 10_000 };
        assert_eq!(wild.clamped(), SnowConfig { amount: 320, size: 200, speed: 250, sway: 200 });
        assert_eq!(flakes(w, h, wild, 0.0).len(), 320);
        assert!(flakes(w, h, wild, 0.0).iter().all(|f| f.r <= 10.0));
        let none = SnowConfig { amount: 0, size: 0, speed: 0, sway: 0 };
        assert_eq!(none.clamped(), SnowConfig { amount: 20, size: 50, speed: 25, sway: 0 });
    }

    #[test]
    fn a_field_narrower_than_two_radii_does_not_panic() {
        // issue 2306: radius 12.8 on a field 25.107693 wide
        assert!(super::in_field(12.0, 5.0, 25.107693, 40.0, 12.8, 12.8));
        let _ = super::in_field(1.0, 1.0, 3.0, 3.0, 12.8, 12.8);
    }

    #[test]
    fn a_season_holds_from_its_first_day_to_its_last() {
        let s = Season { first: (2026, 12, 10), last: (2027, 1, 7) };
        let d = |y, m, d| chrono::NaiveDate::from_ymd_opt(y, m, d).unwrap();
        assert!(!s.holds(d(2026, 12, 9)));
        assert!(s.holds(d(2026, 12, 10)));
        assert!(s.holds(d(2026, 12, 31)));
        assert!(s.holds(d(2027, 1, 7)));
        assert!(!s.holds(d(2027, 1, 8)));
        // a copy that is never updated: next winter stays plain until an update sets the next season
        assert!(!s.holds(d(2027, 12, 20)));
        assert!(!Season { first: (2026, 2, 30), last: (2027, 1, 7) }.holds(d(2026, 12, 20)), "a day that does not exist holds nothing");
    }

    #[test]
    fn the_snow_stays_inside_the_glass_and_is_thin() {
        for (w, h, r) in [(600.0, 72.0, 24.0), (300.0, 48.0, 16.0), (40.0, 48.0, 24.0), (900.0, 36.0, 0.0)] {
            let (top, bottom) = snow_outline(w, h, r).expect("a cap");
            assert_eq!(top.len(), bottom.len());
            for (t, b) in top.iter().zip(&bottom) {
                assert!(t.0 >= -0.01 && t.0 <= w + 0.01 && t.1 >= -0.01, "{t:?} outside a {w}x{h} glass");
                assert!(b.1 >= t.1 - 0.01, "the snow's bottom is below its top");
                // (measured from its own top: on the corners the top itself is a little way down the glass's side)
                assert!(((b.0 - t.0).powi(2) + (b.1 - t.1).powi(2)).sqrt() <= 8.0, "never deeper than a few px ({t:?} -> {b:?} on {w}x{h})");
                assert!(b.0 >= -0.01 && b.0 <= w + 0.01);
            }
        }
        assert!(snow_outline(10.0, 48.0, 8.0).is_none(), "a sliver carries none");
    }

    #[test]
    fn the_frost_stays_in_the_field_is_dense_at_the_ends_and_is_the_same_every_time() {
        let (w, h) = (240.0, 32.0);
        let g = super::grains(w, h, 16.0, 16.0);
        assert_eq!(g, super::grains(w, h, 16.0, 16.0), "no shimmer from frame to frame");
        assert!(g.len() > 60);
        let middle = g.iter().filter(|p| p.0 > w * 0.4 && p.0 < w * 0.6).count();
        assert_eq!(middle, 0, "the middle stays clear");
        for (x, y, r, a) in g {
            assert!(x >= 0.0 && x <= w && y >= 0.0 && y <= h && r > 0.0 && (0.0..=1.0).contains(&a));
        }
        assert!(super::grains(4.0, 32.0, 8.0, 8.0).is_empty());
    }

    #[test]
    fn the_frost_keeps_to_corners_rounded_at_the_top_only() {
        // HyperSearch's band: 60 px high, its window's 8 px rounding above, straight below
        let (w, h) = (640.0, 60.0);
        assert!(!super::in_field(1.5, 1.5, w, h, 8.0, 0.0), "outside the rounded top left corner");
        assert!(!super::in_field(w - 1.5, 1.5, w, h, 8.0, 0.0), "outside the rounded top right corner");
        assert!(super::in_field(1.5, h - 1.5, w, h, 8.0, 0.0), "a square bottom corner is frosted to its end");
        assert!(super::in_field(w - 1.5, h - 1.5, w, h, 8.0, 0.0));
        assert!(!super::in_field(1.5, h - 1.5, w, h, 8.0, 8.0), "where it is rounded it is not");
        for (x, y, _, _) in super::grains(w, h, 8.0, 0.0) {
            assert!(super::in_field(x, y, w, h, 8.0, 0.0), "({x}, {y})");
        }
    }

    #[test]
    fn a_widening_island_keeps_its_snow_pattern_around_the_centre() {
        let depth_at_centre = |w: f32| {
            let (top, bottom) = snow_outline(w, 72.0, 24.0).unwrap();
            let i = top.iter().position(|p| (p.0 - w / 2.0).abs() < 1.01).unwrap();
            bottom[i].1 - top[i].1
        };
        assert!((depth_at_centre(600.0) - depth_at_centre(640.0)).abs() < 0.05);
    }
}
