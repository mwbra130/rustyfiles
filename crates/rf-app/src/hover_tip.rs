//! File-list item hover details card in its own never-activated, click-through popup window.
//! Shown above Windows preview handler windows (`rf_win::preview_host`). A short leave-grace timer keeps the card across
//! the gap between two rows or tiles; the next item hides it at once and waits its own dwell (issue 293).

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::*;
use rf_ui::look::Popup;
use rf_core::Entry;
use rf_win::dock::island;
use rf_win::dock::layout::Rect;
use rf_win::dock::panel as geo;
use rf_win::git::FileState;

use crate::glass_watch::{self, PopupGlass};
use crate::theme::{self, Palette};

/// How long the pointer must rest on an item before the card opens: the same second the toolkit tooltip waits (upstream 1bc04a08),
/// so a short stop while moving through a folder shows nothing.
pub const DWELL_MS: u64 = crate::folder_view::ITEM_TIP_DELAY.as_millis() as u64;
/// How long an open card stays up after leaving an item so crossing a row/tile gap onto the same item does not flicker.
pub const LEAVE_GRACE_MS: u64 = 120;
const LOOK_EVERY: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TipInput<K> {
    Item(Option<K>),
    /// The pointer left this item. Ignored when it is already on another one: the toolkit may report the new item's enter
    /// before the old item's leave, and that leave must not cancel the new item's wait.
    Leave(K),
    Press,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TipOutput<K> {
    Nothing,
    Show(K),
    Hide,
}

#[derive(Clone, Debug)]
pub struct HoverTipMachine<K> {
    shown: Option<K>,
    dwell: Option<(K, u64)>,
    leave_due: Option<u64>,
    on_item: Option<K>,
    suppressed: Option<K>,
}

impl<K> Default for HoverTipMachine<K> {
    fn default() -> Self {
        Self { shown: None, dwell: None, leave_due: None, on_item: None, suppressed: None }
    }
}

impl<K: Clone + PartialEq> HoverTipMachine<K> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn shown(&self) -> Option<&K> {
        self.shown.as_ref()
    }

    fn hide(&mut self) -> TipOutput<K> {
        self.dwell = None;
        self.leave_due = None;
        if self.shown.take().is_some() { TipOutput::Hide } else { TipOutput::Nothing }
    }

    pub fn dismiss(&mut self) -> TipOutput<K> {
        self.on_item = None;
        self.hide()
    }

    pub fn input(&mut self, now_ms: u64, input: TipInput<K>) -> TipOutput<K> {
        match input {
            TipInput::Press => {
                self.suppressed = self.on_item.clone();
                self.hide()
            }
            TipInput::Leave(k) => {
                if self.on_item.as_ref() == Some(&k) { self.input(now_ms, TipInput::Item(None)) } else { TipOutput::Nothing }
            }
            TipInput::Item(k) => {
                self.on_item = k.clone();
                if self.suppressed.is_some() && self.suppressed != k {
                    self.suppressed = None;
                }
                match (self.shown.clone(), k) {
                    (Some(cur), Some(next)) => {
                        self.leave_due = None;
                        self.dwell = None;
                        if cur == next {
                            TipOutput::Nothing
                        } else {
                            // Another item: the card goes at once and waits its own dwell for this one (a card for an item the
                            // pointer only passed over stayed a second, Ruchir's test 2026-12-05).
                            self.shown = None;
                            if self.suppressed.as_ref() != Some(&next) {
                                self.dwell = Some((next, now_ms.saturating_add(DWELL_MS)));
                            }
                            TipOutput::Hide
                        }
                    }
                    (Some(_), None) => {
                        self.dwell = None;
                        if self.leave_due.is_none() {
                            self.leave_due = Some(now_ms.saturating_add(LEAVE_GRACE_MS));
                        }
                        TipOutput::Nothing
                    }
                    (None, Some(next)) => {
                        self.leave_due = None;
                        if self.suppressed.as_ref() == Some(&next) {
                            self.dwell = None;
                            TipOutput::Nothing
                        } else {
                            self.dwell = Some((next, now_ms.saturating_add(DWELL_MS)));
                            TipOutput::Nothing
                        }
                    }
                    (None, None) => {
                        self.dwell = None;
                        self.leave_due = None;
                        TipOutput::Nothing
                    }
                }
            }
        }
    }

    pub fn tick(&mut self, now_ms: u64) -> TipOutput<K> {
        if let Some(due) = self.leave_due
            && now_ms >= due
        {
            self.leave_due = None;
            if self.on_item.is_none() {
                return self.hide();
            }
        }
        if let Some((ref k, due)) = self.dwell
            && now_ms >= due
        {
            let k = k.clone();
            self.dwell = None;
            if self.on_item.as_ref() == Some(&k) && self.suppressed.as_ref() != Some(&k) {
                self.shown = Some(k.clone());
                return TipOutput::Show(k);
            }
        }
        TipOutput::Nothing
    }

    pub fn deadline(&self) -> Option<u64> {
        match (self.leave_due, self.dwell.as_ref().map(|(_, d)| *d)) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }
}

/// A text's width in narrow characters: a Chinese, Japanese or Korean character (and a full-width form) is about two. Counted
/// as one each, a Chinese card was measured half as wide as it is and lost its right padding (issue 1466).
fn text_units(s: &str) -> usize {
    s.chars()
        .map(|c| {
            let u = c as u32;
            let wide = matches!(u, 0x1100..=0x115F | 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xA000..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x20000..=0x3FFFD);
            if wide { 2 } else { 1 }
        })
        .sum()
}

/// Logical size `(width, height)` for `item_tip_card` plus card padding and border.
pub fn estimate_card_size(title: &str, rows: &[(&'static str, String)], has_git: bool) -> (f32, f32) {
    let longest_row = rows.iter().map(|(l, v)| text_units(l) + text_units(v) + 4).max().unwrap_or(0);
    let chars = text_units(title).max(longest_row);
    let w = (chars as f32 * 7.2 + 44.0).clamp(220.0, 360.0);
    let title_lines = ((text_units(title) as f32 * 7.8) / (w - 36.0)).ceil().clamp(1.0, 3.0);
    let row_count = rows.len() + usize::from(has_git);
    // A long value (a folder's path) wraps in its column and the card must be as tall as that: the window was made one line a
    // row high and the path's second line was cut off (Discord, 2026-12-09, a Russian card). The value column is the card's width
    // less its padding, the label column (TIP_LABEL_W) and the gap; text_xs runs about 6.8 px a character, wider for Cyrillic.
    let value_w = (w - 24.0 - 96.0 - 12.0).max(60.0);
    let wrapped: f32 = rows.iter().map(|(_, v)| ((text_units(v) as f32 * 6.8) / value_w).ceil().max(1.0) - 1.0).sum();
    let h = 20.0 + title_lines * 20.0 + if row_count > 0 { 17.0 + row_count as f32 * 20.0 + wrapped * 16.0 } else { 0.0 };
    (w, h.max(44.0))
}

/// Screen rectangle (device px) near `cursor`, flipped left/up if needed and clamped to `work`.
pub fn place_tip(cursor: (i32, i32), size_logical: (f32, f32), scale: f32, work: Rect) -> Rect {
    let s = scale.max(0.5);
    let w = (size_logical.0 * s).round() as i32;
    let h = (size_logical.1 * s).round() as i32;
    let ox = (14.0 * s).round() as i32;
    let oy = (18.0 * s).round() as i32;
    let mut left = cursor.0 + ox;
    if left + w > work.right {
        left = cursor.0 - w - ox;
    }
    let mut top = cursor.1 + oy;
    if top + h > work.bottom {
        top = cursor.1 - h - (8.0 * s).round() as i32;
    }
    let max_left = (work.right - w).max(work.left);
    let max_top = (work.bottom - h).max(work.top);
    left = left.clamp(work.left, max_left);
    top = top.clamp(work.top, max_top);
    Rect { left, top, right: left + w, bottom: top + h }
}

pub type ItemTipKey = (isize, String);

#[derive(Clone)]
pub struct ItemTipData {
    /// The list to tell when the card opens for a folder whose size should be measured then (`FolderView::hover_card_opened`).
    pub measure: Option<gpui::WeakEntity<crate::folder_view::FolderView>>,
    pub entry: Entry,
    pub path: Option<PathBuf>,
    pub folder_size: Option<String>,
    pub media: Vec<(&'static str, String)>,
    pub git: Option<FileState>,
    pub dark: bool,
    pub owner_hwnd: isize,
    pub scale: f32,
    pub work: Rect,
    pub display: Option<DisplayId>,
}

struct Made {
    handle: WindowHandle<HoverTipView>,
    hwnd: isize,
}

struct HoverTipHost {
    machine: HoverTipMachine<ItemTipKey>,
    anchor: Option<(ItemTipKey, ItemTipData)>,
    shown_data: Option<ItemTipData>,
    made: Option<Made>,
    t0: Instant,
    timer: Option<Task<()>>,
    looker: Option<Task<()>>,
    shown: bool,
    generation: u64,
}

impl Global for HoverTipHost {}

fn host_g(cx: &mut App) -> &mut HoverTipHost {
    if !cx.has_global::<HoverTipHost>() {
        cx.set_global(HoverTipHost {
            machine: HoverTipMachine::new(),
            anchor: None,
            shown_data: None,
            made: None,
            t0: Instant::now(),
            timer: None,
            looker: None,
            shown: false,
            generation: 0,
        });
    }
    cx.global_mut::<HoverTipHost>()
}

pub fn hover(anchor: Option<(ItemTipKey, ItemTipData)>, cx: &mut App) {
    // (Linux: the card is a window of its own, which a Wayland compositor places where it wants: tiled beside the app, issue 2)
    if cfg!(target_os = "linux") {
        return;
    }
    let input = match anchor {
        Some((key, data)) => {
            host_g(cx).anchor = Some((key.clone(), data));
            TipInput::Item(Some(key))
        }
        None => TipInput::Item(None),
    };
    feed(input, cx);
}

/// The pointer left the item with this key (see `TipInput::Leave`).
pub fn hover_leave(key: ItemTipKey, cx: &mut App) {
    if cx.has_global::<HoverTipHost>() {
        feed(TipInput::Leave(key), cx);
    }
}

pub fn update_media(path: &PathBuf, media: Vec<(&'static str, String)>, cx: &mut App) {
    if !cx.has_global::<HoverTipHost>() {
        return;
    }
    if let Some((_, ref mut d)) = cx.global_mut::<HoverTipHost>().anchor
        && d.path.as_ref() == Some(path)
    {
        d.media = media.clone();
    }
    let Some(h) = cx.try_global::<HoverTipHost>() else { return };
    if !h.shown {
        return;
    }
    let Some(mut data) = h.shown_data.clone().filter(|d| d.path.as_ref() == Some(path)) else {
        return;
    };
    data.media = media;
    let Some(key) = h.machine.shown().cloned() else { return };
    host_g(cx).shown_data = Some(data);
    cx.defer(move |cx| show_now(key, true, cx));
}

/// A folder's size changed while its card is up or about to be (Settings › "Calculate a folder's size on hover"): the running total
/// goes into the card as it grows, as in the Size column. Nothing happens when the text is the one the card has.
pub fn update_folder_size(path: &PathBuf, size: Option<String>, cx: &mut App) {
    if !cx.has_global::<HoverTipHost>() {
        return;
    }
    if let Some((_, ref mut d)) = cx.global_mut::<HoverTipHost>().anchor
        && d.path.as_ref() == Some(path)
    {
        d.folder_size = size.clone();
    }
    let Some(h) = cx.try_global::<HoverTipHost>() else { return };
    if !h.shown {
        return;
    }
    let Some(mut data) = h.shown_data.clone().filter(|d| d.path.as_ref() == Some(path) && d.folder_size != size) else {
        return;
    };
    data.folder_size = size;
    let Some(key) = h.machine.shown().cloned() else { return };
    host_g(cx).shown_data = Some(data);
    cx.defer(move |cx| show_now(key, true, cx));
}

pub fn press(cx: &mut App) {
    if cx.has_global::<HoverTipHost>() {
        feed(TipInput::Press, cx);
    }
}

pub fn dismiss(cx: &mut App) {
    if !cx.has_global::<HoverTipHost>() {
        return;
    }
    let out = cx.global_mut::<HoverTipHost>().machine.dismiss();
    act(out, cx);
    rearm(cx);
}

pub fn shutdown(cx: &mut App) {
    if !cx.has_global::<HoverTipHost>() {
        return;
    }
    let host = cx.remove_global::<HoverTipHost>();
    if let Some(m) = host.made {
        let _ = m.handle.update(cx, |v, window, cx| {
            v.on_hidden(cx);
            window.remove_window();
        });
    }
}

fn feed(input: TipInput<ItemTipKey>, cx: &mut App) {
    let host = host_g(cx);
    let now = host.t0.elapsed().as_millis() as u64;
    let out = host.machine.input(now, input);
    act(out, cx);
    rearm(cx);
}

fn act(out: TipOutput<ItemTipKey>, cx: &mut App) {
    match out {
        TipOutput::Show(key) => {
            cx.spawn(async move |cx| {
                cx.update(|cx| show_now(key, false, cx));
            })
            .detach();
        }
        TipOutput::Hide => {
            cx.spawn(async move |cx| {
                let Some((handle, hwnd)) = cx.update(hide_begin) else { return };
                geo::hide(hwnd);
                cx.update(|cx| {
                    let _ = handle.update(cx, |v, _, cx| v.on_hidden(cx));
                });
            })
            .detach();
        }
        TipOutput::Nothing => {}
    }
}

fn rearm(cx: &mut App) {
    let (due, now) = {
        let host = host_g(cx);
        (host.machine.deadline(), host.t0.elapsed().as_millis() as u64)
    };
    let timer = due.map(|due| {
        let wait = due.saturating_sub(now);
        cx.spawn(async move |cx| {
            cx.background_executor().timer(Duration::from_millis(wait)).await;
            cx.update(tick);
        })
    });
    host_g(cx).timer = timer;
}

fn tick(cx: &mut App) {
    let Some(host) = cx.try_global::<HoverTipHost>() else { return };
    let now = host.t0.elapsed().as_millis() as u64;
    let out = cx.global_mut::<HoverTipHost>().machine.tick(now);
    act(out, cx);
    rearm(cx);
}

fn ensure_window(data: &ItemTipData, cx: &mut App) -> Option<(WindowHandle<HoverTipView>, isize)> {
    if let Some(m) = cx.try_global::<HoverTipHost>().and_then(|h| h.made.as_ref()).cloned()
        && m.handle.update(cx, |_, _, _| ()).is_ok()
    {
        return Some((m.handle, m.hwnd));
    }
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(260.), px(120.))))),
        display_id: data.display,
        titlebar: None,
        focus: false,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };
    let handle = cx.open_window_sync(opts, move |_, cx| cx.new(|_| HoverTipView::new())).ok()?;
    let hwnd = handle
        .update(cx, |_, window, _| crate::look::window::hwnd_of(window))
        .ok()
        .filter(|h| *h != 0)?;
    if let Err(e) = island::make_popup(hwnd) {
        log::warn!("hover_tip: could not style popup window: {e:#}");
    }
    rf_win::window::set_click_through(hwnd);
    // (a popup of ours stays out of the screen the glass bends, or the glass would show the card behind itself)
    crate::glass::keep_out_of_capture(hwnd);
    host_g(cx).made = Some(Made { handle, hwnd });
    Some((handle, hwnd))
}

impl Clone for Made {
    fn clone(&self) -> Self {
        Self { handle: self.handle, hwnd: self.hwnd }
    }
}

fn show_now(key: ItemTipKey, is_swap: bool, cx: &mut App) {
    let Some(h) = cx.try_global::<HoverTipHost>() else { return };
    if h.machine.shown() != Some(&key) {
        return;
    }
    if crate::fluent_menu::is_open(cx) {
        dismiss(cx);
        return;
    }
    let Some(data) = h
        .anchor
        .as_ref()
        .filter(|(k, _)| k == &key)
        .map(|(_, d)| d.clone())
        .or_else(|| is_swap.then(|| h.shown_data.clone()).flatten())
    else {
        return;
    };
    if data.owner_hwnd == 0 || rf_win::dock::foreground_root() != data.owner_hwnd {
        dismiss(cx);
        return;
    }
    let Some((handle, hwnd)) = ensure_window(&data, cx) else { return };
    let Some(cursor) = geo::cursor() else {
        dismiss(cx);
        return;
    };
    let rows = match data.path.as_ref() {
        Some(p) => crate::preview::item_property_rows(p, &data.entry, data.folder_size.clone(), &data.media),
        None => Vec::new(),
    };
    let size_logical = estimate_card_size(data.entry.shown(), &rows, data.git.is_some());
    let (scale, work) = (data.scale, data.work);
    let generation = {
        let host = host_g(cx);
        host.generation += 1;
        host.shown = true;
        host.shown_data = Some(data.clone());
        host.generation
    };
    let owner_hwnd = data.owner_hwnd;
    let dark = data.dark;
    if !is_swap && let (Some(list), Some(path)) = (data.measure.clone(), data.path.clone()) {
        let _ = list.update(cx, |v, cx| v.hover_card_opened(&path, cx));
    }
    let _ = handle.update(cx, |v, _, cx| v.set_data(data, size_logical.0, generation, cx));
    cx.spawn(async move |cx| {
        // Wait for a frame every time so the new item is laid out before the window is moved and resized.
        let _ = handle.update(cx, |_, window, _| window.refresh());
        cx.background_executor().timer(Duration::from_millis(17)).await;
        if cx.update(|cx| {
            cx.try_global::<HoverTipHost>().is_none_or(|h| h.generation != generation)
                || crate::fluent_menu::is_open(cx)
                || rf_win::dock::foreground_root() != owner_hwnd
        }) {
            return;
        }
        // Measured, not estimated: wrapped values (a long Location path) made the estimated window too short and cut
        // the last row (Git).
        let measured = handle.update(cx, |v, _, _| v.measured(generation)).ok().flatten();
        let h = measured.map_or(size_logical.1, window_height_for);
        let rect = place_tip(cursor, (size_logical.0, h), scale, work);
        rf_win::window::set_dark_mode(hwnd, dark);
        // A hidden window is not drawn, so a card shown from hidden has no measurement yet. It is cloaked until it has
        // drawn and measured, so the card appears at its measured height instead of visibly growing from the estimate.
        if measured.is_none() {
            rf_win::window::set_cloaked(hwnd, true);
            geo::show_at(hwnd, rect);
            let _ = handle.update(cx, |_, window, _| window.refresh());
            cx.background_executor().timer(Duration::from_millis(34)).await;
            let after = handle.update(cx, |v, _, _| v.measured(generation)).ok().flatten();
            let (same_generation, current) = cx.update(|cx| {
                cx.try_global::<HoverTipHost>().map_or((false, false), |h| (h.generation == generation, h.generation == generation && h.shown))
            });
            if let Some(m) = after.filter(|_| current).map(window_height_for).filter(|m| (m - h).abs() >= 1.0) {
                geo::show_at(hwnd, place_tip(cursor, (size_logical.0, m), scale, work));
            }
            // A newer show owns the window and uncloaks it itself; a dismissed tip is hidden anyway.
            if same_generation {
                rf_win::window::set_cloaked(hwnd, false);
            }
        } else {
            // Safety net: an interrupted earlier show must not leave the window cloaked.
            rf_win::window::set_cloaked(hwnd, false);
            geo::show_at(hwnd, rect);
        }
        // over a window that shows glass the card is glass too, as menus and flyouts are (it was the one opaque card over it)
        let liquid = crate::glass::liquid(owner_hwnd);
        let _ = handle.update(cx, |v, _, cx| v.on_shown(hwnd, dark, liquid, cx));
        cx.update(|cx| start_looking(generation, owner_hwnd, cx));
    })
    .detach();
}

fn hide_begin(cx: &mut App) -> Option<(WindowHandle<HoverTipView>, isize)> {
    let h = cx.try_global::<HoverTipHost>()?;
    if h.machine.shown().is_some() || !h.shown {
        return None;
    }
    let made = h.made.as_ref()?;
    let (handle, hwnd) = (made.handle, made.hwnd);
    let h = cx.global_mut::<HoverTipHost>();
    h.shown = false;
    let gone = h.shown_data.take();
    h.generation += 1;
    h.looker = None;
    // the card is gone: a walk it started stops (`FolderView::hover_card_closed`)
    if let Some(d) = gone
        && let (Some(list), Some(path)) = (d.measure, d.path)
    {
        let _ = list.update(cx, |v, cx| v.hover_card_closed(&path, cx));
    }
    Some((handle, hwnd))
}

fn start_looking(generation: u64, owner_hwnd: isize, cx: &mut App) {
    let task = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(LOOK_EVERY).await;
            if !cx.update(|cx| look_once(generation, owner_hwnd, cx)) {
                break;
            }
        }
    });
    let host = host_g(cx);
    if host.generation == generation {
        host.looker = Some(task);
    }
}

fn look_once(generation: u64, owner_hwnd: isize, cx: &mut App) -> bool {
    let Some(h) = cx.try_global::<HoverTipHost>() else { return false };
    if !h.shown || h.generation != generation {
        return false;
    }
    if crate::fluent_menu::is_open(cx) || rf_win::dock::foreground_root() != owner_hwnd {
        dismiss(cx);
        return false;
    }
    if let (Some(c), Some([l, t, r, b])) = (geo::cursor(), rf_win::window::rect_of(owner_hwnd)) {
        if c.0 < l || c.0 >= r || c.1 < t || c.1 >= b {
            dismiss(cx);
            return false;
        }
    }
    true
}

/// Window logical height for a measured card content height: plus 2 * 8 vertical padding and 2 * 1 border, rounded up.
fn window_height_for(content_h: f32) -> f32 {
    (content_h + 18.0).ceil()
}

pub struct HoverTipView {
    data: Option<ItemTipData>,
    /// The glass behind the card while it is shown over a window with glass (`None`: the plain card fill).
    glass: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    tip_w: f32,
    generation: u64,
    probe: Rc<Cell<Option<(u64, f32)>>>,
}

impl HoverTipView {
    fn new() -> Self {
        Self { data: None, glass: None, _watch: None, tip_w: 220.0, generation: 0, probe: Rc::new(Cell::new(None)) }
    }

    fn set_data(&mut self, data: ItemTipData, tip_w: f32, generation: u64, cx: &mut Context<Self>) {
        self.data = Some(data);
        self.tip_w = tip_w;
        self.generation = generation;
        self.probe.set(None);
        cx.notify();
    }

    /// The content height measured for `generation`, if the card was laid out for that item already.
    fn measured(&self, generation: u64) -> Option<f32> {
        self.probe.get().filter(|(g, _)| *g == generation).map(|(_, h)| h)
    }

    /// Shown: the glass goes on when the window it belongs to shows glass, and comes off when that window no longer does.
    fn on_shown(&mut self, hwnd: isize, dark: bool, liquid: bool, cx: &mut Context<Self>) {
        if liquid && self.glass.is_none() {
            self.glass = Some(PopupGlass::start(hwnd, dark));
            self._watch = Some(glass_watch::watch(cx, |this: &mut Self| this.glass.as_mut()));
        } else if !liquid && self.glass.is_some() {
            self.glass = None;
            self._watch = None;
        }
        cx.notify();
    }

    fn on_hidden(&mut self, cx: &mut Context<Self>) {
        // (the glass comes off with the card, as a dock tip's does: nothing is captured or drawn for a hidden window)
        self.glass = None;
        self._watch = None;
        self.data = None;
        cx.notify();
    }
}

impl Render for HoverTipView {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let Some(d) = &self.data else {
            return div().size_full().into_any_element();
        };
        let p = Palette::for_window(window);
        let surface = if self.glass.is_some() { Popup::Glass } else { Popup::Card };
        let card = crate::folder_view::item_tip_card(&d.entry, d.path.as_ref(), d.folder_size.clone(), &d.media, d.git, &p, window, self.tip_w);
        let probe = self.probe.clone();
        let generation = self.generation;
        // The fixed width (window width minus padding and border) makes the measured height the one the final window gets,
        // even while the window still has the previous item's size; the column keeps the height from being shrunk to it.
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_start()
            .rounded(theme::RADIUS)
            .bg(p.popup_fill(surface, self.glass.as_ref()))
            .border_1()
            .border_color(p.border)
            .px(px(10.))
            .py(px(8.))
            .child(
                div()
                    .relative()
                    .w(px(self.tip_w - 22.))
                    .flex_shrink_0()
                    .child(
                        canvas(
                            move |b, _, _| probe.set(Some((generation, f32::from(b.size.height)))),
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    )
                    .child(card),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_chinese_card_is_measured_wide_enough() {
        // issue 1466: Chinese characters are about twice as wide as Latin ones
        assert_eq!(super::text_units("ab"), 2);
        assert_eq!(super::text_units("文件"), 4);
        let (latin, _) = super::estimate_card_size("abcdefghijklmnopqrst", &[], false);
        let (chinese, _) = super::estimate_card_size("文件夹文件夹文件夹文件夹文件夹文件夹文件夹", &[], false);
        assert!(chinese > latin);
    }

    use super::{DWELL_MS as D, HoverTipMachine, Rect, TipInput, TipOutput, estimate_card_size, place_tip};

    #[test]
    fn a_long_path_makes_the_card_taller() {
        let short = estimate_card_size("resources", &[("Тип", "Папка".into()), ("Расположение", r"C:\Cloud".into())], false);
        let long = estimate_card_size(
            "resources",
            &[("Тип", "Папка".into()), ("Расположение", r"C:\Cloud\Yandex.Disk\Protocol2077\CFxOwl\txData\resources\more\and\more".into())],
            false,
        );
        assert!(long.1 >= short.1 + 16.0, "{short:?} {long:?}");
    }

    #[test]
    fn window_height_adds_padding_and_border_and_rounds_up() {
        assert_eq!(super::window_height_for(100.0), 118.0);
        assert_eq!(super::window_height_for(100.2), 119.0);
    }

    #[test]
    fn dwell_opens_after_the_dwell_and_not_before() {
        let mut m = HoverTipMachine::new();
        assert_eq!(m.input(0, TipInput::Item(Some(1))), TipOutput::Nothing);
        assert_eq!(m.tick(D - 1), TipOutput::Nothing);
        assert_eq!(m.tick(D), TipOutput::Show(1));
        assert_eq!(m.shown(), Some(&1));
    }

    #[test]
    fn dismiss_cancels_pending_and_visible_cards() {
        let mut m = HoverTipMachine::new();
        m.input(0, TipInput::Item(Some(1)));
        assert_eq!(m.dismiss(), TipOutput::Nothing);
        assert_eq!(m.tick(D), TipOutput::Nothing);
        m.input(D, TipInput::Item(Some(1)));
        assert_eq!(m.tick(2 * D), TipOutput::Show(1));
        assert_eq!(m.dismiss(), TipOutput::Hide);
        assert_eq!(m.tick(3 * D), TipOutput::Nothing);
    }

    #[test]
    fn moving_to_another_item_hides_at_once_and_waits_the_dwell_again() {
        let mut m = HoverTipMachine::new();
        m.input(0, TipInput::Item(Some(1)));
        assert_eq!(m.tick(D), TipOutput::Show(1));
        assert_eq!(m.input(D + 20, TipInput::Item(Some(2))), TipOutput::Hide);
        assert_eq!(m.shown(), None);
        assert_eq!(m.tick(D + 20 + D - 1), TipOutput::Nothing);
        assert_eq!(m.tick(D + 20 + D), TipOutput::Show(2));
        assert_eq!(m.shown(), Some(&2));
    }

    #[test]
    fn brief_gap_keeps_the_card_but_the_next_item_hides_it_and_a_long_gap_hides() {
        let mut m = HoverTipMachine::new();
        m.input(0, TipInput::Item(Some(1)));
        assert_eq!(m.tick(D), TipOutput::Show(1));
        assert_eq!(m.input(D + 50, TipInput::Item(None)), TipOutput::Nothing);
        assert_eq!(m.tick(D + 120), TipOutput::Nothing);
        assert_eq!(m.input(D + 130, TipInput::Item(Some(2))), TipOutput::Hide);
        assert_eq!(m.input(D + 200, TipInput::Item(None)), TipOutput::Nothing);
        assert_eq!(m.tick(D + 320), TipOutput::Nothing);

        let mut m = HoverTipMachine::new();
        m.input(0, TipInput::Item(Some(1)));
        assert_eq!(m.tick(D), TipOutput::Show(1));
        assert_eq!(m.input(D + 50, TipInput::Item(None)), TipOutput::Nothing);
        assert_eq!(m.tick(D + 170), TipOutput::Hide);
    }

    #[test]
    fn a_late_leave_of_the_old_item_does_not_cancel_the_new_items_wait() {
        let mut m = HoverTipMachine::new();
        m.input(0, TipInput::Item(Some(1)));
        assert_eq!(m.tick(D), TipOutput::Show(1));
        // moving up: item 2 reports its enter before item 1 reports its leave
        assert_eq!(m.input(D + 20, TipInput::Item(Some(2))), TipOutput::Hide);
        assert_eq!(m.input(D + 20, TipInput::Leave(1)), TipOutput::Nothing);
        assert_eq!(m.tick(2 * D + 20), TipOutput::Show(2));
        // the real leave of item 2 still counts
        assert_eq!(m.input(2 * D + 30, TipInput::Leave(2)), TipOutput::Nothing);
        assert_eq!(m.tick(2 * D + 150), TipOutput::Hide);
    }

    #[test]
    fn press_hides_and_suppresses_until_leave() {
        let mut m = HoverTipMachine::new();
        m.input(0, TipInput::Item(Some(1)));
        assert_eq!(m.tick(D), TipOutput::Show(1));
        assert_eq!(m.input(D + 10, TipInput::Press), TipOutput::Hide);
        m.input(D + 20, TipInput::Item(Some(1)));
        assert_eq!(m.tick(D + 500), TipOutput::Nothing);
        m.input(D + 510, TipInput::Item(Some(2)));
        assert_eq!(m.tick(2 * D + 510), TipOutput::Show(2));
    }

    #[test]
    fn place_tip_flips_and_clamps_within_monitor_work_area() {
        let work = Rect { left: 1920, top: 0, right: 3840, bottom: 1040 };
        let r = place_tip((3800, 1020), (300.0, 140.0), 1.0, work);
        assert!(r.right <= work.right && r.left >= work.left);
        assert!(r.bottom <= work.bottom && r.top >= work.top);
    }
}
