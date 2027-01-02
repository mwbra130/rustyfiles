//! Two files side by side (Space on two selected files): photos with linked zoom and pan, text and code line by line with their
//! differences, other files as bytes from the first byte that differs. Everything is read and
//! compared off the UI thread.

use std::cell::Cell;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_core::filediff::{self, LineDiff, RowKind};
use rf_ui::{FluentBuilder as _, h_flex, v_flex};

use crate::look::config::LookSettings;
use crate::look::viewer::{Prepared, Probe, Viewer, looks_like_text};
use crate::t;
use crate::theme::{self, Palette};

mod photo_zoom;
use photo_zoom::{PhotoLayout, PhotoZoom};

/// Texts are compared line by line up to this size each; bigger files are compared as bytes.
const TEXT_MAX: u64 = 16 << 20;
/// A line is drawn up to this many characters.
const LINE_CUT: usize = 4000;
/// Bytes rows shown around a difference.
const BYTE_ROWS: u64 = 64;
/// Rows above the difference in that window.
const ROWS_BEFORE: u64 = 4;
const ROW: usize = 16;

pub struct CompareViewer {
    left: PathBuf,
    right: PathBuf,
    view: Option<Entity<CompareView>>,
}

/// The viewer for two files and what the window needs to show it.
pub(crate) fn open(left: &Path, right: &Path, cx: &mut App) -> (Box<dyn Viewer>, Prepared) {
    let mut v = CompareViewer { left: left.to_path_buf(), right: right.to_path_buf(), view: None };
    let prepared = v.prepare_pair(cx);
    (Box::new(v), prepared)
}

impl CompareViewer {
    fn prepare_pair(&mut self, cx: &mut App) -> Prepared {
        self.cleanup();
        let (left, right) = (self.left.clone(), self.right.clone());
        let title = format!("{}  ↔  {}", super::file_name(&left), super::file_name(&right));
        self.view = Some(cx.new(|cx| CompareView::new(left, right, cx)));
        let mut p = Prepared::new((1200.0, 760.0), title);
        p.fit_ratio = 0.9;
        // two files: a drag does not take one of them out of the window
        p.drag_by_body = false;
        p
    }
}

impl Viewer for CompareViewer {
    fn name(&self) -> &'static str {
        "compare"
    }
    fn priority(&self) -> i32 {
        i32::MIN
    }
    /// Never picked for one file: the window makes it for two (`LookWindow::set_pair`).
    fn can_handle(&self, _f: &Probe) -> bool {
        false
    }
    fn prepare(&mut self, _f: &Probe, cx: &mut App) -> Prepared {
        self.prepare_pair(cx)
    }
    fn render(&mut self, _window: &mut Window, _cx: &mut App) -> AnyElement {
        self.view.as_ref().map_or_else(|| div().into_any_element(), |v| v.clone().into_any_element())
    }
    fn on_key(&mut self, key: &str, mods: &Modifiers, _window: &mut Window, cx: &mut App) -> bool {
        if mods.control || mods.alt || mods.shift || mods.platform {
            return false;
        }
        self.view.as_ref().is_some_and(|v| v.update(cx, |v, cx| v.key(key, cx)))
    }
    fn cleanup(&mut self) {
        self.view = None;
    }
}

/// One side of a text comparison: the text and where each line is in it.
struct Side {
    text: String,
    lines: Vec<Range<usize>>,
    encoding: &'static str,
}

impl Side {
    fn read(path: &Path) -> std::io::Result<Side> {
        let bytes = std::fs::read(path)?;
        let (text, encoding) = rf_core::textload::detect_and_decode(&bytes);
        let base = text.as_ptr() as usize;
        let lines = filediff::split_lines(&text)
            .iter()
            .map(|l| {
                let start = l.as_ptr() as usize - base;
                start..start + l.len()
            })
            .collect();
        Ok(Side { text, lines, encoding })
    }

    fn all(&self) -> Vec<&str> {
        self.lines.iter().map(|r| &self.text[r.clone()]).collect()
    }

    fn line(&self, i: u32) -> &str {
        self.lines.get(i as usize).map_or("", |r| &self.text[r.clone()])
    }
}

struct Texts {
    left: Side,
    right: Side,
    diff: LineDiff,
    /// The two files hold the same bytes.
    identical: bool,
    /// The longest line (characters, as drawn): how far the view scrolls sideways.
    cols: usize,
}

/// Two files as bytes, around the difference being looked at.
struct Bytes {
    sizes: (u64, u64),
    /// The difference shown; `None`: the files are the same.
    at: Option<u64>,
    /// The first byte of the rows shown, and those rows of each file.
    start: u64,
    left: Vec<u8>,
    right: Vec<u8>,
    /// The next difference is being looked for.
    busy: bool,
    /// Nothing differs after the one shown.
    last: bool,
}

enum State {
    Photos([Arc<RenderImage>; 2]),
    Loading,
    Failed(String),
    Text(Box<Texts>),
    Bytes(Box<Bytes>),
}

/// What the background work hands back.
enum Loaded {
    Photos([Arc<RenderImage>; 2]),
    Failed(String),
    Text(Box<Texts>),
    Bytes(Box<Bytes>),
}

pub struct CompareView {
    left: PathBuf,
    right: PathBuf,
    state: State,
    /// Tells the background work that its result is no longer wanted (the window moved on).
    cancelled: Arc<AtomicBool>,
    _task: Option<Task<()>>,
    photo_zoom: PhotoZoom,
    photo_areas: [Rc<Cell<Option<Bounds<Pixels>>>>; 2],
    photo_drag: Option<(usize, Point<Pixels>)>,
    // text
    scroll: UniformListScrollHandle,
    byte_scroll: UniformListScrollHandle,
    hunk: Option<usize>,
    hoff: f32,
    view_w: Rc<Cell<f32>>,
    /// DirectLook's settings when the view is made outside DirectLook, which has them as a global (issue 1915).
    settings: Option<LookSettings>,
}

impl CompareView {
    /// (also made by rustyfiles' preview pane for two selected files, issue 1915)
    pub(crate) fn new(left: PathBuf, right: PathBuf, cx: &mut Context<Self>) -> Self {
        let cancelled = Arc::new(AtomicBool::new(false));
        cx.on_release(|v: &mut Self, cx| {
            v.cancelled.store(true, Ordering::Relaxed);
            v.release_photos(cx);
        })
        .detach();
        let (l, r, c) = (left.clone(), right.clone(), cancelled.clone());
        let work = cx.background_spawn(async move { load(&l, &r, &c) });
        let task = cx.spawn(async move |this, cx| {
            let loaded = work.await;
            let _ = this.update(cx, |v, cx| v.loaded(loaded, cx));
        });
        Self {
            left,
            right,
            state: State::Loading,
            cancelled,
            _task: Some(task),
            photo_zoom: PhotoZoom::default(),
            photo_areas: Default::default(),
            photo_drag: None,
            scroll: UniformListScrollHandle::new(),
            byte_scroll: UniformListScrollHandle::new(),
            hunk: None,
            hoff: 0.0,
            view_w: Rc::new(Cell::new(0.0)),
            settings: cx.try_global::<LookSettings>().is_none().then(LookSettings::load),
        }
    }

    fn loaded(&mut self, loaded: Option<Loaded>, cx: &mut Context<Self>) {
        let Some(loaded) = loaded else { return };
        self.state = match loaded {
            Loaded::Failed(e) => State::Failed(e),
            Loaded::Text(t) => {
                // opened at the first change
                if let Some(&row) = t.diff.hunks.first() {
                    self.hunk = Some(0);
                    self.scroll.scroll_to_item(row, ScrollStrategy::Center);
                }
                State::Text(t)
            }
            Loaded::Photos(pair) => State::Photos(pair),
            Loaded::Bytes(b) => State::Bytes(b),
        };
        cx.notify();
    }

    fn release_photos(&mut self, cx: &mut App) {
        if let State::Photos(pair) = std::mem::replace(&mut self.state, State::Loading) {
            for img in pair {
                cx.drop_image(img, None);
            }
        }
    }

    fn compare_bytes(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.state, State::Photos(_)) {
            return;
        }
        self.release_photos(cx);
        let (l, r, c) = (self.left.clone(), self.right.clone(), self.cancelled.clone());
        let work = cx.background_spawn(async move { load_bytes(&l, &r, &c) });
        self._task = Some(cx.spawn(async move |this, cx| {
            let loaded = work.await;
            let _ = this.update(cx, |v, cx| v.loaded(loaded, cx));
        }));
        cx.notify();
    }

    fn photo_layout(&self, side: usize, window: &Window) -> Option<(Bounds<Pixels>, PhotoLayout)> {
        let State::Photos(pair) = &self.state else { return None };
        let bounds = self.photo_areas[side].get()?;
        let area = [f32::from(bounds.size.width), f32::from(bounds.size.height)];
        if area[0] <= 0. || area[1] <= 0. {
            return None;
        }
        let photo = pair[side].size(0);
        let layout = self.photo_zoom.layout([photo.width.0 as f32, photo.height.0 as f32], area, window.scale_factor());
        Some((bounds, layout))
    }

    fn render_photo(&self, side: usize, path: &Path, photo: &Arc<RenderImage>, p: &Palette, cx: &mut Context<Self>) -> Div {
        let bounds_cell = self.photo_areas[side].clone();
        let zoom = self.photo_zoom;
        let photo = photo.clone();
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .child(bar(p).child(div().min_w_0().truncate().child(super::file_name(path))))
            .child(
                div().id(("cmp-photo", side)).relative().flex_1().min_h_0().w_full().overflow_hidden()
                    .on_scroll(cx.listener(move |v, ev: &ScrollEvent, window, cx| {
                        // (the wheel held and moved is no zoom)
                        if rf_ui::wheel_pan::sending() {
                            return;
                        }
                        let notches = match ev.delta {
                            ScrollDelta::Pixels(p) => f32::from(p.y) / 100.,
                            ScrollDelta::Lines(l) => l.y / 3.,
                        };
                        if notches == 0. {
                            return;
                        }
                        if let Some((bounds, layout)) = v.photo_layout(side, window) {
                            let cursor = ev.position - bounds.origin;
                            if v.photo_zoom.wheel(&layout, [f32::from(cursor.x), f32::from(cursor.y)], notches) {
                                cx.notify();
                            }
                            cx.stop_propagation();
                        }
                    }))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |v, ev: &MouseDownEvent, window, cx| {
                        if ev.click_count == 2 {
                            v.photo_drag = None;
                            if let Some((bounds, layout)) = v.photo_layout(side, window) {
                                let cursor = ev.position - bounds.origin;
                                v.photo_zoom.toggle_native(&layout, [f32::from(cursor.x), f32::from(cursor.y)]);
                                cx.notify();
                            }
                        } else {
                            v.photo_drag = Some((side, ev.position));
                        }
                        cx.stop_propagation();
                    }))
                    .child(canvas(
                        move |bounds, _, _| bounds_cell.set(Some(bounds)),
                        move |bounds, _, window, _| {
                            let dims = photo.size(0);
                            let area = [f32::from(bounds.size.width), f32::from(bounds.size.height)];
                            let layout = zoom.layout([dims.width.0 as f32, dims.height.0 as f32], area, window.scale_factor());
                            let image_bounds = Bounds::new(
                                bounds.origin + point(px(layout.offset[0]), px(layout.offset[1])),
                                size(px(layout.size[0]), px(layout.size[1])),
                            );
                            let _ = window.paint_image(bounds, image_bounds, Corners::default(), photo, 0, false);
                        },
                    ).absolute().inset_0().size_full()),
            )
    }

    fn pan_photos(&mut self, ev: &MouseMoveEvent, window: &Window, cx: &mut Context<Self>) {
        let Some((side, previous)) = self.photo_drag.take() else { return };
        if ev.pressed_button == Some(MouseButton::Left) {
            self.photo_drag = Some((side, ev.position));
            if let Some((_, layout)) = self.photo_layout(side, window) {
                let delta = ev.position - previous;
                if self.photo_zoom.pan(&layout, [f32::from(delta.x), f32::from(delta.y)]) {
                    cx.notify();
                }
            }
        }
    }

    /// An arrow key. Every arrow is taken: in rustyfiles it would move the list's selection, and
    /// the window would leave the comparison for that one file.
    fn key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if !matches!(key, "up" | "down" | "left" | "right") {
            return false;
        }
        if let State::Text(t) = &self.state {
            let n = t.diff.hunks.len();
            if n > 0 {
                let next = match (self.hunk, key) {
                    (None, _) => 0,
                    (Some(h), "down") => (h + 1).min(n - 1),
                    (Some(h), "up") => h.saturating_sub(1),
                    (Some(h), _) => h,
                };
                self.hunk = Some(next);
                self.scroll.scroll_to_item(t.diff.hunks[next], ScrollStrategy::Center);
            }
        } else if matches!(self.state, State::Bytes(_)) {
            match key {
                "down" => self.next_difference(cx),
                "up" => self.first_difference(cx),
                _ => {}
            }
        }
        cx.notify();
        true
    }

    fn next_difference(&mut self, cx: &mut Context<Self>) {
        let State::Bytes(b) = &mut self.state else { return };
        let Some(at) = b.at else { return };
        if b.busy || b.last {
            return;
        }
        b.busy = true;
        let (l, r, c) = (self.left.clone(), self.right.clone(), self.cancelled.clone());
        let work = cx.background_spawn(async move { next_window(&l, &r, at, &c) });
        self._task = Some(cx.spawn(async move |this, cx| {
            let r = work.await;
            let _ = this.update(cx, |v, cx| {
                if let State::Bytes(b) = &mut v.state {
                    b.busy = false;
                    match r {
                        Ok(Some((start, left, right, at))) => {
                            (b.start, b.left, b.right, b.at) = (start, left, right, Some(at));
                            v.byte_scroll.scroll_to_item(0, ScrollStrategy::Top);
                        }
                        Ok(None) => b.last = true,
                        Err(e) => log::warn!("look compare: next difference: {e}"),
                    }
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn first_difference(&mut self, cx: &mut Context<Self>) {
        let State::Bytes(b) = &mut self.state else { return };
        if b.busy || b.at.is_none() {
            return;
        }
        b.busy = true;
        let (l, r, c) = (self.left.clone(), self.right.clone(), self.cancelled.clone());
        let work = cx.background_spawn(async move { load_bytes(&l, &r, &c) });
        self._task = Some(cx.spawn(async move |this, cx| {
            let loaded = work.await;
            let _ = this.update(cx, |v, cx| {
                if let Some(Loaded::Bytes(b)) = loaded {
                    v.state = State::Bytes(b);
                    v.byte_scroll.scroll_to_item(0, ScrollStrategy::Top);
                } else if let State::Bytes(b) = &mut v.state {
                    b.busy = false;
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    Bytes,
}

fn kind_of(probe: &Probe) -> Kind {
    let size = std::fs::metadata(&probe.path).map_or(u64::MAX, |m| m.len());
    if size <= TEXT_MAX && looks_like_text(&probe.head) { Kind::Text } else { Kind::Bytes }
}

// A mixed pair still gets the normal comparison. Decode in order so only one
// full-size input is in memory at a time and a change of selection can stop the second.
fn photo_pair<T>(paths: [&Path; 2], cancelled: &AtomicBool, decode: impl Fn(&Path) -> Option<T>) -> Option<[T; 2]> {
    if !paths.iter().all(|p| super::image::EXTENSIONS.contains(&Probe::ext_of(p).as_str())) {
        return None;
    }
    let read = |p: &Path| if cancelled.load(Ordering::Relaxed) { None } else { decode(p) };
    Some([read(paths[0])?, read(paths[1])?])
}

/// Reads and compares the two files (the background executor). `None` when given up.
fn load(left: &Path, right: &Path, cancelled: &AtomicBool) -> Option<Loaded> {
    let (pl, pr) = (Probe::read(left), Probe::read(right));
    if pl.is_dir || pr.is_dir {
        return Some(Loaded::Failed(t!("Klasörler burada karşılaştırılmaz").into()));
    }
    for p in [&pl, &pr] {
        if !p.exists {
            return Some(Loaded::Failed(format!("{}: {}", super::file_name(&p.path), t!("dosya yok"))));
        }
    }
    let photos = photo_pair([left, right], cancelled, |path| {
        let frame = rf_win::look::decode::comparison_picture(path, 2048)?;
        super::image::render_image_owned(frame)
    });
    if cancelled.load(Ordering::Relaxed) {
        return None;
    }
    if let Some(pair) = photos {
        return Some(Loaded::Photos(pair));
    }
    let r = match (kind_of(&pl), kind_of(&pr)) {
        (Kind::Text, Kind::Text) => load_text(left, right, cancelled),
        _ => load_bytes(left, right, cancelled),
    };
    if cancelled.load(Ordering::Relaxed) { None } else { r }
}

fn failed(e: impl std::fmt::Display) -> Loaded {
    Loaded::Failed(format!("{}: {e}", t!("Bu dosyalar karşılaştırılamadı")))
}

fn load_text(left: &Path, right: &Path, cancelled: &AtomicBool) -> Option<Loaded> {
    let (l, r) = match (Side::read(left), Side::read(right)) {
        (Ok(l), Ok(r)) => (l, r),
        (Err(e), _) | (_, Err(e)) => return Some(failed(e)),
    };
    let diff = filediff::diff_lines(&l.all(), &r.all(), &|| cancelled.load(Ordering::Relaxed))?;
    let identical = diff.is_same() && same_bytes(left, right, cancelled).unwrap_or(false);
    let cols = widest_line(l.lines.iter().map(|r| &l.text[r.clone()]))
        .max(widest_line(r.lines.iter().map(|line| &r.text[line.clone()])));
    Some(Loaded::Text(Box::new(Texts { left: l, right: r, diff, identical, cols })))
}

fn same_bytes(left: &Path, right: &Path, cancelled: &AtomicBool) -> std::io::Result<bool> {
    if std::fs::metadata(left)?.len() != std::fs::metadata(right)?.len() {
        return Ok(false);
    }
    let first = filediff::first_difference(&mut File::open(left)?, &mut File::open(right)?, &|| cancelled.load(Ordering::Relaxed))?;
    Ok(first.is_none())
}

type ByteWindow = (u64, Vec<u8>, Vec<u8>, u64);

/// The difference after the one at `at`, with the rows around it.
fn next_window(left: &Path, right: &Path, at: u64, cancelled: &AtomicBool) -> std::io::Result<Option<ByteWindow>> {
    let next = filediff::next_difference(&mut File::open(left)?, &mut File::open(right)?, at, &|| cancelled.load(Ordering::Relaxed))?;
    next.map(|n| window_at(left, right, n)).transpose()
}

/// The rows of each file around the difference at `at`: (first byte shown, left, right, `at`).
fn window_at(left: &Path, right: &Path, at: u64) -> std::io::Result<ByteWindow> {
    let start = (at / ROW as u64).saturating_sub(ROWS_BEFORE) * ROW as u64;
    let read = |p: &Path| -> std::io::Result<Vec<u8>> {
        let mut f = File::open(p)?;
        f.seek(SeekFrom::Start(start))?;
        let mut buf = Vec::new();
        f.take(BYTE_ROWS * ROW as u64).read_to_end(&mut buf)?;
        Ok(buf)
    };
    Ok((start, read(left)?, read(right)?, at))
}

fn load_bytes(left: &Path, right: &Path, cancelled: &AtomicBool) -> Option<Loaded> {
    let work = || -> std::io::Result<Loaded> {
        let sizes = (std::fs::metadata(left)?.len(), std::fs::metadata(right)?.len());
        let first = filediff::first_difference(&mut File::open(left)?, &mut File::open(right)?, &|| cancelled.load(Ordering::Relaxed))?;
        let (start, l, r) = match first {
            Some(at) => {
                let (s, l, r, _) = window_at(left, right, at)?;
                (s, l, r)
            }
            None => (0, Vec::new(), Vec::new()),
        };
        Ok(Loaded::Bytes(Box::new(Bytes { sizes, at: first, start, left: l, right: r, busy: false, last: false })))
    };
    match work() {
        Ok(l) => Some(l),
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => None,
        Err(e) => Some(failed(e)),
    }
}

/// One row of bytes as hex ("00 01 … 07  08 … 0F") and as characters, each with the ranges of
/// the bytes that differ from `other` (a byte past `other`'s end differs). Pure.
pub(crate) fn hex_row(bytes: &[u8], other: &[u8]) -> (String, Vec<Range<usize>>, String, Vec<Range<usize>>) {
    let mut hex = String::with_capacity(ROW * 3 + 1);
    let (mut hex_marks, mut text_marks) = (Vec::new(), Vec::new());
    let mut text = String::with_capacity(ROW * 2);
    for i in 0..ROW {
        if i == 8 {
            hex.push(' ');
        }
        let Some(&b) = bytes.get(i) else {
            hex.push_str("   ");
            continue;
        };
        let differs = other.get(i) != Some(&b);
        let at = hex.len();
        hex.push_str(&format!("{b:02X} "));
        let t = text.len();
        text.push(if (0x20..0x7f).contains(&b) { b as char } else { '·' });
        if differs {
            hex_marks.push(at..at + 2);
            text_marks.push(t..text.len());
        }
    }
    let trimmed = hex.trim_end().len();
    hex.truncate(trimmed);
    (hex, hex_marks, text, text_marks)
}

fn mark(color: Hsla) -> HighlightStyle {
    HighlightStyle { background_color: Some(color), ..Default::default() }
}

/// Red-ish and green-ish washes for what one side has and the other has not, a stronger one for
/// the part of a changed line that changed.
#[derive(Clone, Copy)]
struct Washes {
    removed: Hsla,
    added: Hsla,
    removed_strong: Hsla,
    added_strong: Hsla,
    empty: Hsla,
}

impl Washes {
    fn of(p: &Palette) -> Washes {
        let a = if p.dark { 0.22 } else { 0.16 };
        Washes {
            removed: hsla(0.0, 0.75, 0.55, a),
            added: hsla(0.36, 0.6, 0.45, a),
            removed_strong: hsla(0.0, 0.85, 0.55, a * 2.4),
            added_strong: hsla(0.36, 0.7, 0.45, a * 2.4),
            empty: p.hover,
        }
    }
}

/// The widest line in characters, capped at the cut: a line no longer in bytes than the best so
/// far cannot beat it, and counting stops at the cap.
fn widest_line<'a>(lines: impl Iterator<Item = &'a str>) -> usize {
    let mut best = 0;
    for line in lines {
        if line.len() <= best {
            continue;
        }
        best = best.max(line.chars().take(LINE_CUT).count());
        if best == LINE_CUT {
            break;
        }
    }
    best
}

/// A line as drawn: tabs as four spaces, cut when very long; `span` follows.
fn shown_line(line: &str, span: Option<Range<usize>>) -> (String, Option<Range<usize>>) {
    let mut line = line;
    if line.len() > LINE_CUT {
        if let Some((cut, _)) = line.char_indices().nth(LINE_CUT) {
            line = &line[..cut];
        }
    }
    let span = span.map(|r| r.start.min(line.len())..r.end.min(line.len()));
    let (text, spans) = super::text::expand_tabs(line, &span.into_iter().map(|r| (r, 0)).collect::<Vec<_>>());
    (text, spans.into_iter().next().map(|(r, _)| r))
}

fn tool_button(id: &'static str, icon: L, tip: SharedString, enabled: bool, p: &Palette) -> Stateful<Div> {
    rf_ui::a11y::menu_button(div().id(id), tip.clone(), enabled)
        .size(px(28.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::RADIUS_SM)
        .when(enabled, |d| d.hover(|s| s.bg(p.hover)).active(|s| s.bg(p.pressed)))
        .when(!enabled, |d| d.opacity(0.4))
        .child(Icon::new(icon).size(px(15.)))
        .tooltip(move |_, cx| rf_ui::tooltip::text(&tip, cx))
}

fn bar(p: &Palette) -> Div {
    h_flex().px_3().h(px(38.)).flex_shrink_0().gap_3().items_center().border_b_1().border_color(p.divider).text_sm()
}

impl CompareView {
    fn render_text(&mut self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let State::Text(t) = &self.state else { return div().into_any_element() };
        // DirectLook's settings are a global of its own process; rustyfiles' preview pane read them when it made the view (issue 1915)
        let Some(s) = self.settings.as_ref().or_else(|| cx.try_global::<LookSettings>()) else { return div().into_any_element() };
        let font_size = s.look_text_font_size.clamp(6.0, 72.0);
        let font: SharedString = if s.look_text_font.trim().is_empty() { "Cascadia Mono".into() } else { s.look_text_font.clone().into() };
        // (the built-in Inal Sans is in the font list of Settings: it is loaded where it is asked for)
        crate::ui_font::prepare(&font, cx);
        let row_h = px((font_size * 1.45).round());
        let lines = t.left.lines.len().max(t.right.lines.len()).max(1);
        let digits = (lines as f64).log10().floor() as usize + 1;
        let gutter = font_size * 0.62 * digits.max(3) as f32 + 14.0;
        let char_w = font_size * 0.6;
        let half_w = (self.view_w.get() - 1.0) / 2.0;
        let max_off = (t.cols as f32 * char_w + gutter + 24.0 - half_w).max(0.0);
        self.hoff = self.hoff.clamp(0.0, max_off);
        let hunks = t.diff.hunks.len();
        let summary = if t.identical {
            t!("Dosyalar aynı").to_string()
        } else if t.diff.is_same() {
            t!("Metin aynı; dosyalar yalnız satır sonlarında ya da kodlamada ayrılıyor").to_string()
        } else {
            crate::organizer::plural(hunks, t!("1 değişiklik · +{added} −{removed} satır"), t!("{n} değişiklik · +{added} −{removed} satır"))
                .replace("{added}", &t.diff.added.to_string())
                .replace("{removed}", &t.diff.removed.to_string())
        };
        let at = self.hunk.map(|h| format!("{} / {hunks}", h + 1));
        let coarse = t.diff.coarse;
        let names = |path: &Path, side: &Side| {
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .px_3()
                .child(div().min_w_0().truncate().child(super::file_name(path)))
                .child(div().flex_shrink_0().text_color(p.text_tertiary).child(side.encoding))
        };
        let head = h_flex()
            .h(px(28.))
            .flex_shrink_0()
            .items_center()
            .border_b_1()
            .border_color(p.divider)
            .text_xs()
            .text_color(p.text_secondary)
            .child(names(&self.left, &t.left))
            .child(div().w(px(1.)).h_full().bg(p.divider))
            .child(names(&self.right, &t.right));
        let top = bar(p)
            .child(div().flex_1().min_w_0().truncate().text_color(p.text_secondary).child(summary))
            .when(coarse, |d| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(p.text_tertiary)
                        .child(t!("Çok fazla fark var: ortadaki bölüm satır satır eşlenmedi")),
                )
            })
            .when_some(at, |d, at| d.child(div().flex_shrink_0().text_xs().text_color(p.text_tertiary).child(at)))
            .child(tool_button("cmp-prev", L::ChevronUp, t!("Önceki değişiklik (↑)").into(), hunks > 0, p).on_click(cx.listener(|v, _, _, cx| {
                v.key("up", cx);
            })))
            .child(tool_button("cmp-next", L::ChevronDown, t!("Sonraki değişiklik (↓)").into(), hunks > 0, p).on_click(cx.listener(|v, _, _, cx| {
                v.key("down", cx);
            })));
        let rows = t.diff.rows.len();
        let w = Washes::of(p);
        let (text_c, num_c, accent) = (p.text, p.text_tertiary, p.accent);
        let vw = self.view_w.clone();
        let hoff = self.hoff;
        let list = uniform_list("compare-rows", rows, cx.processor(move |this, range: Range<usize>, _window, _cx| {
            let State::Text(t) = &this.state else { return Vec::new() };
            // the rows of the change the arrows went to, marked at the edge
            let current = this.hunk.and_then(|h| {
                let start = *t.diff.hunks.get(h)?;
                let end = t.diff.rows[start..].iter().position(|r| r.kind == RowKind::Same).map_or(t.diff.rows.len(), |n| start + n);
                Some(start..end)
            });
            range
                .map(|i| {
                    let row = t.diff.rows[i];
                    let (lt, rt) = (row.left.map(|n| t.left.line(n)), row.right.map(|n| t.right.line(n)));
                    let spans = match (row.kind, lt, rt) {
                        (RowKind::Changed, Some(a), Some(b)) => {
                            let (x, y) = filediff::changed_span(a, b);
                            (Some(x), Some(y))
                        }
                        _ => (None, None),
                    };
                    let (bg_l, bg_r, strong_l, strong_r) = match row.kind {
                        RowKind::Same => (None, None, None, None),
                        RowKind::Changed => (Some(w.removed), Some(w.added), Some(w.removed_strong), Some(w.added_strong)),
                        RowKind::Removed => (Some(w.removed), Some(w.empty), None, None),
                        RowKind::Added => (Some(w.empty), Some(w.added), None, None),
                    };
                    let half = |number: Option<u32>, line: Option<&str>, span: Option<Range<usize>>, bg: Option<Hsla>, strong: Option<Hsla>| {
                        let (text, span) = shown_line(line.unwrap_or(""), span);
                        let highlights: Vec<(Range<usize>, HighlightStyle)> = match (span, strong) {
                            (Some(r), Some(c)) if !r.is_empty() => vec![(r, mark(c))],
                            _ => Vec::new(),
                        };
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .overflow_hidden()
                            .when_some(bg, |d, bg| d.bg(bg))
                            .child(
                                div()
                                    .w(px(gutter))
                                    .flex_shrink_0()
                                    .pr_3()
                                    .text_right()
                                    .text_color(num_c)
                                    .child(number.map(|n| (n + 1).to_string()).unwrap_or_default()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_color(text_c)
                                    .child(div().whitespace_nowrap().ml(px(-hoff)).child(StyledText::new(text).with_highlights(highlights))),
                            )
                    };
                    let marked = current.as_ref().is_some_and(|r| r.contains(&i));
                    h_flex()
                        .w_full()
                        .h(row_h)
                        .child(div().w(px(3.)).h_full().flex_shrink_0().when(marked, |d| d.bg(accent)))
                        .child(half(row.left, lt, spans.0, bg_l, strong_l))
                        .child(div().w(px(1.)).h_full().flex_shrink_0().bg(num_c).opacity(0.35))
                        .child(half(row.right, rt, spans.1, bg_r, strong_r))
                        .into_any_element()
                })
                .collect()
        }))
        .track_scroll(&self.scroll)
        .flex_1();
        v_flex()
            .size_full()
            .bg(p.content_bg)
            .child(top)
            .child(head)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .font_family(font)
                    .text_size(px(font_size))
                    .line_height(row_h)
                    // Shift+wheel or a sideways swipe scrolls long lines on both sides together
                    .on_scroll(cx.listener(move |this, ev: &ScrollEvent, _, cx| {
                        let d = ev.delta.pixel_delta(row_h);
                        let sideways = if ev.modifiers.shift { f32::from(d.y) } else { f32::from(d.x) };
                        // (the wheel held and moved down says a trace of sideways, see `rf_ui::wheel_pan`)
                        if sideways.abs() > 0.01 {
                            this.hoff = (this.hoff - sideways).clamp(0.0, max_off);
                            cx.notify();
                            cx.stop_propagation();
                        }
                    }))
                    .child(canvas(move |b, _, _| vw.set(f32::from(b.size.width)), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
                    .child(v_flex().size_full().child(list)),
            )
            .into_any_element()
    }

    fn render_bytes(&mut self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let State::Bytes(b) = &self.state else { return div().into_any_element() };
        let sizes = format!("{}  ↔  {}", rf_core::format::size(b.sizes.0), rf_core::format::size(b.sizes.1));
        let status = match b.at {
            None => format!("{} · {}", t!("Dosyalar aynı"), rf_core::format::size(b.sizes.0)),
            Some(at) => format!("{} · {sizes}", t!("Fark: {at}. bayt (0x{hex})").replace("{at}", &at.to_string()).replace("{hex}", &format!("{at:X}"))),
        };
        let has = b.at.is_some();
        let top = bar(p)
            .child(div().flex_1().min_w_0().truncate().text_color(p.text_secondary).child(status))
            .when(b.busy, |d| d.child(Icon::new(L::LoaderCircle).size(icon::SM).text_color(p.text_tertiary)))
            .when(b.last, |d| d.child(div().flex_shrink_0().text_xs().text_color(p.text_tertiary).child(t!("Başka fark yok"))))
            .child(tool_button("cmp-first", L::ChevronsUp, t!("İlk fark (↑)").into(), has, p).on_click(cx.listener(|v, _, _, cx| v.first_difference(cx))))
            .child(
                tool_button("cmp-next-byte", L::ChevronDown, t!("Sonraki fark (↓)").into(), has && !b.last, p)
                    .on_click(cx.listener(|v, _, _, cx| v.next_difference(cx))),
            );
        let mono = || div().font_family("Cascadia Mono").text_size(px(13.));
        let (text_c, dim_c, faint_c) = (p.text, p.text_secondary, p.text_tertiary);
        let w = Washes::of(p);
        let names = h_flex()
            .px_4()
            .h(px(28.))
            .flex_shrink_0()
            .gap_6()
            .items_center()
            .border_b_1()
            .border_color(p.divider)
            .text_xs()
            .text_color(dim_c)
            .child(mono().w(px(76.)).text_color(faint_c).child(t!("Ofset")))
            .child(div().w(px(540.)).truncate().child(super::file_name(&self.left)))
            .child(div().flex_1().min_w_0().truncate().child(super::file_name(&self.right)));
        let rows = b.left.len().max(b.right.len()).div_ceil(ROW);
        let list = uniform_list("compare-bytes", rows, cx.processor(move |this, range: Range<usize>, _window, _cx| {
            let State::Bytes(b) = &this.state else { return Vec::new() };
            range
                .map(|r| {
                    let slice = |v: &[u8]| v[(r * ROW).min(v.len())..((r + 1) * ROW).min(v.len())].to_vec();
                    let (l, rr) = (slice(&b.left), slice(&b.right));
                    let side = |mine: &[u8], other: &[u8], wash: Hsla| {
                        let (hex, hm, text, tm) = hex_row(mine, other);
                        let hl = hm.into_iter().map(|r| (r, mark(wash))).collect::<Vec<_>>();
                        let tl = tm.into_iter().map(|r| (r, mark(wash))).collect::<Vec<_>>();
                        h_flex()
                            .gap_4()
                            .child(mono().w(px(400.)).text_color(text_c).child(StyledText::new(hex).with_highlights(hl)))
                            .child(mono().w(px(124.)).text_color(dim_c).child(StyledText::new(text).with_highlights(tl)))
                    };
                    h_flex()
                        .px_4()
                        .h(px(22.))
                        .gap_6()
                        .items_center()
                        .child(mono().w(px(76.)).text_color(faint_c).child(format!("{:08X}", b.start + (r * ROW) as u64)))
                        .child(side(&l, &rr, w.removed_strong))
                        .child(side(&rr, &l, w.added_strong))
                        .into_any_element()
                })
                .collect()
        }))
        .track_scroll(&self.byte_scroll)
        .flex_1();
        v_flex().size_full().bg(p.content_bg).child(top).when(has, |d| d.child(names).child(list)).into_any_element()
    }
}

impl Render for CompareView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        match &self.state {
            State::Loading => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .bg(p.content_bg)
                .child(Icon::new(L::LoaderCircle).size(icon::XL).text_color(p.text_secondary))
                .child(div().text_sm().text_color(p.text_secondary).child(t!("Karşılaştırılıyor…")))
                .into_any_element(),
            State::Failed(e) => div().size_full().p_4().bg(p.content_bg).text_color(p.danger).child(e.clone()).into_any_element(),
            State::Photos([a, b]) => {
                v_flex()
                    .size_full()
                    .bg(p.content_bg)
                    .text_color(p.text)
                    .child(
                        h_flex().id("cmp-photos").flex_1().min_h_0().w_full()
                            .on_mouse_move(cx.listener(|v, ev, window, cx| v.pan_photos(ev, window, cx)))
                            .on_mouse_up(MouseButton::Left, cx.listener(|v, _, _, _| v.photo_drag = None))
                            .on_mouse_up_out(MouseButton::Left, cx.listener(|v, _, _, _| v.photo_drag = None))
                            .child(self.render_photo(0, &self.left, a, &p, cx))
                            .child(div().w(px(1.)).h_full().flex_shrink_0().bg(p.divider))
                            .child(self.render_photo(1, &self.right, b, &p, cx)),
                    )
                    .child(
                        bar(&p).justify_end()
                            .when(self.photo_zoom.at_native_size(), |bar| {
                                bar.child(div().mr_auto().min_w_0().truncate().child(t!("%100 (önizleme pikselleri)")))
                            })
                            .child(
                            rf_ui::a11y::button(div().id("cmp-bytes"), t!("Baytları karşılaştır")).rounded(theme::RADIUS_SM).px_2().py_1().hover(|s| s.bg(p.hover))
                                .child(t!("Baytları karşılaştır"))
                                .on_click(cx.listener(|v, _, _, cx| v.compare_bytes(cx))),
                        ),
                    )
                    .into_any_element()
            }
            State::Text(_) => self.render_text(&p, cx),
            State::Bytes(_) => self.render_bytes(&p, cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{hex_row, shown_line};

    #[test]
    fn photos_need_two_decodable_images_in_selection_order() {
        use std::path::Path;
        use std::sync::atomic::{AtomicBool, Ordering};
        let stop = AtomicBool::new(false);
        let (a, b) = (Path::new("second.JPG"), Path::new("first.nef"));
        assert_eq!(super::photo_pair([a, b], &stop, |p| Some(p.to_owned())), Some([a.to_owned(), b.to_owned()]));
        assert_eq!(super::photo_pair([a, Path::new("notes.txt")], &stop, |_| panic!()), None::<[(); 2]>);
        assert!(super::photo_pair([a, b], &stop, |p| (p == a).then_some(())).is_none());
        assert!(super::photo_pair([a, b], &stop, |p| {
            assert_eq!(p, a);
            stop.store(true, Ordering::Relaxed);
            Some(())
        }).is_none());
    }

    #[test]
    fn hex_rows_mark_the_bytes_that_differ() {
        let (hex, marks, text, text_marks) = hex_row(b"abcdefghij", b"abXdefghiJ");
        assert_eq!(hex, "61 62 63 64 65 66 67 68  69 6A");
        assert_eq!(marks.iter().map(|r| &hex[r.clone()]).collect::<Vec<_>>(), ["63", "6A"]);
        assert_eq!(text, "abcdefghij");
        assert_eq!(text_marks.iter().map(|r| &text[r.clone()]).collect::<Vec<_>>(), ["c", "j"]);
        // past the other file's end every byte differs; a control byte is a dot
        let (hex, marks, text, _) = hex_row(&[0x41, 0x00], &[0x41]);
        assert_eq!(hex, "41 00");
        assert_eq!(marks, [3..5]);
        assert_eq!(text, "A·");
        assert!(hex_row(&[], &[1, 2]).1.is_empty());
    }

    #[test]
    fn a_shown_line_keeps_its_changed_part_after_tabs() {
        let (line, span) = shown_line("\tx = 1", Some(5..6));
        assert_eq!(line, "    x = 1");
        assert_eq!(&line[span.unwrap()], "1");
        // exactly at the cut nothing is dropped, one character past it is
        let exact = "é".repeat(super::LINE_CUT);
        assert_eq!(shown_line(&exact, None).0, exact);
        assert_eq!(shown_line(&format!("{exact}x"), None).0, exact);
        let long = "é".repeat(super::LINE_CUT + 10);
        let (line, span) = shown_line(&long, Some(0..long.len()));
        assert_eq!(line.chars().count(), super::LINE_CUT);
        assert_eq!(span.unwrap(), 0..line.len());
    }

    #[test]
    fn the_widest_line_stops_at_the_cut() {
        assert_eq!(super::widest_line(["", "abc", "éé"].into_iter()), 3);
        let exact = "é".repeat(super::LINE_CUT);
        assert_eq!(super::widest_line([exact.as_str()].into_iter()), super::LINE_CUT);
        let over = "é".repeat(super::LINE_CUT + 500);
        assert_eq!(super::widest_line(["short", over.as_str(), "x"].into_iter()), super::LINE_CUT);
        // many bytes but few characters cannot beat a wider line
        let wide_bytes = "é".repeat(100);
        let plain = "a".repeat(150);
        assert_eq!(super::widest_line([plain.as_str(), wide_bytes.as_str()].into_iter()), 150);
    }
}
