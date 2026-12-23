//! Overlay a GPUI scroll handle without adding a second scroll owner.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

use gpui::{Along, App, Axis, Bounds, Div, Element, ElementId, GlobalElementId, Hitbox, HitboxBehavior, Hsla,
    InspectorElementId, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Point, Position, ScrollHandle, Style, Styled, TouchDragEvent, TouchPhase, UniformListScrollHandle, Window,
    div, fill, point, px, relative, size};

use crate::{Theme, motion::fade, tokens::{motion::{QUICK, SCROLL_IDLE}, radius, scroll}};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ScrollbarMode {
    Always,
    Scrolling,
    Hover,
}

/// Virtual rows can own their scroll position and selection together. Show the
/// same thumb without adding a scroll handle or intercepting pointer input.
pub fn vertical_indicator(viewport: Pixels, content: Pixels, top: Pixels, minimum: Pixels, ink: Hsla) -> Option<Div> {
    let track = Bounds::new(Point::default(), size(scroll::INDICATOR, viewport));
    let thumb = Thumb::with_minimum(track, Axis::Vertical, viewport, content - viewport, -top, px(0.), minimum)?;
    Some(div().absolute().right_0().top(thumb.position).w(scroll::INDICATOR).h(thumb.length)
        .rounded(radius::PILL).bg(ink.opacity(scroll::INDICATOR_OPACITY)))
}

enum Viewport {
    Handle,
    Layout,
    Rows(ScrollHandle),
    Columns(ScrollHandle),
}

pub struct Scrollbar {
    id: ElementId,
    handle: ScrollHandle,
    axis: Axis,
    mode: ScrollbarMode,
    viewport: Viewport,
    classic: Option<&'static scroll::Classic>,
}

impl Scrollbar {
    pub fn vertical(id: impl Into<ElementId>, handle: &ScrollHandle, mode: ScrollbarMode) -> Self {
        Self { id: id.into(), handle: handle.clone(), axis: Axis::Vertical, mode, viewport: Viewport::Handle, classic: None }
    }

    pub fn horizontal(id: impl Into<ElementId>, handle: &ScrollHandle, mode: ScrollbarMode) -> Self {
        Self { axis: Axis::Horizontal, ..Self::vertical(id, handle, mode) }
    }

    pub fn list(id: impl Into<ElementId>, rows: &UniformListScrollHandle, mode: ScrollbarMode) -> Self {
        Self::vertical(id, &rows.0.borrow().base_handle, mode)
    }

    /// The sidebar's track can span pinned rows above the scrolling tree.
    pub fn in_layout(mut self) -> Self {
        self.viewport = Viewport::Layout;
        self
    }

    pub fn classic(mut self, colors: &'static scroll::Classic) -> Self {
        self.classic = Some(colors);
        self
    }

    /// Follow the visible edge even when the rows extend beyond it (issue 1442).
    pub fn within_columns(mut self, columns: &ScrollHandle) -> Self {
        self.viewport = Viewport::Rows(columns.clone());
        self
    }

    pub fn beside_rows(mut self, rows: &UniformListScrollHandle) -> Self {
        self.viewport = Viewport::Columns(rows.0.borrow().base_handle.clone());
        self
    }

    fn track(&self, bounds: Bounds<Pixels>, layout: Bounds<Pixels>) -> Bounds<Pixels> {
        let viewport = match &self.viewport {
            Viewport::Handle | Viewport::Columns(_) => bounds,
            Viewport::Layout => layout,
            Viewport::Rows(columns) => visible_rows(bounds, columns.bounds()),
        };
        let reserve = matches!(&self.viewport, Viewport::Columns(rows) if rows.max_offset().y > px(0.));
        track_bounds(viewport, self.axis, self.classic.is_some(), reserve)
    }
}

fn visible_rows(mut rows: Bounds<Pixels>, columns: Bounds<Pixels>) -> Bounds<Pixels> {
    if columns.size.width > px(0.) {
        rows.origin.x = columns.origin.x;
        rows.size.width = columns.size.width;
    }
    rows
}

fn track_bounds(view: Bounds<Pixels>, axis: Axis, classic: bool, reserve: bool) -> Bounds<Pixels> {
    let thickness = if classic { scroll::CLASSIC_TRACK } else { scroll::TRACK };
    let width = thickness.min(view.size.along(axis.invert()));
    match axis {
        Axis::Vertical => Bounds::new(point(view.right() - width, view.top()), size(width, view.size.height)),
        Axis::Horizontal => {
            let end = if reserve { scroll::TRACK } else { px(0.) };
            Bounds::new(point(view.left(), view.bottom() - width), size((view.size.width - end).max(px(0.)), width))
        }
    }
}

#[doc(hidden)]
pub struct BarLayout {
    state: Rc<State>,
    hit: Hitbox,
    thumb: Thumb,
    offset: Pixels,
}

impl Element for Scrollbar {
    type RequestLayoutState = ();
    type PrepaintState = Option<BarLayout>;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.position = Position::Absolute;
        style.size = size(relative(1.).into(), relative(1.).into());
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(&mut self, id: Option<&GlobalElementId>, _: Option<&InspectorElementId>, layout: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) -> Self::PrepaintState {
        let extent = self.handle.max_offset().along(self.axis);
        if extent <= px(0.) || window.is_inspector_picking(cx) {
            return None;
        }
        // Most columns are still. While hidden, only compare the offset and leave
        // the rows' hitboxes alone until GPUI scrolls the list again.
        let offset = self.handle.offset().along(self.axis);
        let state = window.with_element_state_mut::<Rc<State>, _>(id?, |slot, _| {
            let state = slot.get_or_insert_default();
            state.activity.get().needs_track(self.mode, offset).then(|| Rc::clone(state))
        })?;
        let bounds = self.handle.bounds();
        let track = self.track(bounds, layout);
        let inset = if self.classic.is_some() { scroll::CLASSIC_INSET } else { scroll::INSET };
        let Some(thumb) = Thumb::new(track, self.axis, bounds.size.along(self.axis), extent, offset, inset) else {
            // A resize can remove the track before the pointer is released.
            state.grab.set(None);
            state.activity.set(Activity::default());
            return None;
        };
        let hit = window.insert_hitbox(track, HitboxBehavior::Normal);
        Some(BarLayout { state, hit, thumb, offset })
    }

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), bar: &mut Self::PrepaintState, window: &mut Window, cx: &mut App) {
        if let Some(BarLayout { state, hit, thumb, offset }) = bar.take() {
            state.paint(self, hit, thumb, offset, window, cx);
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Thumb {
    axis: Axis,
    start: Pixels,
    position: Pixels,
    length: Pixels,
    travel: Pixels,
    extent: Pixels,
}

impl Thumb {
    pub(crate) fn new(track: Bounds<Pixels>, axis: Axis, viewport: Pixels, extent: Pixels, offset: Pixels, inset: Pixels) -> Option<Self> {
        Self::with_minimum(track, axis, viewport, extent, offset, inset, scroll::MIN_LENGTH)
    }

    pub(crate) fn with_minimum(track: Bounds<Pixels>, axis: Axis, viewport: Pixels, extent: Pixels, offset: Pixels, inset: Pixels, minimum: Pixels) -> Option<Self> {
        let length = track.size.along(axis);
        if extent <= px(0.) || viewport <= px(0.) || length <= inset * 2. || track.size.along(axis.invert()) <= inset {
            return None;
        }
        // The sidebar and the two intersecting tracks can differ in size from the viewport.
        let span = (length * (viewport / (viewport + extent))).max(minimum).min(length);
        let travel = length - span;
        let start = track.origin.along(axis) + inset;
        let position = start + travel * (-offset / extent).clamp(0., 1.);
        Some(Self { axis, start, position, length: span - inset * 2., travel, extent })
    }

    pub(crate) fn bounds(self, track: Bounds<Pixels>, width: Pixels, classic: bool) -> Bounds<Pixels> {
        match self.axis {
            Axis::Vertical => {
                let x = if classic { track.center().x - width / 2. } else { track.right() - scroll::INSET - width };
                Bounds::new(point(x, self.position), size(width, self.length))
            }
            Axis::Horizontal => Bounds::new(point(self.position, track.bottom() - scroll::INSET - width), size(self.length, width)),
        }
    }

    pub(crate) fn grab(self, pointer: Point<Pixels>) -> Option<Pixels> {
        let distance = pointer.along(self.axis) - self.position;
        (px(0.)..=self.length).contains(&distance).then_some(distance)
    }

    pub(crate) fn offset(self, pointer: Point<Pixels>, grab: Pixels) -> Option<Pixels> {
        // A very short track can be entirely occupied by the minimum thumb.
        let distance = pointer.along(self.axis) - grab - self.start;
        (self.travel > px(0.)).then(|| -self.extent * (distance / self.travel).clamp(0., 1.))
    }

    fn move_to(self, handle: &ScrollHandle, pointer: Point<Pixels>, grab: Pixels) -> bool {
        let Some(offset) = self.offset(pointer, grab) else { return false };
        let current = handle.offset();
        if current.along(self.axis) == offset {
            return false;
        }
        handle.set_offset(current.apply_along(self.axis, |_| offset));
        true
    }
}

#[derive(Default)]
struct State {
    grab: Cell<Option<Pixels>>,
    activity: Cell<Activity>,
    timer: Cell<bool>,
}

#[derive(Clone, Copy, Default)]
struct Activity {
    offset: Pixels,
    held: bool,
    hide_at: Option<Instant>,
    opacity: Transition,
    expansion: Transition,
}

impl Activity {
    fn needs_track(&self, mode: ScrollbarMode, offset: Pixels) -> bool {
        // In scrolling mode a hidden track leaves the row under the pointer alone.
        mode != ScrollbarMode::Scrolling || self.held || self.offset != offset
            || self.hide_at.is_some() || self.opacity.since.is_some()
    }

    fn visible(&mut self, offset: Pixels, held: bool, now: Instant) -> bool {
        if held {
            self.hide_at = None;
        } else if self.held || self.offset != offset {
            self.hide_at = Some(now + SCROLL_IDLE);
        } else if self.hide_at.is_some_and(|end| now >= end) {
            self.hide_at = None;
        }
        self.offset = offset;
        self.held = held;
        held || self.hide_at.is_some()
    }
}

#[derive(Clone, Copy, Default)]
struct Transition {
    from: f32,
    to: f32,
    since: Option<Instant>,
}

impl Transition {
    fn changing(&self, on: bool) -> bool {
        self.since.is_some() || (self.to > 0.) != on
    }

    fn sample(&mut self, on: bool, now: Instant, animate: bool) -> f32 {
        let target = if on { 1. } else { 0. };
        let value = self.since.map_or(self.to, |start| fade(self.from, self.to, now - start, QUICK, animate));
        if !animate || value == target {
            self.to = target;
            self.since = None;
            return target;
        }
        if target != self.to {
            *self = Self { from: value, to: target, since: Some(now) };
        }
        value
    }
}

impl State {
    fn paint(self: &Rc<Self>, bar: &Scrollbar, hit: Hitbox, thumb: Thumb, offset: Pixels, window: &mut Window, cx: &mut App) {
        let mut activity = self.activity.get();
        let now = Instant::now();
        let always = bar.mode == ScrollbarMode::Always;
        let reveal = bar.mode == ScrollbarMode::Hover;
        let hover = hit.is_hovered(window);
        let over_thumb = hover && thumb.grab(window.mouse_position()).is_some();
        let dragging = self.grab.get().is_some();
        let visible = activity.visible(offset, always || hover || dragging, now);
        let active = over_thumb || dragging;
        let theme = cx.global::<Theme>();
        let changing = (!always && activity.opacity.changing(visible)) || activity.expansion.changing(active);
        let animate = changing && !cx.reduce_motion() && (theme.animations)();
        let alpha = activity.opacity.sample(visible, now, animate && !always);
        let expansion = activity.expansion.sample(active, now, animate);
        if activity.opacity.since.is_some() || activity.expansion.since.is_some() {
            window.request_animation_frame();
        }
        self.activity.set(activity);
        if let Some(end) = activity.hide_at && !self.timer.replace(true) {
            self.wake_at_idle(end, window, cx);
        }
        if alpha > 0. {
            let available = hit.bounds.size.along(thumb.axis.invert()) - scroll::INSET;
            let width = (scroll::THUMB + (scroll::ACTIVE - scroll::THUMB) * expansion).min(available);
            let bounds = thumb.bounds(hit.bounds, width, bar.classic.is_some());
            let ink = if let Some(colors) = bar.classic {
                let mut ink = colors.thumb;
                ink.a += (colors.active.a - ink.a) * expansion;
                ink
            } else {
                theme.text_secondary.opacity(scroll::REST_OPACITY + (1. - scroll::REST_OPACITY) * expansion)
            };
            let corner = radius::PILL.min(width.min(thumb.length) / 2.);
            window.paint_quad(fill(bounds, ink.opacity(alpha)).corner_radii(corner));
        }
        let interactive = visible || alpha > 0.;
        if interactive || reveal {
            self.listen(&bar.handle, thumb, hit, interactive, hover, over_thumb, window);
        }
    }

    // A burst of wheel input moves the deadline without spawning a task per tick.
    fn wake_at_idle(self: &Rc<Self>, mut end: Instant, window: &Window, cx: &App) {
        let state = Rc::downgrade(self);
        let view = window.current_view();
        window.spawn(cx, async move |cx| {
            loop {
                cx.background_executor().timer(end.saturating_duration_since(Instant::now())).await;
                let Some(state) = state.upgrade() else { return };
                if let Some(next) = state.activity.get().hide_at && next > Instant::now() {
                    end = next;
                    continue;
                }
                state.timer.set(false);
                if state.activity.get().hide_at.is_some() {
                    let _ = cx.update(|_, cx| cx.notify(view));
                }
                break;
            }
        }).detach();
    }

    fn listen(self: &Rc<Self>, handle: &ScrollHandle, thumb: Thumb, hit: Hitbox, visible: bool, hover: bool, over_thumb: bool, window: &mut Window) {
        let view = window.current_view();
        let state = self.clone();
        let scroll = handle.clone();
        let track = hit.id;
        // Keep writing every pointer position, but notify the view only once per paint.
        let mut notified = false;
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if !phase.capture() {
                return;
            }
            if let Some(grab) = state.grab.get() && event.dragging() {
                if thumb.move_to(&scroll, event.position, grab) && !notified {
                    notified = true;
                    cx.notify(view);
                }
                cx.stop_propagation();
                return;
            }
            let inside = track.is_hovered(window);
            if inside != hover || (inside && thumb.grab(event.position).is_some() != over_thumb) {
                cx.notify(view);
            }
        });
        if !visible {
            return;
        }
        let state = self.clone();
        let scroll = handle.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase.bubble() && event.button == MouseButton::Left && track.is_hovered(window) {
                if let Some(grab) = thumb.grab(event.position) {
                    state.grab.set(Some(grab));
                } else {
                    thumb.move_to(&scroll, event.position, thumb.length / 2.);
                }
                cx.stop_propagation();
                cx.notify(view);
            }
        });
        let state = self.clone();
        let scroll = handle.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
            if phase.capture() && event.button == MouseButton::Left && let Some(grab) = state.grab.take() {
                thumb.move_to(&scroll, event.position, grab);
                cx.notify(view);
            }
        });
        let state = self.clone();
        let scroll = handle.clone();
        window.on_mouse_event(move |event: &TouchDragEvent, phase, window, cx| {
            if !phase.bubble() {
                return;
            }
            if event.phase == TouchPhase::Started {
                if window.default_prevented() || !hit.is_hovered_at(event.start_position, window) {
                    return;
                }
                state.grab.set(thumb.grab(event.start_position));
            }
            let Some(grab) = state.grab.get() else { return };
            if event.phase != TouchPhase::Cancelled {
                thumb.move_to(&scroll, event.position, grab);
            }
            if matches!(event.phase, TouchPhase::Ended | TouchPhase::Cancelled) {
                state.grab.set(None);
            }
            window.prevent_default();
            cx.stop_propagation();
            cx.notify(view);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(50.), px(30.)), size(scroll::TRACK, px(height)))
    }

    fn vertical(height: f32, extent: Pixels, offset: Pixels) -> Option<Thumb> {
        Thumb::new(track(height), Axis::Vertical, px(height), extent, offset, scroll::INSET)
    }

    #[test]
    fn rows_keep_their_height_but_use_the_visible_right_edge() {
        let rows = Bounds::new(point(px(-400.), px(80.)), size(px(1200.), px(240.)));
        let columns = Bounds::new(point(px(100.), px(40.)), size(px(340.), px(280.)));
        assert_eq!(visible_rows(rows, Bounds::default()), rows);
        let view = visible_rows(rows, columns);
        let right = track_bounds(view, Axis::Vertical, false, false);
        assert_eq!(right.top(), rows.top());
        assert_eq!(right.bottom(), rows.bottom());
        assert_eq!(right.right(), columns.right());
        assert_eq!(track_bounds(columns, Axis::Horizontal, false, true).right(), right.left());
        assert_eq!(track_bounds(columns, Axis::Horizontal, false, false).right(), columns.right());
    }

    #[test]
    fn shorter_horizontal_track_still_scrolls_the_whole_width() {
        let view = Bounds::new(point(px(20.), px(40.)), size(px(240.), px(120.)));
        let track = track_bounds(view, Axis::Horizontal, false, true);
        let thumb = Thumb::new(track, Axis::Horizontal, view.size.width, px(240.), px(-120.), scroll::INSET).unwrap();
        let center = thumb.bounds(track, scroll::THUMB, false).center();
        assert_eq!(center.x, track.center().x);
        let grab = thumb.grab(center).unwrap();
        let handle = ScrollHandle::new();
        handle.set_offset(point(px(-120.), px(-23.)));
        assert!(!thumb.move_to(&handle, center, grab));
        assert!(thumb.move_to(&handle, view.origin, grab));
        assert_eq!(handle.offset(), point(px(0.), px(-23.)));
        assert!(thumb.move_to(&handle, point(view.right(), px(0.)), grab));
        assert_eq!(handle.offset(), point(px(-240.), px(-23.)));
    }

    #[test]
    fn classic_thumb_stays_centered_and_uses_the_tree_extent() {
        let view = Bounds::new(point(px(40.), px(60.)), size(px(200.), px(300.)));
        let track = track_bounds(view, Axis::Vertical, true, false);
        let thumb = Thumb::new(track, Axis::Vertical, px(200.), px(200.), px(-200.), scroll::CLASSIC_INSET).unwrap();
        assert_eq!(thumb.travel, px(150.));
        for width in [scroll::THUMB, scroll::ACTIVE] {
            let bounds = thumb.bounds(track, width, true);
            assert_eq!(bounds.center().x, track.center().x);
            assert_eq!(bounds.bottom(), track.bottom() - scroll::CLASSIC_INSET);
        }
    }

    #[test]
    fn collapsed_panes_have_no_thumb_even_if_the_handle_still_has_an_offset() {
        for axis in [Axis::Vertical, Axis::Horizontal] {
            let mut view = Bounds::new(point(px(10.), px(20.)), size(px(300.), px(300.)));
            view.size = view.size.apply_along(axis.invert(), |_| px(0.));
            let track = track_bounds(view, axis, false, false);
            assert!(Thumb::new(track, axis, px(300.), px(500.), px(-70.), scroll::INSET).is_none());
        }
    }

    #[test]
    fn only_the_hover_mode_reveals_an_auto_hidden_bar_under_the_pointer() {
        let mut activity = Activity::default();
        let now = Instant::now();
        assert!(activity.needs_track(ScrollbarMode::Hover, px(0.)));
        assert!(activity.needs_track(ScrollbarMode::Always, px(0.)));
        assert!(!activity.needs_track(ScrollbarMode::Scrolling, px(0.)));
        assert!(activity.needs_track(ScrollbarMode::Scrolling, px(-10.)));
        activity.visible(px(-10.), false, now);
        assert!(activity.needs_track(ScrollbarMode::Scrolling, px(-10.)));
        activity.visible(px(-10.), false, now + SCROLL_IDLE);
        assert!(!activity.needs_track(ScrollbarMode::Scrolling, px(-10.)));
    }

    #[test]
    fn fitting_content_has_no_track_and_a_full_thumb_cannot_reset_the_offset() {
        assert!(vertical(240., px(0.), px(0.)).is_none());
        assert!(vertical(0., px(500.), px(0.)).is_none());
        let full = vertical(36., px(600.), px(-300.)).unwrap();
        assert_eq!(full.offset(point(px(56.), px(60.)), px(5.)), None);
    }

    #[test]
    fn drag_preserves_the_grab_point_and_reaches_both_ends() {
        for extent in [px(240.), px(4800.)] {
            let thumb = vertical(240., extent, -extent / 2.).unwrap();
            let y = point(px(56.), thumb.position + px(7.));
            let grab = thumb.grab(y).unwrap();
            assert_eq!(thumb.offset(y, grab), Some(-extent / 2.));
            assert_eq!(thumb.offset(point(px(56.), px(-20.)), grab), Some(px(0.)));
            assert_eq!(thumb.offset(point(px(56.), px(400.)), grab), Some(-extent));
            assert_eq!(thumb.offset(track(240.).center(), thumb.length / 2.), Some(-extent / 2.));
            let last = vertical(240., extent, -extent).unwrap();
            assert_eq!(last.position + last.length, track(240.).bottom() - scroll::INSET);
            assert!(last.grab(point(px(56.), track(240.).bottom())).is_none());
        }
    }

    #[test]
    fn idle_starts_after_the_last_scroll_or_release() {
        let mut activity = Activity::default();
        let now = Instant::now();
        assert!(!activity.visible(px(0.), false, now));
        assert!(activity.visible(px(-20.), false, now));
        assert!(activity.visible(px(-40.), false, now + QUICK));
        assert!(activity.visible(px(-40.), false, now + SCROLL_IDLE));
        assert!(!activity.visible(px(-40.), false, now + QUICK + SCROLL_IDLE));
        let later = now + SCROLL_IDLE * 2;
        assert!(activity.visible(px(-40.), true, later));
        assert!(activity.hide_at.is_none());
        assert!(activity.visible(px(-40.), false, later + QUICK));
        assert!(!activity.visible(px(-40.), false, later + QUICK + SCROLL_IDLE));
    }

    #[test]
    fn reversing_a_fade_is_continuous_and_disabling_motion_settles_it() {
        let mut fade = Transition::default();
        let now = Instant::now();
        assert_eq!(fade.sample(true, now, true), 0.);
        let midway = now + QUICK / 2;
        let value = fade.sample(true, midway, true);
        assert!(value > 0. && value < 1.);
        assert_eq!(fade.sample(false, midway, true), value);
        assert_eq!(fade.sample(false, midway, false), 0.);
        assert!(fade.since.is_none());
        assert_eq!(fade.sample(true, midway, false), 1.);
        assert!(fade.since.is_none());
    }
}
