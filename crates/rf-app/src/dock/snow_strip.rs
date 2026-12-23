//! The New Year's snow along the one bar (the owner, 2026-12-12: "on the one bar it should not be island by island, it should be one
//! piece"). While a monitor's merged bar is fully out (`band_backdrop.rs`, the Dock style "One bar" or a maximised window with the merged
//! backdrop), the islands' own glass is handed to the bar and their snow caps are not drawn; a strip as wide as the bar lies on its top
//! edge instead, flat, as snow lies on a long roof.
//!
//! THE WINDOW: a transparent pop-up as wide as the band and a few px high, at the band's top edge, placed right BEHIND the monitor's
//! lowest island (so an island that grows over the bar and its icons stay in front of the snow), transparent to the mouse and left out
//! of every glass's picture of the screen (it lies on the bar's glass, which must not see it). Opened when the bar is out, closed when
//! it starts to go, when the decorations are off or out of season. Nothing moves in it: it is drawn once when it opens.

use gpui::*;
use rf_win::dock::layout::Rect;

use super::host::{self, MonId};
use super::plan;

/// The strip's height in logical px: the snow and its drips (at most about 8 px) with a pixel to spare.
const STRIP_H: f32 = 10.0;

struct Strip {
    mon: MonId,
    handle: AnyWindowHandle,
    hwnd: isize,
    /// The device rectangle it was opened at, and the island it was put behind: when either changes it is opened again.
    rect: Rect,
    behind: isize,
}

#[derive(Default)]
struct Strips(Vec<Strip>);

impl Global for Strips {}

/// One wanted strip: the monitor's dock, the bar's band (device px), whether the bar's tone is dark, and its lowest island.
pub(super) struct Want {
    pub mon: MonId,
    pub band: Rect,
    pub dark: bool,
    pub behind: isize,
}

struct StripView {
    dark: bool,
}

impl Render for StripView {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // (an island places its clicks, its magnification and its region from its left edge: it is not mirrored for a right-to-left
        // language, as a dock reads the same both ways; `i18n::set`)
        window.keep_left_to_right(true);
        div().size_full().child(crate::seasonal::snow_strip(self.dark))
    }
}

/// Brings the strips in line with what the bar wants now (an empty list closes them all). Call it outside any window's update.
pub(super) fn sync(wanted: Vec<Want>, cx: &mut App) {
    let wanted: Vec<Want> = if crate::seasonal::on_dock(cx) { wanted } else { Vec::new() };
    let have: Vec<Strip> = if cx.has_global::<Strips>() { std::mem::take(&mut cx.global_mut::<Strips>().0) } else { Vec::new() };
    let had: Vec<MonId> = have.iter().map(|x| x.mon).collect();
    let rects: Vec<Option<Rect>> = wanted.iter().map(|w| strip_rect(w.band, scale_of(w.mon, cx))).collect();
    // the strips no longer wanted, or wanted elsewhere, close
    let mut kept = Vec::new();
    for s in have {
        let same = wanted.iter().zip(&rects).find(|(w, _)| w.mon == s.mon).is_some_and(|(w, r)| *r == Some(s.rect) && w.behind == s.behind);
        match same {
            true if rf_win::window::exists(s.hwnd) => kept.push(s),
            _ => {
                let _ = s.handle.update(cx, |_, window, _| window.remove_window());
            }
        }
    }
    let missing: Vec<&Want> = wanted.iter().filter(|w| !kept.iter().any(|s| s.mon == w.mon)).collect();
    for w in missing {
        if let Some(s) = open(w, cx) {
            kept.push(s);
        }
    }
    let after: Vec<MonId> = kept.iter().map(|x| x.mon).collect();
    cx.set_global(Strips(kept));
    // (the islands' caps follow `covers`: they are drawn again when a strip came or went)
    if had != after {
        cx.refresh_windows();
    }
}

/// Whether a strip lies along this dock's bar now: the islands then draw no snow caps of their own (with glass the bar only clips their
/// glass and does not mark them merged, so the caps were drawn over the bar as a second, wavy line with the islands' rounded ends).
pub(super) fn covers(mon: MonId, cx: &App) -> bool {
    cx.try_global::<Strips>().is_some_and(|s| s.0.iter().any(|x| x.mon == mon))
}

/// Closes every strip (the dock ends, or the bar's animator stops).
pub(super) fn stop(cx: &mut App) {
    sync(Vec::new(), cx);
}

fn scale_of(mon: MonId, cx: &App) -> f32 {
    host::dock_monitors(cx).into_iter().find(|(id, _)| *id == mon).map_or(1.0, |(_, m)| m.scale())
}

/// The strip's device rectangle: the band's width, `STRIP_H` from the band's top edge. `None` for a band too small to carry it.
fn strip_rect(band: Rect, scale: f32) -> Option<Rect> {
    let h = (STRIP_H * scale).ceil() as i32;
    (band.width() > 0 && band.height() > h).then(|| Rect::new(band.left, band.top, band.right, band.top + h))
}

fn open(w: &Want, cx: &mut App) -> Option<Strip> {
    let scale = scale_of(w.mon, cx);
    let rect = strip_rect(w.band, scale)?;
    let (x, y, width, height) = plan::logical(rect, scale);
    let dark = w.dark;
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(x), px(y)), size(px(width), px(height))))),
        window_min_size: Some(size(px(1.0), px(1.0))),
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };
    let handle = match cx.open_window_sync(opts, move |_, cx| cx.new(|_| StripView { dark })) {
        Ok(h) => h,
        Err(e) => {
            log::warn!("dock: the bar's snow could not be opened: {e:#}");
            return None;
        }
    };
    let hwnd = handle.update(cx, |_, window, _| crate::look::window::hwnd_of(window)).ok()?;
    // Exactly the strip and nothing around it: the toolkit opened the pop-up taller than asked (about 39 px for 10) and Windows drew its
    // 1 px frame along the bottom, a grey line through the middle of the bar (seen on both monitors). The window is put at the rectangle,
    // its frame's colour is none, and its region is the rectangle, which also cuts off whatever the system draws around it.
    rf_win::window::place_quietly(hwnd, [rect.left, rect.top, rect.right, rect.bottom]);
    rf_win::window::set_border_color(hwnd, 0xFFFF_FFFE);
    rf_win::dock::hit::set_region(hwnd, &[rf_win::dock::hit::Part::Rect(Rect::new(0, 0, rect.width(), rect.height()))]);
    rf_win::window::set_click_through(hwnd);
    rf_win::glass::exclude_from_capture(hwnd, true);
    rf_win::window::place_behind(hwnd, w.behind);
    Some(Strip { mon: w.mon, handle: handle.into(), hwnd, rect, behind: w.behind })
}
