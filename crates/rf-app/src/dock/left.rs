//! The left island: the Windows logo (opens the Start menu), the search field (opens rustyfiles' quick search) and, at its right end,
//! the weather: for the PC's position when "Konumumu kullan" is on and Windows gives it, else for the city the user typed in Settings
//! (the order is in `rf_win::weather_location`).
//!
//! ON A SECONDARY MONITOR (`mon` is not the home dock) the island has the logo and the search and no weather (that is the primary
//! monitor's); on a narrow monitor the search field is a button as big as the logo (`rf_win::dock::monitors::content`). The pinned
//! apps that are not running stand at its right end on every monitor when the setting says so (issue 3072).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rf_ui::{Icon, IconName as L};
use gpui::*;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};
use rf_win::dock::monitors::{Content, Search};
use rf_win::dock::panel as geo;
use rf_win::dock::status_order;
use rf_win::weather::{Observation, Outcome};
use rf_win::weather_location::LocatedWeather;

use super::backdrop::IslandGlass;
use super::host::{Kind, MonId};
use super::plan::{self, WeatherPicture};
use super::start_button::{self, StartButton};
use super::weather_text;
use crate::t;

pub struct LeftIsland {
    glass: Rc<RefCell<IslandGlass>>,
    /// The monitor whose dock this island is on.
    mon: MonId,
    /// The search shows as a field or, on a narrow secondary monitor, as a button (what the host's layout last said).
    search: Search,
    city: String,
    /// The weather is for the PC's position (the city is the fallback).
    location: bool,
    /// Show the temperature in Fahrenheit instead of Celsius (issue 3632).
    fahrenheit: bool,
    weather: Option<Observation>,
    /// The display has room for the condition line under the temperature (see `plan::condition_line_fits`); on a narrow display it is
    /// the first thing to go.
    condition_room: bool,
    /// Bumped whenever the source changes: a weather task of an older source ends when it sees it.
    weather_gen: u64,
    /// The width last reported to the host (logical px).
    reported: f32,
    /// The Start button's states and motion (`start_button.rs`), and the clock its events are timed on.
    button: StartButton,
    search_button: StartButton,
    t0: Instant,
    /// How many launchers stand at the island's right end: the pinned apps that are not running, with `Settings::dock_pins_left` (this
    /// dock's middle island holds them and tells this one, `MiddleIsland::set_left_pins`).
    pins_n: usize,
    /// Custom width in dock units from dragging the island's right edge (`0.0`: automatic width).
    custom_width: f32,
    /// Active edge resize drag, if any.
    resize: Option<ResizeDrag>,
    custom_icon_key: (String, u32),
    custom_icon_gen: u64,
    custom_icon: Option<start_button::CustomIcon>,
    icon_timer_armed: bool,
    /// A launcher that is pressed, and in the hand once the pointer has moved: what a drag to the middle island, or to another place
    /// among the launchers, carries.
    carry: Option<Carry>,
    carry_watch: Option<gpui::Task<()>>,
    /// The release that ended a carry is not a click on the launcher it began on.
    swallow_click: bool,
    /// Shared-window row dimensions, in logical px. The middle island is the only owner of its glass and hit region.
    shared_room: (f32, f32),
    /// Live dock magnification state from `MiddleIsland` when merged: `(pointer_in_leading, presence, strength)`.
    shared_mag: Option<(f32, f32, rf_win::dock::magnify::Strength)>,
    shared_sq_icon: f32,
    shared_compact: bool,
    shared_baseline: f32,
}

/// A pressed launcher. `moving`: the pointer has left the place of the press, so it is a drag and no longer a click.
struct Carry {
    app: rf_win::dock::DockApp,
    /// Its place among the launchers, and the gap between two of them it would be let go in now (a drag over the launchers).
    index: usize,
    target: Option<usize>,
    picture: Option<std::sync::Arc<RenderImage>>,
    from: (i32, i32),
    moving: bool,
    ghost: Option<rf_win::dock::ghost::Ghost>,
}

/// How far the pointer has to move from the press before a launcher is in the hand (screen px, each way).
const CARRY_START: i32 = 6;

/// Whether the pointer at `at` has left the press at `from` far enough for a drag.
fn carry_begins(from: (i32, i32), at: (i32, i32)) -> bool {
    (at.0 - from.0).abs() > CARRY_START || (at.1 - from.1).abs() > CARRY_START
}

/// Whether a screen point (device px) is on a dock's left island: inside its glass, and the window under the pointer is the island's
/// own (where another program's window covers the island, that window is what the pointer is on). What an icon dragged out of the
/// middle island is let go over.
pub(super) fn at_screen(at: Option<(i32, i32)>, cx: &App) -> bool {
    island_at_screen(Kind::Left, at, cx)
}

/// [`at_screen`] for the islands of one kind: what a launcher dragged out of the left island is let go over is the middle one.
fn island_at_screen(kind: Kind, at: Option<(i32, i32)>, cx: &App) -> bool {
    super::host::dock_monitors(cx).into_iter().any(|(mon, _)| {
        let Some((_, hwnd)) = super::host::island_window_on(mon, kind, cx) else { return false };
        rf_win::dock::startdrag::dropped_on_island(at, super::host::visible_glass_rect_on(mon, kind, cx)) && !rf_win::window::other_window_at_cursor(hwnd)
    })
}

/// An edge drag that sizes the island: where the pointer and the width were when it began, and the px a dock unit takes.
#[derive(Clone, Copy)]
struct ResizeDrag {
    start_cursor: i32,
    start_width: f32,
    unit: f32,
}

/// Maximum non-overlapping left-island length (dock units) that keeps `MIN_GAP` beside the middle and right islands.
fn max_left_width(display_units: f32, right_units: f32, middle_units: f32, min_width: f32) -> f32 {
    use rf_win::dock::layout::{MARGIN_SIDE, MIN_GAP};
    let reserved = 2.0 * MARGIN_SIDE + 2.0 * MIN_GAP + right_units + middle_units;
    (display_units - reserved).max(min_width)
}

/// Target 0-based index among `len` launchers when dropping before insertion slot `insert`, or `None` for a no-op.
fn drop_destination(len: usize, from: usize, insert: usize) -> Option<usize> {
    if from >= len || !status_order::drop_moves(from, insert) {
        return None;
    }
    Some(if insert > from { insert - 1 } else { insert }.min(len - 1))
}

/// A launcher's square, the space between two, and the space before the first (dock units).
const PIN: f32 = plan::BUTTON;
const PIN_GAP: f32 = 4.0;
const PIN_START_GAP: f32 = plan::WEATHER_GAP;

/// What `n` launchers add to the island's width.
pub(super) fn pins_extra(n: usize) -> f32 {
    if n == 0 { 0.0 } else { PIN_START_GAP + n as f32 * PIN + (n - 1) as f32 * PIN_GAP }
}

/// The island's width with `pins` launchers at its right end, on the home dock and on the others alike (issue 3072).
fn island_width(base: f32, pins: usize) -> f32 {
    base + pins_extra(pins)
}

/// The launchers' boxes after a row `base` wide: the first stands where the row's trailing padding was, with the start gap before it,
/// and the last ends one padding before the island's edge.
fn pin_boxes_from(base: f32, pins: usize) -> Vec<[f32; 4]> {
    let x0 = base - plan::SIDE_PAD + PIN_START_GAP;
    let y = (rf_win::dock::layout::SIDE_HEIGHT - PIN) / 2.0;
    (0..pins).map(|i| [x0 + i as f32 * (PIN + PIN_GAP), y, PIN, PIN]).collect()
}

impl LeftIsland {
    pub fn new(glass: Rc<RefCell<IslandGlass>>, mon: MonId, city: &str, location: bool, content: Content, cx: &mut Context<Self>) -> Self {
        let mut me = LeftIsland {
            glass,
            mon,
            search: content.search,
            city: String::new(),
            location: false,
            fahrenheit: cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_weather_fahrenheit),
            weather: None,
            condition_room: true,
            weather_gen: 0,
            reported: if mon.is_home() { plan::left_width(None) } else { plan::left_width_secondary(content.search) },
            button: StartButton::new(),
            search_button: StartButton::new(),
            t0: Instant::now(),
            pins_n: 0,
            custom_width: if mon.is_home() { cx.try_global::<crate::settings::Settings>().map_or(0.0, |s| s.dock_left_width.max(0.0)) } else { 0.0 },
            resize: None,
            custom_icon_key: (String::new(), 0),
            custom_icon_gen: 0,
            custom_icon: None,
            icon_timer_armed: false,
            carry: None,
            carry_watch: None,
            swallow_click: false,
            shared_room: (0.0, 0.0),
            shared_mag: None,
            shared_sq_icon: 1.0,
            shared_compact: false,
            shared_baseline: 12.0,
        };
        me.sync_hover_grow(cx);
        me.set_weather_source(city, location, cx);
        me
    }

    pub fn width(&self) -> f32 {
        island_width(self.base_width(), self.pins_n)
    }

    pub(super) fn rehost(&mut self, glass: Rc<RefCell<IslandGlass>>, cx: &mut Context<Self>) {
        self.glass = glass;
        cx.notify();
    }

    pub(super) fn set_shared_room(&mut self, length: f32, height: f32) {
        self.shared_room = (length, height);
    }

    pub(super) fn set_shared_magnify(&mut self, pointer: Option<f32>, presence: f32, strength: rf_win::dock::magnify::Strength, sq_icon: f32, compact: bool, baseline: f32) {
        self.shared_sq_icon = sq_icon.clamp(0.4, 1.0);
        self.shared_compact = compact;
        self.shared_baseline = baseline.max(0.0);
        self.shared_mag = pointer
            .filter(|_| presence > 0.001 && strength != rf_win::dock::magnify::Strength::Off)
            .map(|p| (p, presence, strength));
    }

    fn merged_icon_size(sq_icon: f32) -> f32 {
        plan::MERGED_ICON * sq_icon.clamp(0.4, 1.0)
    }

    /// Length (in dock units) reclaimed from Start / Search icon when compact thin mode shrinks them by `sq_icon`.
    pub(super) fn leading_compact_removed(&self, sq_icon: f32, cx: &App) -> f32 {
        let icon = Self::merged_icon_size(sq_icon);
        if icon >= plan::MERGED_ICON - 0.01 {
            return 0.0;
        }
        let vertical = super::host::vertical(cx);
        let shown = plan::shown_search(self.search);
        let show_logo = vertical || self.mon.is_home() || plan::secondary_logo(shown);
        let button = vertical || shown == Some(Search::Button);
        let icons = usize::from(show_logo) + usize::from(shown.is_some() && button);
        icons as f32 * (plan::MERGED_ICON - icon)
    }

    /// Extra length (in dock units) wanted by the merged leading icons (Start, Search icon, left launchers) under magnification.
    pub(super) fn leading_magnify_extra(&self, pointer: f32, presence: f32, strength: rf_win::dock::magnify::Strength, sq_icon: f32, compact: bool, cx: &App) -> f32 {
        if presence <= 0.001 || strength == rf_win::dock::magnify::Strength::Off {
            return 0.0;
        }
        let vertical = super::host::vertical(cx);
        let shown = plan::shown_search(self.search);
        let show_logo = vertical || self.mon.is_home() || plan::secondary_logo(shown);
        let button = vertical || shown == Some(Search::Button);
        let base_icon = Self::merged_icon_size(sq_icon);
        let slot_w = if compact { base_icon } else { plan::MERGED_ICON };
        let mut cur = plan::MERGED_PAD;
        let mut extra = 0.0f32;
        if show_logo {
            let f = rf_win::dock::magnify::factor(pointer - (cur + slot_w / 2.0), strength, presence);
            extra += (f - 1.0) * base_icon;
            cur += slot_w;
        }
        if shown.is_some() {
            if show_logo {
                cur += plan::merged_gap();
            }
            if button {
                let f = rf_win::dock::magnify::factor(pointer - (cur + slot_w / 2.0), strength, presence);
                extra += (f - 1.0) * base_icon;
            }
        }
        if self.pins_n > 0 {
            let removed = if compact { self.leading_compact_removed(sq_icon, cx) } else { 0.0 };
            let mut pcur = self.wanted_length(cx) - removed - pins_extra(self.pins_n) - plan::left_trailing_pad(true) + PIN_START_GAP;
            for i in 0..self.pins_n {
                if i > 0 {
                    pcur += PIN_GAP;
                }
                let f = rf_win::dock::magnify::factor(pointer - (pcur + PIN / 2.0), strength, presence);
                extra += (f - 1.0) * PIN;
                pcur += PIN;
            }
        }
        extra.max(0.0)
    }

    /// How many launchers stand at the island's right end (the pinned apps that are not running, with `dock_pins_left`).
    pub(super) fn pins(&self) -> usize {
        self.pins_n
    }

    /// The width without the launchers: the padding, the logo, the search, the weather on the home dock, the padding.
    fn base_width(&self) -> f32 {
        if !self.mon.is_home() {
            // (no weather here: it is the primary monitor's)
            return plan::left_width_secondary(self.search);
        }
        let temp = self.weather.map(|o| o.text_in(self.fahrenheit));
        plan::left_width_lines(temp.as_deref(), self.condition_text())
    }

    /// The left button went down on a launcher. Nothing shows yet: it is a click until the pointer moves away. From here the pointer
    /// and the button are looked at every 16 ms (a frame; the dock's windows hold no keyboard, and the release may come anywhere on
    /// the screen): once the pointer has moved the launcher is in the hand, its picture follows the pointer
    /// (`rf_win::dock::ghost`), the middle island lights up under it, and letting go over that island makes the app a pin there
    /// again. Escape, or letting go anywhere else, puts it back. Not with "Lock the icons" on.
    /// The pointer came onto a launcher (`on`) or left it: a running app's windows show in the Dock's preview, as over the middle
    /// island's icons, with the same rules (this dock is the active one, no panel open, nothing in the hand).
    fn launcher_hover(&mut self, on: bool, app: &rf_win::dock::DockApp, picture: &Option<std::sync::Arc<RenderImage>>, window: &Window, cx: &mut Context<Self>) {
        if !on {
            super::hover_preview::icon_hover(None, cx);
            return;
        }
        if !app.running() || self.carry.is_some() || super::panel::is_open(cx) || !super::host::claim_active(self.mon, cx) {
            return;
        }
        // (the preview stands over the pointer's place on the launcher: the launcher's box is not kept)
        let pointer = window.mouse_position();
        let origin = window.bounds().origin;
        let along = if super::host::vertical(cx) { f32::from(origin.y) + f32::from(pointer.y) } else { f32::from(origin.x) + f32::from(pointer.x) };
        super::hover_preview::icon_hover(
            Some(super::hover_preview::IconInfo {
                app: app.clone(),
                icon: picture.clone(),
                icon_small: picture.clone(),
                anchor_x: along * window.scale_factor(),
                // The left island's launchers do not magnify: the preview stands a small step over the glass.
                reach: 0.0,
                glass: self.glass.clone(),
            }),
            cx,
        );
    }

    fn launcher_pressed(&mut self, index: usize, app: rf_win::dock::DockApp, picture: Option<std::sync::Arc<RenderImage>>, cx: &mut Context<Self>) {
        self.swallow_click = false;
        if cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_lock_icons) {
            return;
        }
        let Some(from) = rf_win::dock::panel::cursor() else { return };
        self.carry = Some(Carry { app, index, target: None, picture, from, moving: false, ghost: None });
        self.carry_watch = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(16)).await;
                if !matches!(this.update(cx, |me, cx| me.carry_tick(cx)), Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// One look at the pointer while a launcher is pressed or in the hand. False: it is over.
    fn carry_tick(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(c) = self.carry.as_mut() else { return false };
        let at = rf_win::dock::panel::cursor();
        if rf_win::dock::dragkeys::escape_down() {
            self.end_carry(false, cx);
            return false;
        }
        if !rf_win::dock::panel::any_button_down() {
            let (moving, index) = (c.moving, c.index);
            let drop = moving && island_at_screen(Kind::Middle, at, cx);
            let place = at.filter(|_| moving && !drop).and_then(|at| self.pin_target(at, cx)).and_then(|insert| drop_destination(self.pins_n, index, insert));
            self.end_carry(drop, cx);
            if let Some(to) = place
                && let Some(mid) = super::host::middle_island_on(self.mon, cx)
            {
                // the reorder comes back into this island through pins_changed, so it waits until this update has ended (issue 7233)
                cx.defer(move |cx| mid.update(cx, |m, cx| m.reorder_left_pin(index, to, cx)));
            }
            return false;
        }
        let Some(at) = at else { return true };
        if !c.moving {
            if !carry_begins(c.from, at) {
                return true;
            }
            c.moving = true;
            self.swallow_click = true;
            c.ghost = c.picture.as_ref().and_then(|img| {
                let size = img.size(0);
                img.as_bytes(0).and_then(|px| rf_win::dock::ghost::Ghost::show(px, size.width.0 as u32, size.height.0 as u32, at))
            });
        } else if let Some(g) = &c.ghost {
            g.move_to(at);
        }
        let target = self.pin_target(at, cx);
        if let Some(c) = self.carry.as_mut()
            && c.target != target
        {
            c.target = target;
            cx.notify();
        }
        // the middle island is where it can go: outlined from the first step, lit when the pointer is over it
        super::drop_hint::show(super::drop_hint::hint(true, island_at_screen(Kind::Middle, Some(at), cx)), super::drop_hint::Hint::Off, cx);
        true
    }

    /// The launcher is let go: over the middle island (`drop`) it becomes a pin there again; anywhere else nothing changes.
    fn end_carry(&mut self, drop: bool, cx: &mut Context<Self>) {
        let Some(c) = self.carry.take() else { return };
        if c.moving {
            super::drop_hint::clear(cx);
            cx.notify();
        }
        if drop {
            super::own_pins::unpin_left_to_middle(c.app, cx);
        }
    }

    /// The middle island has `n` launchers for this island now (issue 137): it takes its new width and draws them.
    pub fn pins_changed(&mut self, n: usize, cx: &mut Context<Self>) {
        if self.pins_n != n {
            self.pins_n = n;
            self.report_width(cx);
        }
        cx.notify();
    }

    /// The launchers' boxes (dock units from the glass's top left corner), at the right end of the island: right after the rest of the
    /// row, or further on when the user made the island wider.
    fn pin_boxes(&self, cx: &App) -> Vec<[f32; 4]> {
        pin_boxes_from(self.wanted_length(cx) - pins_extra(self.pins_n), self.pins_n)
    }

    /// The gap among the launchers a point of the screen (device px) is at, as an insertion slot; `None` away from them.
    fn pin_target(&self, cursor: (i32, i32), cx: &App) -> Option<usize> {
        if self.pins_n == 0 {
            return None;
        }
        let cursor = if super::host::vertical(cx) { (cursor.1, cursor.0) } else { cursor };
        let glass = rf_win::dock::layout::edge_axes(super::host::current_glass_rect_on(self.mon, Kind::Left, cx)?, super::host::dock_edge(cx));
        let unit = super::host::side_unit_on(self.mon, cx)?;
        let u = |v: f32| rf_win::dock::layout::px(v, unit);
        let (first, gap, button) = (glass.right - u(plan::SIDE_PAD) - u(pins_extra(self.pins_n) - PIN_START_GAP), u(PIN_GAP), u(PIN));
        let near = cursor.1 >= glass.top && cursor.1 < glass.bottom && cursor.0 >= first - (button + gap) && cursor.0 < glass.right;
        near.then(|| status_order::drop_index(first, gap, &vec![button; self.pins_n], cursor.0))
    }

    /// The custom dock width changed on disk (e.g. from another window): update outside an active drag.
    pub fn width_setting_changed(&mut self, cx: &mut Context<Self>) {
        if !self.mon.is_home() || self.resize.is_some() {
            return;
        }
        let next = cx.try_global::<crate::settings::Settings>().map_or(0.0, |s| s.dock_left_width.max(0.0));
        if (self.custom_width - next).abs() > 0.5 {
            self.custom_width = next;
            self.report_width(cx);
            cx.notify();
        }
    }

    /// The button went down on the island's right edge: the edge follows the pointer until it is let go. A double click gives the
    /// automatic width back.
    fn resize_down(&mut self, click_count: usize, cx: &mut Context<Self>) {
        if !self.mon.is_home() || self.carry.is_some() {
            return;
        }
        if click_count >= 2 {
            self.resize = None;
            self.custom_width = 0.0;
            self.report_width(cx);
            crate::settings::update(cx, |s| s.dock_left_width = 0.0);
            cx.notify();
            return;
        }
        if self.resize.is_some() {
            return;
        }
        let Some(at) = geo::cursor() else { return };
        let start_cursor = if super::host::vertical(cx) { at.1 } else { at.0 };
        let unit = super::host::side_unit_on(self.mon, cx).unwrap_or(1.0).max(0.01);
        self.resize = Some(ResizeDrag { start_cursor, start_width: self.wanted_length(cx), unit });
        cx.notify();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(16)).await;
                if !this.update(cx, |me, cx| me.resize_poll(cx)).unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    fn resize_poll(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(r) = self.resize else { return false };
        let vertical = super::host::vertical(cx);
        let cursor = geo::cursor().map_or(r.start_cursor, |c| if vertical { c.1 } else { c.0 });
        let delta = (cursor - r.start_cursor) as f32 / r.unit;
        let (min_w, max_w) = self.width_bounds(cx);
        let next = (r.start_width + delta).clamp(min_w, max_w);
        let down = geo::any_button_down();
        // (pushed back to its content, or pressed and not moved: the width stays automatic)
        self.custom_width = if !down && next <= min_w + 2.0 { 0.0 } else { next };
        self.report_width(cx);
        cx.notify();
        if !down {
            self.resize = None;
            let saved = self.custom_width;
            crate::settings::update(cx, move |s| s.dock_left_width = saved);
        }
        down
    }

    /// The condition in words, when there is weather and the display has room for the line.
    fn condition_text(&self) -> Option<&'static str> {
        self.weather.filter(|_| self.condition_room).and_then(|o| weather_text::code_label(o.code))
    }

    /// Works out whether the display has room for the condition line (told by the host's last layout). True when that changed, so the
    /// island's width has to be reported again.
    fn sync_room(&mut self, cx: &App) -> bool {
        let Some(o) = self.weather else { return false };
        let Some(label) = weather_text::code_label(o.code) else { return false };
        let Some((display, right, middle)) = super::host::weather_room(cx) else { return false };
        let fits = plan::condition_line_fits(display, right, middle, plan::left_width_lines(Some(&o.text_in(self.fahrenheit)), Some(label)));
        std::mem::replace(&mut self.condition_room, fits) != fits
    }

    fn now_ms(&self) -> u64 {
        self.t0.elapsed().as_millis() as u64
    }

    fn sync_hover_grow(&mut self, cx: &App) {
        self.button.set_speed(super::plan::animation_speed(cx.try_global::<crate::settings::Settings>()));
        let grow = cx.try_global::<crate::settings::Settings>().is_none_or(|s| start_hover_grows(s.dock_hover()));
        self.button.set_hover_grow(!super::host::leading_is_merged(self.mon, cx) && (grow), self.now_ms(), crate::settings::animations());
    }

    /// Where the pointer is now relative to the logo (told by the probe in `render` on every mouse move and when the pointer leaves
    /// the window). The toolkit's own hover callback is not used: it reports the pointer as gone on the first mouse move while a
    /// button is down on the element, even one pixel inside it, which would end the press before the button comes up.
    fn logo_pointer(&mut self, inside: bool, cx: &mut Context<Self>) {
        self.sync_hover_grow(cx);
        if inside == self.button.is_hovered() {
            return;
        }
        let (now, animate) = (self.now_ms(), crate::settings::animations());
        if inside {
            self.button.enter(now, animate);
        } else {
            self.button.leave(now, animate);
        }
        cx.notify();
    }

    fn logo_press(&mut self, cx: &mut Context<Self>) {
        let (now, animate) = (self.now_ms(), crate::settings::animations());
        self.button.press(now, animate);
        cx.notify();
    }

    /// The mouse button came up on the logo (`inside`) or somewhere else after going down on it.
    fn logo_release(&mut self, inside: bool, cx: &mut Context<Self>) {
        if !self.button.is_pressed() {
            return;
        }
        let (now, animate) = (self.now_ms(), crate::settings::animations());
        self.button.release(now, inside, animate);
        cx.notify();
    }

    pub fn panel_changed(&mut self, open: bool, search: bool, cx: &mut Context<Self>) {
        let (now, animate) = (self.now_ms(), crate::settings::animations());
        let speed = super::plan::animation_speed(cx.try_global::<crate::settings::Settings>());
        self.button.set_speed(speed);
        self.search_button.set_speed(speed);
        start_button::panel_buttons(&mut self.button, &mut self.search_button, open, search, now, animate);
        cx.notify();
    }

    /// The grown panel takes over drawing the field, using the same animation clock as this island.
    pub(super) fn search_scale(&self, window: &mut Window) -> f32 {
        let now = self.now_ms();
        if self.search_button.moving(now) {
            window.request_animation_frame();
        }
        self.search_button.frames(now)[0].scale
    }

    /// Opens the dock's glass context menu anchored at the current cursor X position.
    fn open_glass_menu(&self, cx: &mut App) {
        let Some((x, y)) = rf_win::dock::panel::cursor() else { return };
        let merged = super::host::leading_is_merged(self.mon, cx);
        super::island_menu::open(
            super::island_menu::MenuRequest {
                kind: if merged { Kind::Middle } else { Kind::Left },
                spot: super::island_menu::Spot::Glass,
                mon: self.mon,
                offered: Vec::new(),
                tray: false,
                anchor_x: if merged && super::host::vertical(cx) { y as f32 } else { x as f32 },
                glass: self.glass.clone(),
                ime: None,
            },
            cx,
        );
    }

    /// A right click at `at` (the window's logical px): on the island's empty glass (or anywhere on the island with Shift held) it
    /// opens the dock's menu; on the logo or a pinned launcher without Shift it is theirs and does nothing here.
    fn right_click(&mut self, at: Point<Pixels>, shift: bool, cx: &mut Context<Self>) {
        // While the glass has grown into the Start panel this row is its bottom row, under the panel's own content: a right click on
        // its empty glass is not a request for the dock's menu.
        if super::grow_host::island_fade(self.mon, Kind::Left, cx).is_some() {
            return;
        }
        if shift {
            self.open_glass_menu(cx);
            return;
        }
        if self.on_glass(at, cx) {
            self.open_glass_menu(cx);
        }
    }

    /// A left press at `at` (the window's logical px), the `clicks`-th press in a row: the second of a double click on the island's empty
    /// glass shows the desktop (again: brings the windows back), as the dock's own menu says beside "Masaüstünü göster" - the gesture
    /// lived only in the right island's strip, so this island's "Çift tık" promised something it never did (issue 1835).
    fn left_down(&mut self, at: Point<Pixels>, clicks: usize, cx: &mut Context<Self>) {
        // While the glass has grown into the Start panel this row is its bottom row, under the panel's own content: a press on its
        // empty glass belongs to the panel, not to the dock.
        if super::grow_host::island_fade(self.mon, Kind::Left, cx).is_some() {
            return;
        }
        if clicks == 2 && self.on_glass(at, cx) {
            crate::shell::keylayer::toggle_show_desktop();
        }
    }

    /// Whether `at` (the window's logical px) is the island's empty glass: not the logo, the field, the weather or a pinned launcher,
    /// whose boxes mirror the row below (`empty.rs::left_controls`; change one, change both). Both the right click that opens the dock's
    /// menu and the left double click that shows the desktop ask this, so they agree on what "the glass" is.
    fn on_glass(&self, at: Point<Pixels>, cx: &App) -> bool {
        let k = super::host::side_size_on(self.mon, cx);
        let [ml, mt, ..] = super::host::insets_on(self.mon, Kind::Left, cx).margins;
        let point = ((f32::from(at.x) - ml) / k, (f32::from(at.y) - mt) / k);
        let vertical = super::host::vertical(cx);
        let point = if vertical { (point.1, point.0) } else { point };
        let controls = if vertical {
            let mut c = super::empty::left_controls_secondary(Search::Button);
            let start = self.wanted_length(cx) - plan::SIDE_PAD - pins_extra(self.pins_n) + PIN_START_GAP;
            c.extend((0..self.pins_n).map(|i| [start + i as f32 * (PIN + PIN_GAP), (rf_win::dock::layout::SIDE_HEIGHT - PIN) / 2.0, PIN, PIN]));
            c
        } else {
            let mut c = if self.mon.is_home() { super::empty::left_controls() } else { super::empty::left_controls_secondary(self.search) };
            c.extend(self.pin_boxes(cx));
            c
        };
        // (the Start button takes the whole end of the island, see `render`)
        let start = vertical || self.mon.is_home() || plan::secondary_logo(plan::shown_search(self.search));
        if start && point.0 < plan::SIDE_PAD + plan::LOGO {
            return false;
        }
        super::empty::side_is_empty(self.wanted_length(cx), super::host::side_height_on(self.mon, cx), &controls, point)
    }

    /// Tells the host the width the content needs now. Also while the Start panel is grown out of this island: the row stays as it is
    /// and the panel's field stands at the island's left edge plus a fixed offset, so a weather text that comes in meanwhile only
    /// widens the island's window, and the host's layout works the growth out again for it like for any island (`panel::layout_applied`).
    /// The search setting changed: the island is drawn again and tells the host its new width.
    pub fn search_setting_changed(&mut self, cx: &mut Context<Self>) {
        self.report_width(cx);
        cx.notify();
    }

    /// The shortest the island can be (its content) and the longest (what the other islands leave).
    fn width_bounds(&self, cx: &App) -> (f32, f32) {
        let min_w = self.auto_length(cx);
        let max_w = super::host::weather_room(cx).map_or_else(|| min_w.max(self.custom_width), |(d, r, m)| max_left_width(d, r, m, min_w));
        (min_w, max_w)
    }

    /// The island's length: what the content needs, or the one the user dragged it to within the bounds.
    fn wanted_length(&self, cx: &App) -> f32 {
        if !self.mon.is_home() || super::host::leading_is_merged(self.mon, cx) || self.custom_width <= 0.0 {
            return self.auto_length(cx);
        }
        let (min_w, max_w) = self.width_bounds(cx);
        self.custom_width.clamp(min_w, max_w)
    }

    fn auto_length(&self, cx: &App) -> f32 {
        let temp = self.weather.map(|o| o.text_in(self.fahrenheit));
        plan::left_length(self.mon.is_home(), self.search, super::host::vertical(cx), super::host::leading_is_merged(self.mon, cx), temp.as_deref(), self.condition_text())
            + pins_extra(self.pins_n)
    }

    fn report_width(&mut self, cx: &mut Context<Self>) {
        // (the host counts the launchers in what this island wants, so on a narrow monitor the search gives way before the middle
        // island is squeezed: issue 3072)
        super::host::set_left_pins(self.mon, self.pins_n, cx);
        self.sync_room(cx);
        let wanted = self.wanted_length(cx);
        if let Some(w) = width_to_report(self.reported, wanted) {
            // (the host has no dock for this island yet while it is made: a width it did not take is asked for again, issue 2192)
            let taken = super::host::set_width(self.mon, Kind::Left, w, cx);
            self.reported = plan::remembered_width(self.reported, w, taken);
        }
    }

    /// The host's layout may have changed what this island holds (the search field or a button, by the monitor's width): true when it
    /// did, so the width has to be reported again.
    fn sync_content(&mut self, cx: &App) -> bool {
        let search = super::host::content_on(self.mon, cx).search;
        std::mem::replace(&mut self.search, search) != search
    }

    /// The temperature unit changed (Celsius / Fahrenheit, issue 3632): recompute width and repaint without re-fetching.
    pub fn set_weather_fahrenheit(&mut self, fahrenheit: bool, cx: &mut Context<Self>) {
        if self.fahrenheit == fahrenheit {
            return;
        }
        self.fahrenheit = fahrenheit;
        self.sync_room(cx);
        self.report_width(cx);
        cx.notify();
    }

    /// The weather's source changed (or is set for the first time): the city, or the switch for the PC's position. With neither, no
    /// weather is shown and no request of any kind is made (Windows' location service is not asked either).
    pub fn set_weather_source(&mut self, city: &str, location: bool, cx: &mut Context<Self>) {
        let city = city.trim().to_string();
        if city == self.city && location == self.location && self.weather_gen != 0 {
            return;
        }
        self.weather_gen += 1;
        self.city = city.clone();
        self.location = location;
        self.weather = None;
        self.report_width(cx);
        cx.notify();
        if city.is_empty() && !location {
            return;
        }
        let generation = self.weather_gen;
        cx.spawn(async move |this, cx| {
            let mut feed = LocatedWeather::new(&city, location);
            let mut failures = 0u32;
            // when the reading on the screen was fetched (see `plan::keeps_last_reading`)
            let mut good_at: Option<Instant> = None;
            loop {
                // Still the city the user wants? Checked before every request, also after the long wait: a city that was cleared or
                // changed while this task slept must not cost one more request.
                if !matches!(this.update(cx, |me, _| me.weather_gen == generation), Ok(true)) {
                    break;
                }
                // the requests block (and so does Windows' answer about the position): a worker thread; the feed comes back with what it holds
                let (back, outcome) = cx
                    .background_executor()
                    .spawn(async move {
                        let o = feed.poll();
                        (feed, o)
                    })
                    .await;
                feed = back;
                failures = if matches!(outcome, Outcome::Failed) { failures + 1 } else { 0 };
                let observation = outcome.observation();
                let keep = plan::keeps_last_reading(location, &outcome, good_at.map(|t| t.elapsed()));
                if observation.is_some() {
                    good_at = Some(Instant::now());
                }
                let alive = this.update(cx, |me, cx| {
                    if me.weather_gen != generation {
                        return false;
                    }
                    // a miss of the position-based weather leaves the last reading (and the island's width) as it is
                    if !keep {
                        me.weather = observation;
                        me.report_width(cx);
                        cx.notify();
                    }
                    true
                });
                if !matches!(alive, Ok(true)) {
                    break;
                }
                cx.background_executor().timer(plan::next_weather_refresh(&outcome, failures)).await;
            }
        })
        .detach();
    }
}

/// How far the search field stands above the foot of the shared island's icons (dock units), so that its middle is on theirs. Less than
/// zero when the icons are lower than the field, as in a thin dock: held at zero, the field stood on their foot and stuck out above.
fn field_lift(icon: f32) -> f32 {
    (icon - plan::SEARCH_H) * 0.5
}

/// The width (logical px) to tell the host, if any: the content's width when it differs from the one told last.
fn width_to_report(reported: f32, wanted: f32) -> Option<f32> {
    ((wanted - reported).abs() > 0.5).then_some(wanted)
}

/// Natural colour for each weather icon (warm golden sun, luminous lunar moon, cool rain/snow),
/// tuned for legibility on both dark and light glass surfaces.
fn weather_icon_color(p: WeatherPicture, dark: bool) -> Hsla {
    let hex = match (p, dark) {
        (WeatherPicture::Sun, true) => 0xFBBF24,
        (WeatherPicture::Sun, false) => 0xD97706,
        (WeatherPicture::CloudSun, true) => 0xF59E0B,
        (WeatherPicture::CloudSun, false) => 0xB45309,
        (WeatherPicture::Moon, true) => 0xC7DCFF,
        (WeatherPicture::Moon, false) => 0x4B6399,
        (WeatherPicture::CloudMoon, true) => 0xA5C0F0,
        (WeatherPicture::CloudMoon, false) => 0x475E8E,
        (WeatherPicture::Cloud | WeatherPicture::Fog, true) => 0xCBD5E1,
        (WeatherPicture::Cloud | WeatherPicture::Fog, false) => 0x64748B,
        (WeatherPicture::Drizzle | WeatherPicture::Rain, true) => 0x60A5FA,
        (WeatherPicture::Drizzle | WeatherPicture::Rain, false) => 0x2563EB,
        (WeatherPicture::Snow | WeatherPicture::Hail, true) => 0xBAE6FD,
        (WeatherPicture::Snow | WeatherPicture::Hail, false) => 0x0284C7,
        (WeatherPicture::Thunder, true) => 0xFACC15,
        (WeatherPicture::Thunder, false) => 0xCA8A04,
    };
    rgb(hex).into()
}

/// Temperature-appropriate colour (freezing icy blue → cold blue → cool teal → mild green →
/// warm amber → hot orange → extreme red-orange), tuned for dark and light glass surfaces.
fn temperature_color(temp_c: f32, dark: bool) -> Hsla {
    let hex = if !temp_c.is_finite() {
        if dark { 0xE2E8F0 } else { 0x334155 }
    } else if temp_c <= 0.0 {
        if dark { 0x7DD3FC } else { 0x0284C7 }
    } else if temp_c <= 12.0 {
        if dark { 0x60A5FA } else { 0x2563EB }
    } else if temp_c <= 19.0 {
        if dark { 0x5EEAD4 } else { 0x0D9488 }
    } else if temp_c <= 26.0 {
        if dark { 0x86EFAC } else { 0x16A34A }
    } else if temp_c <= 31.0 {
        if dark { 0xFCD34D } else { 0xD97706 }
    } else if temp_c <= 36.0 {
        if dark { 0xFB923C } else { 0xEA580C }
    } else {
        if dark { 0xF87171 } else { 0xDC2626 }
    };
    rgb(hex).into()
}

fn picture_icon(p: WeatherPicture) -> L {
    match p {
        WeatherPicture::Sun => L::Sun,
        WeatherPicture::Moon => L::Moon,
        WeatherPicture::CloudSun => L::CloudSun,
        WeatherPicture::CloudMoon => L::CloudMoon,
        WeatherPicture::Cloud => L::Cloud,
        WeatherPicture::Fog => L::CloudFog,
        WeatherPicture::Drizzle => L::CloudDrizzle,
        WeatherPicture::Rain => L::CloudRain,
        WeatherPicture::Snow => L::CloudSnow,
        WeatherPicture::Thunder => L::CloudLightning,
        WeatherPicture::Hail => L::CloudHail,
    }
}


/// Follows the pointer over the logo's `bounds` for the frame being painted: every mouse move says whether it is inside, and the
/// pointer leaving the window says it is not. Mouse capture while a button is down keeps the moves coming from outside the window.
fn pointer_probe(me: Entity<LeftIsland>, bounds: Bounds<Pixels>, window: &mut Window) {
    let moved = me.clone();
    window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
        if phase == DispatchPhase::Bubble {
            let inside = bounds.contains(&e.position);
            moved.update(cx, |l, cx| l.logo_pointer(inside, cx));
        }
    });
    window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
        if phase == DispatchPhase::Bubble {
            me.update(cx, |l, cx| l.logo_pointer(false, cx));
        }
    });
}

/// Keep the slot fixed while the magnifier moves so the text and adjacent buttons stay put.
pub(super) fn search_icon(size: f32, scale: f32, color: Hsla) -> Div {
    div().size(px(size)).flex_shrink_0().flex().items_center().justify_center()
        .child(div().flex_shrink_0().size(px(size * scale)).child(Icon::new(L::Search).size(px(size * scale)).text_color(color)))
}

/// Whether a click is a primary activation (a left mouse click, a key, or a touch that was not held): GPUI's `on_click`
/// delivers non-left mouse clicks too, so controls that also handle a right click must ignore them (issue 3470).
pub(super) fn is_left_click(ev: &ClickEvent) -> bool {
    match ev {
        ClickEvent::Mouse(click) => click.down.button == MouseButton::Left && click.up.button == MouseButton::Left,
        ClickEvent::Keyboard(_) => true,
        ClickEvent::Touch(click) => !click.long_press,
    }
}

/// What a click on the Start button does on `mon`'s dock: our Start panel opens or closes, or (ours switched off) Windows' Start,
/// by the Windows key. The screen's bottom-left corner does the same (`corners.rs`).
pub(super) fn press_start(mon: MonId, cx: &mut App) {
    if own_start(cx) {
        super::panel::toggle_start_on(mon, cx);
    } else {
        rf_win::dock::triggers::start_menu();
    }
}

/// Whether the logo and the search field open our own Start panel (the setting "rustyfiles Başlat menüsünü kullan"; on by default).
fn own_start(cx: &App) -> bool {
    cx.try_global::<crate::settings::Settings>().is_none_or(|s| s.dock_own_start)
}

/// Whether hovering the Start logo grows it: follows the dock's magnification strength so both `Off` and `Highlight` keep it still (#3368).
fn start_hover_grows(magnify: crate::settings::DockMagnify) -> bool {
    magnify.strength() != rf_win::dock::magnify::Strength::Off
}

/// The island's small text: the toolkit's own `text_sm` at the default size (so the default dock is exactly what it was, whatever
/// that style's value is), and 14 dock units times the size factor at any other size.
fn text_14<E: Styled>(el: E, k: f32) -> E {
    if k == 1.0 { el.text_sm() } else { el.text_size(px(14. * k)) }
}

impl LeftIsland {
    fn sync_custom_icon(&mut self, path: &str, px_size: u32, cx: &mut Context<Self>) {
        let trimmed = path.trim();
        let is_svg = std::path::Path::new(trimmed).extension().is_some_and(|e| e.eq_ignore_ascii_case("svg"));
        let key_px = if is_svg { px_size.clamp(24, 256) } else { 0 };
        if self.custom_icon_key.0 == trimmed && self.custom_icon_key.1 == key_px {
            return;
        }
        let path_changed = self.custom_icon_key.0 != trimmed;
        self.custom_icon_key = (trimmed.to_string(), key_px);
        self.custom_icon_gen = self.custom_icon_gen.wrapping_add(1);
        let seq = self.custom_icon_gen;
        if trimmed.is_empty() {
            self.custom_icon = None;
            return;
        }
        if path_changed {
            self.custom_icon = None;
        }
        let path_owned = trimmed.to_string();
        let decode_px = px_size.clamp(24, 256);
        cx.spawn(async move |this, cx| {
            let media = cx.background_executor().spawn(async move { start_button::load_custom_icon_media(&path_owned, decode_px) }).await;
            let _ = this.update(cx, |me, cx| {
                if me.custom_icon_gen == seq {
                    me.custom_icon = media;
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

impl Render for LeftIsland {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // (an island places its clicks, its magnification and its region from its left edge: it is not mirrored for a right-to-left
        // language, as a dock reads the same both ways; `i18n::set`)
        window.keep_left_to_right(true);
        // only the island whose Start panel is open shows what is typed in it (the others keep their word)
        let typed = (super::host::active(cx) == self.mon).then(|| super::panel::typed_text(cx)).flatten();
        let (pal, fallback) = super::host::frame_palette(&self.glass, window);
        // (while this row stands on the Start panel's grown glass it takes the panel's tone, not its own; issue 4160)
        let pal = if super::grow_host::island_fade(self.mon, Kind::Left, cx).is_some() { super::panel::palette(cx) } else { pal };
        let pressed = pal.pressed_fill().hsla();
        // (a button held down on the search field: a plate stronger than the hover's, so that the press can be seen)
        let plate = pal.press_plate().hsla();
        let drop_fill = pal.hover_fill().hsla();
        let secondary = pal.text_secondary().hsla();

        // the Start button: the plate, the logo's size and whether more frames are needed all come from its states at this moment
        self.sync_hover_grow(cx);
        let now = self.now_ms();
        let frames = self.button.frames(now);
        if self.button.moving(now) {
            window.request_animation_frame();
        }
        // a layout that changed the display's room (a monitor, a size) may take the condition line away or give it back: the width is
        // reported again from a task, never from inside this render
        if self.sync_room(cx) | self.sync_content(cx)
            || super::host::left_width_on(self.mon, cx).and_then(|w| width_to_report(w, self.wanted_length(cx))).is_some() {
            cx.spawn(async move |this, cx| {
                let _ = this.update(cx, |me, cx| me.report_width(cx));
            })
            .detach();
        }
        let scale_factor = window.scale_factor();
        // While the panel's glass has grown out of this island (grow_host.rs) the island's own glass is put away and the island paints no
        // fill of its own; the row itself stays exactly as it is (the logo, the weather), except that the search field is the panel's
        // now: the island's window is never activated and cannot take keys, so the panel draws its own field in this place.
        let grown = super::grow_host::island_fade(self.mon, Kind::Left, cx);
        let fallback = fallback && grown.is_none();
        let field_hidden = grown.is_some_and(|g| g.field_hidden);
        // the panel's field widens over the weather's room while the Start panel is open: the weather fades with the glass's motion
        let weather_alpha = grown.map_or(1.0, |g| g.weather);
        if grown.is_some_and(|g| g.moving) {
            window.request_animation_frame();
        }
        // every length below is a dock unit (the default size's logical px) times the side islands' size factor
        let merged = super::host::leading_is_merged(self.mon, cx);
        let k = if merged {
            let (length, height) = self.shared_room;
            super::host::size_on(self.mon, cx)
                .min(length / self.wanted_length(cx).max(1.0))
                .min(height / rf_win::dock::layout::SIDE_HEIGHT)
                .max(0.01)
        } else {
            super::host::side_size_on(self.mon, cx)
        };
        let me = cx.entity();
        let mon = self.mon;
        let logo_glass = self.glass.clone();
        use rf_win::dock::layout::DockEdge;
        let edge = super::host::dock_edge(cx);
        let vertical = edge.is_vertical();
        let shown = plan::shown_search(self.search);
        let show_logo = vertical || self.mon.is_home() || plan::secondary_logo(shown);
        let button = vertical || shown == Some(Search::Button);
        let compact_thin = merged && self.shared_compact;
        let lead_pad = if merged { plan::MERGED_PAD } else { plan::SIDE_PAD };
        let lead_gap = if merged { plan::merged_gap() } else { plan::LOGO_GAP };
        let merged_base = Self::merged_icon_size(self.shared_sq_icon);
        let logo_base = if merged { merged_base } else { plan::LOGO };
        let search_btn_base = if merged { merged_base } else { plan::SEARCH_BUTTON };
        let slot_w = if merged && !compact_thin { plan::MERGED_ICON } else { logo_base };
        let non_compact_pad = if merged && !compact_thin { (plan::MERGED_ICON - logo_base).max(0.0) * 0.5 } else { 0.0 };
        let shared_mag = if merged { self.shared_mag } else { None };
        let mag_at = |center: f32| -> f32 {
            match shared_mag {
                Some((p, presence, strength)) => rf_win::dock::magnify::factor(p - center, strength, presence),
                None => 1.0,
            }
        };
        let logo_mag = if show_logo { mag_at(plan::MERGED_PAD + slot_w / 2.0) } else { 1.0 };
        let search_center = plan::MERGED_PAD + if show_logo { slot_w + plan::merged_gap() } else { 0.0 } + slot_w / 2.0;
        let search_mag = if shown.is_some() && button { mag_at(search_center) } else { 1.0 };
        let compact_removed = if compact_thin { self.leading_compact_removed(self.shared_sq_icon, cx) } else { 0.0 };
        let pins_base = if self.pins_n > 0 { self.wanted_length(cx) - compact_removed - pins_extra(self.pins_n) - plan::left_trailing_pad(merged) + PIN_START_GAP } else { 0.0 };
        let logo_size = logo_base * logo_mag;
        let logo_k = k * (logo_size / plan::LOGO);
        let start_icon_path = cx.try_global::<crate::settings::Settings>().map(|s| s.dock_start_icon.clone()).unwrap_or_default();
        let peak_mul = if merged { (plan::MERGED_ICON / plan::LOGO) * rf_win::dock::magnify::MAX_PEAK } else { 1.0 };
        let icon_px = ((plan::LOGO * k * scale_factor * start_button::OVERSHOOT * peak_mul).ceil() as u32).clamp(24, 256);
        self.sync_custom_icon(&start_icon_path, icon_px, cx);
        let logo_el = if let Some(media) = self.custom_icon.as_ref() {
            let (img, next_ms) = if crate::settings::animations() {
                media.frame_at(now)
            } else {
                (&media.frames[0].image, None)
            };
            if let Some(wait_ms) = next_ms
                && !self.icon_timer_armed
            {
                self.icon_timer_armed = true;
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_millis(wait_ms.clamp(16, 2000))).await;
                    let _ = this.update(cx, |me, cx| {
                        me.icon_timer_armed = false;
                        cx.notify();
                    });
                })
                .detach();
            }
            start_button::custom_logo(img.clone(), frames, logo_k, scale_factor).into_any_element()
        } else {
            start_button::logo(frames, logo_k, scale_factor, pal.mix, crate::seasonal::on_dock(cx), cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_start_logo_round)).into_any_element()
        };
        let logo = rf_ui::a11y::button(div().id("dock-logo"), t!("Başlat"))
            .relative()
            // the button takes a click on the island's whole end, not on the logo's square alone: up to the glass's edge and as high as
            // the glass (issue 5797); the logo stays where it was. In the shared island it is an icon of the row like the apps'.
            .when(!merged && !vertical, |d| d.h_full().ml(px(-plan::SIDE_PAD * k)).pl(px(plan::SIDE_PAD * k)))
            .when(!merged && vertical, |d| d.w_full().mt(px(-plan::SIDE_PAD * k)).pt(px(plan::SIDE_PAD * k)))
            .when(merged, |d| d.size(px(logo_size * k)))
            .flex_shrink_0()
            .when(non_compact_pad > 0.0 && !vertical, |d| d.mx(px(non_compact_pad * k)))
            .when(non_compact_pad > 0.0 && vertical, |d| d.my(px(non_compact_pad * k)))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .child(div().relative().flex_shrink_0().size(px(logo_size * k)).flex().items_center().justify_center().child(logo_el))
            .child(canvas(|_, _, _| (), move |bounds, _, window, _| pointer_probe(me, bounds, window)).absolute().top_0().left_0().size_full())
            .on_mouse_down(MouseButton::Left, cx.listener(|me, _, _, cx| me.logo_press(cx)))
            // A right click opens the Start button's own menu of system tools in a standalone pop-up window (issue 156).
            .on_mouse_up(MouseButton::Right, move |ev: &MouseUpEvent, _, cx| {
                // Shift+Right-click anywhere on the island opens the dock's own menu instead of Start's.
                if ev.modifiers.shift {
                    return;
                }
                cx.stop_propagation();
                super::sys_menu::open(mon, logo_glass.clone(), cx);
            })
            .on_mouse_up(MouseButton::Left, cx.listener(|me, _, _, cx| me.logo_release(true, cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|me, _, _, cx| me.logo_release(false, cx)))
            // the user's click is the only thing that ever sends the Windows key (and only when our own Start is switched off);
            // right-clicking the logo opens `sys_menu` above, so ignore non-left clicks here (issue 3470)
            .on_click(move |ev, _, cx| {
                if is_left_click(ev) {
                    press_start(mon, cx);
                }
            });

        let search_btn_size = search_btn_base * search_mag;
        let search_k = if button { k * (search_btn_size / plan::SEARCH_BUTTON) } else { k };
        let search_radius = rf_win::dock::layout::field_radius(if button { search_btn_size } else { plan::SEARCH_H }) * k;
        let field_align = if merged && !button && !vertical { field_lift(logo_base) } else { 0.0 };
        let search = shown.is_some().then(|| h_flex()
            .id("dock-search")
            .flex_shrink_0()
            .when(!vertical && show_logo, |d| d.ml(px((lead_gap + if button { non_compact_pad } else { 0.0 }) * k)))
            .when(vertical && show_logo, |d| d.mt(px((lead_gap + if button { non_compact_pad } else { 0.0 }) * k)))
            .when(button && !show_logo && non_compact_pad > 0.0 && !vertical, |d| d.ml(px(non_compact_pad * k)))
            .when(button && !show_logo && non_compact_pad > 0.0 && vertical, |d| d.mt(px(non_compact_pad * k)))
            .when(button && non_compact_pad > 0.0 && !vertical, |d| d.mr(px(non_compact_pad * k)))
            .when(button && non_compact_pad > 0.0 && vertical, |d| d.mb(px(non_compact_pad * k)))
            .when(field_align != 0.0, |d| if edge == DockEdge::Top { d.mt(px(field_align * k)) } else { d.mb(px(field_align * k)) })
            .w(px(if button { search_btn_size } else { plan::SEARCH_W } * k))
            .h(px(if button { search_btn_size } else { plan::SEARCH_H } * k))
            .when(!button, |d| d.px(px(plan::FIELD_PAD_X * k)).gap(px(plan::FIELD_GAP * k)))
            .items_center()
            .when(button, |d| d.justify_center())
            .rounded(px(search_radius))
            .bg(pal.field_fill().hsla())
            .relative()
            // the New Year's frost (seasonal.rs)
            .when(crate::seasonal::on_dock(cx), |d| d.child(crate::seasonal::frost(search_radius, pal.mix < 0.5)))
            // (away: the panel's field stands in its place, same size, same look, with the keyboard; this one keeps its room, so the
            // weather does not move, and takes the press for the panel's field, which lies under this window: the text cursor over it,
            // and a press gives the keyboard to the panel's field and does not close the panel)
            .when(field_hidden, |d| {
                d.opacity(0.0)
                    .cursor_text()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| super::panel::focus_start_field(cx))
                    .on_mouse_down(MouseButton::Right, |ev, window, cx| {
                        cx.stop_propagation();
                        let pos = window.bounds().origin + ev.position;
                        cx.defer(move |cx| super::panel::start_field_context_menu(pos, cx));
                    })
            })
            .when(!field_hidden, |d| d.cursor_pointer().hover(move |s| s.bg(pressed)).active(move |s| s.bg(plate)))
            .child(search_icon(plan::FIELD_ICON * search_k, self.search_scale(window), secondary))
            // what is being typed in the panel above is shown here too; the panel's own field takes the keys (this window is never
            // activated, so it cannot)
            .when(!button, |d| {
                d.child(match typed {
                    Some(text) => text_14(div().flex_1().min_w_0().truncate(), k).child(text),
                    None => text_14(div(), k).text_color(secondary).child(t!("Ara")),
                })
            })
            .when(!field_hidden, |d| {
                rf_ui::a11y::button(d, t!("Ara")).on_click(move |ev, _, cx| {
                    if !is_left_click(ev) {
                        return;
                    }
                    // (HyperSearch when the setting says so: issue 41)
                    if own_start(cx) && !cx.global::<crate::settings::Settings>().dock_search_hypersearch {
                        super::panel::toggle_search_on(mon, cx);
                    } else {
                        super::actions::open_quick_search();
                    }
                })
                // The search pill is a button (not a text input while Start is closed), so right-clicking it offers an easy
                // target for the dock's context menu without needing to aim at the narrow edge padding.
                .on_mouse_up(MouseButton::Right, cx.listener(|me, _, _, cx| {
                    cx.stop_propagation();
                    me.open_glass_menu(cx);
                }))
            }));

        // the picture at the left of the temperature and, when the display has room, the condition in words under it
        let words = if vertical { None } else { self.condition_text() };
        let dark_glass = pal.mix < 0.5;
        let weather_colors = cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_weather_colors);
        let weather = self.weather.map(|o| {
            // the text column is exactly as wide as the plan says (the island's width is the sum), whatever the real font makes of the
            // words: a longer one is cut with an ellipsis inside the column and never pushes into the search field
            let temp = o.text_in(self.fahrenheit);
            let pic = plan::weather_picture(o.code, o.is_day);
            let icon_color = if weather_colors { weather_icon_color(pic, dark_glass) } else { pal.text().hsla() };
            let temp_color = weather_colors.then(|| temperature_color(o.temp_c, dark_glass));
            let column = px(plan::weather_text_width(&temp, words) * k);
            let text = match words {
                Some(words) => v_flex()
                    .w(column)
                    .flex_shrink_0()
                    .overflow_hidden()
                    .child(text_14(div(), k).line_height(px(17. * k)).when_some(temp_color, |d, c| d.text_color(c)).child(temp))
                    .child(div().text_size(px(11. * k)).line_height(px(14. * k)).text_color(secondary).truncate().child(words))
                    .into_any_element(),
                None => text_14(div(), k).when_some(temp_color, |d, c| d.text_color(c)).child(temp).into_any_element(),
            };
            h_flex()
                .when(!vertical, |d| d.ml(px(plan::WEATHER_GAP * k)).gap(px(plan::WEATHER_TEXT_GAP * k)))
                .when(vertical, |d| d.flex_col().mt(px(plan::WEATHER_GAP * k)).gap(px(2. * k)))
                .items_center()
                .opacity(weather_alpha)
                // (the panel's widened field lies under this part of the island's window: a press here is a press on that field)
                .when(field_hidden, |d| {
                    d.cursor_text()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| super::panel::focus_start_field(cx))
                        .on_mouse_down(MouseButton::Right, |ev, window, cx| {
                            cx.stop_propagation();
                            let pos = window.bounds().origin + ev.position;
                            cx.defer(move |cx| super::panel::start_field_context_menu(pos, cx));
                        })
                })
                .child(Icon::new(picture_icon(pic)).size(px(plan::WEATHER_ICON * k)).text_color(icon_color))
                .child(text)
        });

        // The launchers at the island's right end: the island's own (apps dropped on it, which stand here whether they run or not)
        // and, with the setting, the middle island's pinned apps that are not running (issue 137). A click starts the app or brings
        // its window, a right click opens its menu, as on the middle island; a running one has the middle island's mark under it.
        // One in the hand is dimmed, with a line where it would go among the others.
        let dragged = self.carry.as_ref().filter(|c| c.moving).map(|c| (c.index, c.target));
        let accent_rgb = cx.try_global::<super::look::Env>().map_or(0x0078D4, |e| e.accent);
        let accent: Hsla = rgb(accent_rgb).into();
        let active_accent = cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_active_accent);
        let launchers = (self.pins_n > 0)
            .then(|| super::host::middle_island_on(self.mon, cx).map(|m| m.read(cx).left_pins(24.0 * k * scale_factor)))
            .flatten()
            .filter(|p| !p.is_empty())
            .map(|pins| {
                let hover = pal.hover_fill().hsla();
                let count = pins.len();
                // (the Start panel's field stops before the launchers, so they keep their place and take clicks while it is open:
                // only the weather fades into the room the field takes)
                let mut row = h_flex().relative().when(vertical, |d| d.flex_col()).gap(px(PIN_GAP * k)).items_center();
                for (i, (app, picture)) in pins.into_iter().enumerate() {
                    let glass = self.glass.clone();
                    // One shared app for every closure, instead of a deep clone of it per closure per frame.
                    let shared = std::rc::Rc::new(app.clone());
                    let (for_click, for_menu, menu_pic) = (shared.clone(), shared.clone(), picture.clone());
                    let (for_carry, carry_pic) = (shared.clone(), picture.clone());
                    let (for_preview, preview_pic) = (shared.clone(), picture.clone());
                    let for_wheel = shared;
                    // (the size of the launcher's box, so that the number can be read: the picture in it is 24)
                    let level = super::host::middle_island_on(self.mon, cx).and_then(|m| m.read(cx).level_of(&app.key, PIN * k * mag_at(pins_base + i as f32 * (PIN + PIN_GAP) + PIN / 2.0)));
                    let mon = self.mon;
                    let (running, in_front) = (app.running(), app.active);
                    let (dw, dh) = super::look::running_dot_size(in_front);
                    let dot = super::look::running_mark_color(pal, in_front, accent_rgb, active_accent).hsla();
                    let pin_mag = mag_at(pins_base + i as f32 * (PIN + PIN_GAP) + PIN / 2.0);
                    let pk = k * pin_mag;
                    let face: AnyElement = match picture {
                        Some(im) => gpui::img(im).size(px(24. * pk)).into_any_element(),
                        None => text_14(div(), pk).child(plan::initial(&app.name)).into_any_element(),
                    };
                    row = row.child(
                        rf_ui::a11y::toggle_button(div().id(("dock-left-pin", i)), app.name.clone(), in_front)
                            .size(px(PIN * pk))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(8. * pk))
                            .cursor_pointer()
                            .when(dragged.is_some_and(|(from, _)| from == i), |d| d.opacity(0.35))
                            .hover(move |s| s.bg(hover))
                            .active(move |s| s.bg(plate))
                            .relative()
                            .child(face)
                            .children(level)
                            .when(running, |d| {
                                d.child(
                                    div()
                                        .absolute()
                                        // (as far under the 24 px icon as the middle island's marks are under theirs; it touched the
                                        // icon before)
                                        .map(|d| super::middle::stand(d, edge, px((PIN * pin_mag - dw) / 2. * k), px(((PIN - 24.) / 2. * pin_mag - super::middle::DOT_DROP) * k)))
                                        .when(!vertical, |d| d.w(px(dw * k)).h(px(dh * k)))
                                        .when(vertical, |d| d.w(px(dh * k)).h(px(dw * k)))
                                        .rounded_full()
                                        .bg(dot),
                                )
                            })
                            // a running app's windows, as over its icon on the middle island (the user, 2026-12-23: the left island's apps
                            // had no preview)
                            .on_hover(cx.listener(move |me, on: &bool, window, cx| me.launcher_hover(*on, &for_preview, &preview_pic, window, cx)))
                            // the wheel over it: the volume, as over an app's icon on the middle island
                            .on_scroll(cx.listener(move |me, ev: &ScrollEvent, _, cx| {
                                if me.carry.is_none()
                                    && let Some(mid) = super::host::middle_island_on(me.mon, cx)
                                {
                                    mid.update(cx, |m, cx| m.app_scrolled(&for_wheel, ev, cx));
                                }
                            }))
                            .on_mouse_down(MouseButton::Left, cx.listener(move |me, _: &MouseDownEvent, _, cx| me.launcher_pressed(i, (*for_carry).clone(), carry_pic.clone(), cx)))
                            .on_click(cx.listener(move |me, ev, _, cx| {
                                if !is_left_click(ev) { return; }
                                // (the release that ended a drag is not a click on the launcher)
                                if std::mem::take(&mut me.swallow_click) {
                                    return;
                                }
                                // (the app comes forward: its preview goes, as on the middle island)
                                super::hover_preview::clicked(cx);
                                // (Shift: another instance, as on the middle island, issue 7126)
                                if ev.modifiers().shift {
                                    super::actions::middle_click_app(&for_click, super::open_here::wish(me.mon, &for_click, cx));
                                    return;
                                }
                                let mut app = (*for_click).clone();
                                if let Some(mid) = super::host::middle_island_on(me.mon, cx) {
                                    mid.read(cx).target_for_click(&mut app, cx);
                                }
                                super::actions::click_app_reporting(&app, super::actions::click_action(&app, cx), super::open_here::wish(me.mon, &app, cx), |_| {})
                            }))
                            .on_mouse_up(MouseButton::Right, move |ev: &MouseUpEvent, window, cx| {
                                if ev.modifiers.shift {
                                    return;
                                }
                                cx.stop_propagation();
                                // (the menu is placed from the active dock's numbers: this dock is made the active one first, as the
                                // middle island does, or a launcher on one monitor opened its menu on the other)
                                if !super::host::claim_active(mon, cx) {
                                    super::panel::close(rf_win::dock::panel::CloseCause::ClickOutside, cx);
                                    super::host::force_active(mon, cx);
                                }
                                let anchor_x = if super::host::vertical(cx) { (f32::from(window.bounds().origin.y) + f32::from(ev.position.y)) * window.scale_factor() } else { (f32::from(window.bounds().origin.x) + f32::from(ev.position.x)) * window.scale_factor() };
                                super::app_menu::open(super::app_menu::MenuRequest { app: (*for_menu).clone(), icon: menu_pic.clone(), anchor_x, glass: glass.clone() }, cx);
                            }),
                    );
                }
                if let Some((from, Some(insert))) = dragged
                    && drop_destination(count, from, insert).is_some()
                {
                    let x = insert as f32 * (PIN + PIN_GAP) - PIN_GAP / 2.0;
                    row = row.child(
                        div()
                            .absolute()
                            .when(!vertical, |d| d.left(px(x * k - 1.0)).top(px(4. * k)).w(px(2.)).h(px((PIN - 8.) * k)))
                            .when(vertical, |d| d.top(px(x * k - 1.0)).left(px(4. * k)).h(px(2.)).w(px((PIN - 8.) * k)))
                            .rounded_full()
                            .bg(accent),
                    );
                }
                row
            });

        let resizing = self.resize.is_some();
        let resize_handle = (!merged && self.mon.is_home() && grown.is_none()).then(|| {
            let grip = pal.separator().hsla();
            div()
                .id("dock-left-resize")
                .group("dock-left-resize")
                .absolute()
                .when(!vertical, |d| d.right_0().top_0().bottom_0().w(px(plan::RESIZE_GRAB * k)).cursor_col_resize())
                .when(vertical, |d| d.left_0().right_0().bottom_0().h(px(plan::RESIZE_GRAB * k)).cursor_row_resize())
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .rounded_full()
                        .when(!vertical, |d| d.w(px(2. * k)).h(px(16. * k)))
                        .when(vertical, |d| d.h(px(2. * k)).w(px(16. * k)))
                        .bg(if resizing { accent } else { transparent_black() })
                        .when(!resizing, |d| d.group_hover("dock-left-resize", move |s| s.bg(grip))),
                )
                .on_mouse_down(MouseButton::Left, cx.listener(|me, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    me.resize_down(ev.click_count, cx);
                }))
        });

        // The shared row is only content. The middle window paints the one glass and handles gestures on its empty parts.
        // the New Year's snow on the island's glass (seasonal.rs; the box is exactly the glass), none while the merged bar has it
        let snow = (!merged && grown.is_none() && crate::seasonal::on_dock(cx) && !self.glass.borrow().merged() && !super::snow_strip::covers(self.mon, cx))
            .then(|| crate::seasonal::snow_cap(None, rf_win::dock::layout::radius() * k, pal.mix < 0.5));
        // where an icon in the hand can go (`drop_hint.rs`: nothing at rest). The box is exactly the glass; the shared row has no
        // glass of its own (the middle island's does, and its hint is the middle island's).
        // The outline draws under the icons; the "+" badge draws after them so the last icon never covers it (issue 6529).
        let left_hint = if merged { super::drop_hint::Hint::Off } else { super::drop_hint::left(cx) };
        let hint = super::drop_hint::overlay(left_hint, pal, None, px(rf_win::dock::layout::radius() * k), false);
        let hint_badge = super::drop_hint::plus_badge(left_hint, pal, vertical);
        let line = super::host::bar_line_side(cx);
        (if merged { div().size_full() } else { super::host::island_box(pal, fallback, k, line).children(snow) })
            .relative()
            .children(hint)
            .child(super::drop_hint::end_lost_drag())
            // (flush on the bar's line the fill is a child of the box, `host::island_box`, and lies over the box's own highlight for
            // files held over the island, below: the same highlight over that fill)
            .when(!merged && line.is_some(), |d| d.child(div().absolute().inset_0().drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_fill).rounded(px(rf_win::dock::layout::radius() * k)))))
            // a right click on the glass between and around the controls (or Shift+Right-click anywhere on the island): dock menu
            // (the controls are told from the glass by their boxes, `empty.rs::left_controls`, which mirror the row below: padding,
            // logo, gap, field; change one, change both)
            .when(!merged, |d| d
                .on_mouse_up(MouseButton::Right, cx.listener(|me, ev: &MouseUpEvent, _, cx| me.right_click(ev.position, ev.modifiers.shift, cx)))
                // a double click on the same glass shows the desktop (again: brings the windows back), as the island's menu says
                .on_mouse_down(MouseButton::Left, cx.listener(|me, ev: &MouseDownEvent, _, cx| me.left_down(ev.position, ev.click_count, cx)))
                // A shortcut, a program or a folder dropped anywhere on the island becomes one of its own launchers (from a file list,
                // the desktop, or the Start panel, whose classic apps are dragged as their shortcut files). The island lights up under it.
                .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_fill).rounded(px(rf_win::dock::layout::radius() * k)))
                .on_drop(cx.listener(|_, paths: &ExternalPaths, _, cx| super::own_pins::pin_left_paths(paths.paths().to_vec(), cx))))
            .child(h_flex().size_full()
                .when(!vertical, |d| d.pl(px(lead_pad * k)).pr(px(plan::left_trailing_pad(merged) * k)))
                .when(vertical, |d| d.flex_col().pt(px(lead_pad * k)).pb(px(plan::left_trailing_pad(merged) * k)))
                .when(!merged, |d| d.items_center())
                .when(merged, |d| {
                    // (the shared island's icons stand at the dock's edge, as the apps' beside them do)
                    let foot = px(self.shared_baseline * k);
                    match edge {
                        DockEdge::Bottom => d.items_end().pb(foot),
                        DockEdge::Top => d.items_start().pt(foot),
                        DockEdge::Right => d.items_end().pr(foot),
                        DockEdge::Left => d.items_start().pl(foot),
                    }
                }).when(show_logo, |d| d.child(logo)).children(search).children(weather)
                // (the launchers stand at the right end, also when the island is wider than its content)
                .when(launchers.is_some(), |d| d.child(div().flex_1().when(!vertical, |s| s.min_w(px(PIN_START_GAP * k))).when(vertical, |s| s.min_h(px(PIN_START_GAP * k)))))
                .children(launchers))
            .children(hint_badge)
            .children(resize_handle)
    }
}

#[cfg(test)]
mod tests {
    use super::{WeatherPicture, carry_begins, drop_destination, is_left_click, island_width, max_left_width, pin_boxes_from, picture_icon, start_hover_grows, width_to_report};

    #[test]
    fn a_pressed_launcher_is_in_the_hand_only_after_the_pointer_has_moved_away() {
        assert!(!carry_begins((100, 100), (100, 100)));
        assert!(!carry_begins((100, 100), (106, 94)), "a hand that trembles on a click is still a click");
        assert!(carry_begins((100, 100), (107, 100)));
        assert!(carry_begins((100, 100), (100, 90)));
    }

    #[test]
    fn start_logo_only_grows_when_magnification_grows_icons() {
        use crate::settings::DockMagnify;
        assert!(!start_hover_grows(DockMagnify::Off));
        assert!(!start_hover_grows(DockMagnify::Highlight));
        assert!(start_hover_grows(DockMagnify::Subtle));
        assert!(start_hover_grows(DockMagnify::Full));
    }

    #[test]
    fn only_primary_clicks_activate_start_and_search() {
        use gpui::{ClickEvent, KeyboardClickEvent, MouseButton, MouseClickEvent, MouseDownEvent, MouseUpEvent, TouchClickEvent};
        let mouse = |down, up| {
            ClickEvent::Mouse(MouseClickEvent {
                down: MouseDownEvent { button: down, ..Default::default() },
                up: MouseUpEvent { button: up, ..Default::default() },
            })
        };
        assert!(is_left_click(&mouse(MouseButton::Left, MouseButton::Left)));
        assert!(!is_left_click(&mouse(MouseButton::Right, MouseButton::Right)));
        assert!(!is_left_click(&mouse(MouseButton::Left, MouseButton::Right)));
        assert!(!is_left_click(&mouse(MouseButton::Right, MouseButton::Left)));
        assert!(!is_left_click(&mouse(MouseButton::Middle, MouseButton::Middle)));
        assert!(is_left_click(&ClickEvent::Keyboard(KeyboardClickEvent::default())));
        assert!(is_left_click(&ClickEvent::Touch(TouchClickEvent { long_press: false, ..Default::default() })));
        assert!(!is_left_click(&ClickEvent::Touch(TouchClickEvent { long_press: true, ..Default::default() })));
    }

    /// The width is told whenever the content needs a different one, also while the Start panel is grown out of the island: the row stays
    /// as it is and nothing of the panel stands under the island's window any more (the gear and the power button moved to the header).
    #[test]
    fn the_islands_width_is_told_when_it_changes_by_half_a_pixel_or_more() {
        assert_eq!(width_to_report(330.0, 372.0), Some(372.0));
        assert_eq!(width_to_report(330.0, 330.2), None, "a change below half a pixel is no change");
        assert_eq!(width_to_report(372.0, 330.0), Some(330.0));
    }

    #[test]
    fn left_width_cap_preserves_gaps_and_min_width() {
        // 1920 display: 2*12 margin + 2*8 gap + 240 right + 500 middle = 780 reserved -> max 1140.
        assert_eq!(max_left_width(1920.0, 240.0, 500.0, 330.0), 1140.0);
        // Very wide middle never shrinks max below min_width.
        assert_eq!(max_left_width(900.0, 240.0, 700.0, 330.0), 330.0);
    }

    #[test]
    fn drop_destination_handles_moves_and_ignores_noops() {
        assert_eq!(drop_destination(4, 0, 0), None);
        assert_eq!(drop_destination(4, 0, 1), None);
        assert_eq!(drop_destination(4, 0, 2), Some(1));
        assert_eq!(drop_destination(4, 0, 4), Some(3));
        assert_eq!(drop_destination(4, 3, 0), Some(0));
        assert_eq!(drop_destination(4, 3, 3), None);
        assert_eq!(drop_destination(4, 3, 4), None);
    }

    #[test]
    fn a_secondary_island_holds_its_launchers_inside_its_width() {
        use rf_win::dock::monitors::Search;
        // issue 3072: the launchers stand on the other monitors too, after the logo and the search and inside the island's width
        for search in [Search::Field, Search::Button] {
            let base = super::plan::left_width_secondary(search);
            let boxes = pin_boxes_from(base, 2);
            assert_eq!(boxes.len(), 2);
            assert!(boxes[0][0] > base - super::plan::SIDE_PAD, "{search:?}: the first launcher stands after the search");
            let last = boxes.last().unwrap();
            assert_eq!(last[0] + last[2] + super::plan::SIDE_PAD, island_width(base, 2), "{search:?}: the last launcher ends one padding before the edge");
            assert_eq!(island_width(base, 0), base, "{search:?}: no launchers, no extra width");
        }
    }

    #[test]
    fn the_shared_islands_search_field_is_centred_on_the_icons_at_every_size() {
        // full size, as high as the field, thin
        for icon in [super::plan::MERGED_ICON, super::plan::SEARCH_H, 26.0] {
            let middle = super::field_lift(icon) + super::plan::SEARCH_H / 2.0;
            assert!((middle - icon / 2.0).abs() < 1e-4, "{icon}: the field's middle is at {middle}");
        }
    }

    #[test]
    fn different_conditions_get_different_pictures() {
        use WeatherPicture::*;
        let all = [Sun, Moon, CloudSun, CloudMoon, Cloud, Fog, Drizzle, Rain, Snow, Thunder, Hail];
        let icons: std::collections::HashSet<_> = all.iter().map(|p| format!("{:?}", picture_icon(*p))).collect();
        assert_eq!(icons.len(), all.len(), "two conditions share a picture");
    }

    #[test]
    fn sun_moon_and_temperature_brackets_get_distinct_colors() {
        use super::{temperature_color, weather_icon_color};
        assert!(!crate::settings::Settings::default().dock_weather_colors, "colored weather must be off by default");
        assert_ne!(weather_icon_color(WeatherPicture::Sun, true), weather_icon_color(WeatherPicture::Moon, true));
        assert_ne!(weather_icon_color(WeatherPicture::Sun, false), weather_icon_color(WeatherPicture::Moon, false));
        let temps = [-5.0f32, 8.0, 16.0, 23.0, 29.0, 34.0, 40.0];
        let dark_cols: std::collections::HashSet<_> = temps.iter().map(|&t| format!("{:?}", temperature_color(t, true))).collect();
        assert_eq!(dark_cols.len(), temps.len(), "every temperature range should map to a distinct color");
    }
}
