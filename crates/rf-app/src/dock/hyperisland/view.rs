//! HyperIsland's window content: the capsule (`super::capsule_now`: where it is at this frame) with the activity in front (a symbol,
//! its words, a level bar for the volume and the brightness), the small circle of the one before it, and the expanded form the
//! user's click opens. Each frame the glass's shape and the window's region follow the capsule (sent from the message loop, as a
//! growing panel's are).

use std::cell::Cell;
use std::rc::Rc;

use rf_ui::{Icon, IconName as L};
use gpui::*;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};
use rf_win::dock::hyperisland::{self as rules, Activity, Form, TransferState};

use super::super::panel_parts::Look;
use super::Event;
use crate::glass_watch::{self, PopupGlass};
use crate::t;

pub struct HyperView {
    hwnd: isize,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    shown: bool,
    focus: FocusHandle,
    /// Wait before expanding or following a notice, since a double click only cycles.
    pending_click: Option<Task<()>>,
    _activation: Option<Subscription>,
    /// The capsule's shape last sent to the glass and the region (window device px, x y w h): nothing is sent while it stands.
    sent: Option<[f32; 4]>,
    /// The playing track's cover as a picture GPUI draws, with the number of the cover it was made from (made once per cover).
    cover: Option<(u64, std::sync::Arc<RenderImage>)>,
    /// The music the compact form showed last and its cover: a new track after it slides in ([`TrackSwap`]).
    last_music: Option<(Activity, Option<std::sync::Arc<RenderImage>>)>,
    /// The track change being shown: the old track slides out to the left while the new one comes in from the right.
    swap: Option<TrackSwap>,
    /// The playing program's icon as a picture, with the number it was made from.
    app_icon: Option<(u64, std::sync::Arc<RenderImage>)>,
    /// Redraws the track's bar once a second while it is shown and the music plays.
    ticker: Option<Task<()>>,
    /// The bar while the pointer is held on it: the place it shows, 0 to 1. The player is asked on release, once.
    scrub: Option<f32>,
    /// Where the bar was drawn, to turn the pointer's x into a place in the track.
    bar: Rc<Cell<Bounds<Pixels>>>,
}

/// A track change in the compact form (the user's wish: the old title leaves to the left with a motion blur, the new one comes in
/// from the right), as the iPhone's island turns its music over.
struct TrackSwap {
    old: Activity,
    old_cover: Option<std::sync::Arc<RenderImage>>,
    started: std::time::Instant,
}

/// How long a track change slides.
const SWAP_MS: f32 = 460.0;
/// How far behind a row its fastest trail reaches, in px.
const TRAIL_PX: f32 = 14.0;
/// The expanded form's side padding, the width of a time beside the track's bar and the gap between them.
const PAD: f32 = 18.0;
const TIME_W: f32 = 48.0;
const TIME_GAP: f32 = 8.0;
const BAR_W: f32 = rules::EXPANDED_W - 2.0 * (PAD + TIME_W + TIME_GAP);

/// Where `x` is along a bar that starts at `left` and is `width` long, 0 to 1. Pure.
fn bar_fraction(x: f32, left: f32, width: f32) -> f32 {
    if width <= 0.0 { 0.0 } else { ((x - left) / width).clamp(0.0, 1.0) }
}

/// Whether `next` is another track than `prev`: the title or the artist changed (a pause or a play alone is the same track).
fn is_new_track(prev: &Activity, next: &Activity) -> bool {
    match (prev, next) {
        (Activity::Music { title: a, artist: b, .. }, Activity::Music { title: c, artist: d, .. }) => a != c || b != d,
        _ => false,
    }
}

/// A track change at `t` (0 to 1 of [`SWAP_MS`]): how far the rows have moved, as a share of the capsule's width (an ease in and
/// out), and how fast they move at that moment, 0 to 1 (the trail of the motion blur follows it: none at rest, longest midway).
fn swap_at(t: f32) -> (f32, f32) {
    let t = t.clamp(0.0, 1.0);
    let (moved, speed) = if t < 0.5 { (4.0 * t * t * t, 12.0 * t * t) } else { (1.0 - (2.0 - 2.0 * t).powi(3) / 2.0, 3.0 * (2.0 - 2.0 * t).powi(2)) };
    (moved, speed / 3.0)
}

impl HyperView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // a click elsewhere (another program takes the foreground) puts the expanded form back
        let activation = cx.observe_window_activation(window, |_, window, cx| {
            if !window.is_window_active() && super::model(cx).is_some_and(|m| m.form() == Form::Expanded) {
                cx.defer(|cx| super::apply(Event::Collapse, cx));
            }
        });
        HyperView {
            hwnd: crate::look::window::hwnd_of(window),
            popup: None,
            _watch: None,
            shown: false,
            focus: cx.focus_handle(),
            pending_click: None,
            _activation: Some(activation),
            sent: None,
            cover: None,
            last_music: None,
            swap: None,
            app_icon: None,
            ticker: None,
            scrub: None,
            bar: Rc::default(),
        }
    }

    fn app_icon_of(&mut self, aumid: &str) -> Option<std::sync::Arc<RenderImage>> {
        let art = super::sources::app_icon(aumid)?;
        if self.app_icon.as_ref().map(|c| c.0) != Some(art.id) {
            self.app_icon = super::super::control_centre::art_image(&art).map(|i| (art.id, i));
        }
        self.app_icon.as_ref().map(|c| c.1.clone())
    }

    /// Starts or ends the once-a-second redraw of the bar: nothing ticks while it is not shown or the music stands.
    fn tick(&mut self, wanted: bool, cx: &mut Context<Self>) {
        if !wanted {
            self.ticker = None;
        } else if self.ticker.is_none() {
            self.ticker = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }));
        }
    }

    fn scrub_to(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let b = self.bar.get();
        self.scrub = Some(bar_fraction(f32::from(x), f32::from(b.origin.x), f32::from(b.size.width)));
        cx.notify();
    }

    /// The pointer let go of the bar: the player is asked for that place.
    fn scrub_end(&mut self, cx: &mut Context<Self>) {
        let Some(at) = self.scrub.take() else { return };
        if let Some(t) = super::sources::player().and_then(|p| p.timeline) {
            let ms = (t.duration_ms as f64 * f64::from(at)) as u64;
            super::seek(ms, cx);
            super::sources::sought(ms);
        }
        cx.notify();
    }

    pub fn hwnd(&self) -> isize {
        self.hwnd
    }

    /// The window is on the screen: its glass is a shape that follows the capsule.
    pub fn on_shown(&mut self, dark: bool, _window: &mut Window, cx: &mut Context<Self>) {
        self.shown = true;
        self.sent = None;
        if self.popup.is_none() {
            let (shape, radius) = super::capsule_now(cx).map_or(([0.0, 0.0, 1.0, 1.0], 0.5), |(r, _, s)| ([r[0] * s, r[1] * s, r[2] * s, r[3] * s], r[3] * s / 2.0));
            self.popup = Some(PopupGlass::start_dock_panel_shaped(self.hwnd, dark, shape, radius));
            self._watch = Some(glass_watch::watch(cx, |this: &mut Self| this.popup.as_mut()));
        }
        cx.notify();
    }

    /// The glass's shape and the window's region become the capsule's (device px in the window), from the message loop.
    fn follow(&mut self, shape: [f32; 4], radius: f32, dark: bool, cx: &mut Context<Self>) {
        if self.sent == Some(shape) {
            return;
        }
        self.sent = Some(shape);
        let hwnd = self.hwnd;
        let radius = radius.max(0.0);
        cx.spawn(async move |_, _| {
            rf_win::glass::set_options(hwnd, rf_win::glass::GlassOptions { dark, radius_px: Some(radius), cut_corners: true, shape: Some(shape), shadow: None });
            let mut rc = windows::Win32::Foundation::RECT::default();
            let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetClientRect(windows::Win32::Foundation::HWND(hwnd as *mut _), &mut rc) };
            rf_win::dock::hit::set_region(hwnd, &rf_win::dock::hit::parts(shape, radius, &[], rc.right - rc.left, rc.bottom - rc.top));
        })
        .detach();
    }

    /// The cover of a music activity's track, when Windows gave one: made into a picture once per cover.
    fn cover_of(&mut self, a: &Activity) -> Option<std::sync::Arc<RenderImage>> {
        let Activity::Music { title, .. } = a else { return None };
        let art = super::sources::cover_for(title)?;
        if self.cover.as_ref().map(|c| c.0) != Some(art.id) {
            self.cover = super::super::control_centre::art_image(&art).map(|i| (art.id, i));
        }
        self.cover.as_ref().map(|c| c.1.clone())
    }

    /// The compact form shows `a`: a new track right after another one starts a [`TrackSwap`] (unless Windows' animation effects
    /// are off); anything else that is not music forgets the last track, so music coming back after a volume alert does not slide.
    fn note_track(&mut self, a: &Activity, cover: Option<std::sync::Arc<RenderImage>>) {
        if !matches!(a, Activity::Music { .. }) {
            self.last_music = None;
            self.swap = None;
            return;
        }
        if let Some((prev, prev_cover)) = self.last_music.take()
            && is_new_track(&prev, a)
            && rf_win::sysparams::client_area_animation()
        {
            self.swap = Some(TrackSwap { old: prev, old_cover: prev_cover, started: std::time::Instant::now() });
        }
        self.last_music = Some((a.clone(), cover));
    }

    pub fn on_hidden(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.last_music = None;
        self.swap = None;
        self.ticker = None;
        self.scrub = None;
        self.shown = false;
        self.popup = None;
        self._watch = None;
        cx.notify();
    }
}

/// The symbol of an activity.
fn icon_of(a: &Activity) -> L {
    use rules::notice::Icon as NoticeIcon;
    match a {
        Activity::Volume { muted: true, .. } => L::VolumeX,
        Activity::Volume { level, .. } if *level < 0.5 => L::Volume,
        Activity::Volume { .. } => L::Volume2,
        Activity::Brightness { .. } => L::Sun,
        Activity::Headset { .. } => L::Headphones,
        Activity::Power { plugged: true, .. } => L::BatteryCharging,
        Activity::Power { .. } => L::BatteryLow,
        Activity::Language { .. } => L::Keyboard,
        Activity::SafeToRemove { .. } => L::Usb,
        Activity::Music { .. } => L::Music,
        Activity::Transfer { state: TransferState::Running, .. } => L::Copy,
        Activity::Transfer { state: TransferState::Done, .. } => L::CircleCheck,
        Activity::Transfer { state: TransferState::Failed(_), .. } => L::CircleAlert,
        Activity::LockKey { on: true, .. } => L::Lock,
        Activity::LockKey { .. } => L::LockOpen,
        Activity::AddOn(n) => match n.icon {
            NoticeIcon::Check => L::CircleCheck,
            NoticeIcon::Copy => L::Copy,
            NoticeIcon::Image => L::Image,
            NoticeIcon::Video => L::Video,
            NoticeIcon::Download => L::Download,
            NoticeIcon::Info => L::Info,
            NoticeIcon::Warning => L::TriangleAlert,
            NoticeIcon::Error => L::CircleX,
        },
    }
}

/// What the island says: its main words, the quieter second line (the artist, the drive...) and the level (0 to 1) when it has one.
fn words_of(a: &Activity) -> (String, Option<String>, Option<f32>) {
    let pct = |v: f32| format!("{}%", (v.clamp(0.0, 1.0) * 100.0).round() as i32);
    match a {
        Activity::Volume { muted: true, .. } => (t!("Sessiz").to_string(), None, Some(0.0)),
        Activity::Volume { level, .. } => (pct(*level), None, Some(*level)),
        Activity::Brightness { level } => (pct(*level), None, Some(*level)),
        Activity::Headset { name, battery } => (name.clone(), battery.map(|b| format!("{b}%")), None),
        Activity::Power { plugged: true, percent, .. } => (t!("Şarj oluyor").to_string(), percent.map(|p| format!("{p}%")), None),
        Activity::Power { low: true, percent, .. } => (t!("Pil azaldı").to_string(), percent.map(|p| format!("{p}%")), None),
        Activity::Power { percent, .. } => (t!("Pilde").to_string(), percent.map(|p| format!("{p}%")), None),
        Activity::Language { code } => (code.clone(), None, None),
        Activity::SafeToRemove { letter, label } => (t!("Çıkarılabilir").to_string(), Some(format!("{label} ({letter}:)")), None),
        Activity::Music { title, artist, .. } => (title.clone(), (!artist.is_empty()).then(|| artist.clone()), None),
        // (running with a count: the percent at the end of its bar, the title before it, see `capsule`)
        Activity::Transfer { state: TransferState::Running, fraction: Some(f), .. } => (pct(*f), None, Some(*f)),
        Activity::Transfer { title, state: TransferState::Running, fraction: None } => (title.clone(), None, None),
        Activity::Transfer { title, state: TransferState::Done, .. } => (t!("Bitti").to_string(), Some(title.clone()), None),
        Activity::Transfer { title, state: TransferState::Failed(why), .. } => (title.clone(), Some(why.clone()), None),
        Activity::LockKey { key, on } => (key.name().to_string(), Some(if *on { t!("Açık") } else { t!("Kapalı") }.to_string()), None),
        Activity::AddOn(n) => (n.title.clone(), n.subtitle.clone(), None),
    }
}

/// The colours of the island, from the middle island's palette of the moment.
#[derive(Clone, Copy)]
struct Ink {
    text: Hsla,
    quiet: Hsla,
    accent: Hsla,
    /// The capsule: a deep, nearly black glass on a dark Dock, a faint shade on a light one.
    capsule: Hsla,
    track: Hsla,
}

impl Render for HyperView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // (an island places its clicks, its magnification and its region from its left edge: it is not mirrored for a right-to-left
        // language, as a dock reads the same both ways; `i18n::set`)
        window.keep_left_to_right(true);
        let Some((cap, moving, scale)) = super::capsule_now(cx).filter(|_| self.shown) else {
            return div().size_full().into_any_element();
        };
        if moving {
            window.request_animation_frame();
        }
        let Some(island) = super::super::host::island_glass(super::super::host::Kind::Middle, cx) else {
            return div().size_full().into_any_element();
        };
        let (pal, _) = super::super::host::frame_palette(&island, window);
        let look = Look::of(pal);
        let kind = super::model(cx).and_then(|m| m.compact().map(Activity::kind));
        let radius = kind.map_or(cap[3] / 2.0, |k| rules::corner_radius(k, cap[3]));
        self.follow([cap[0] * scale, cap[1] * scale, cap[2] * scale, cap[3] * scale], radius * scale, look.dark, cx);
        let plain = self.popup.as_ref().is_none_or(|g| g.fallback());
        let fill = glass_watch::dock_panel_fill(look.dark, plain);
        let ink = Ink {
            text: look.pal.text().hsla(),
            quiet: look.pal.text_secondary().hsla(),
            accent: look.accent,
            // (the capsule IS the glass now: a faint deepening of it, so the island reads as one object on any wallpaper)
            capsule: if look.dark { gpui::black().opacity(0.28) } else { gpui::white().opacity(0.35) },
            track: look.pal.text_secondary().hsla().opacity(0.25),
        };
        let (form, compact, minimal) = super::model(cx).map_or((Form::Hidden, None, None), |m| (m.form(), m.compact().cloned(), m.minimal().cloned()));
        let Some(a) = compact else {
            return div().size_full().into_any_element();
        };
        let cover = self.cover_of(&a);
        let player = super::sources::player().filter(|_| form == Form::Expanded && matches!(a, Activity::Music { .. }));
        self.tick(player.as_ref().is_some_and(|p| p.playing && p.timeline.is_some()), cx);
        if player.is_none() {
            self.scrub = None;
        }
        let app_icon = player.as_ref().and_then(|p| self.app_icon_of(&p.aumid));
        let notice_id = match &a {
            Activity::AddOn(n) if n.v == 2 && form != Form::Hidden => cx.global::<super::Hyper>().notice_id,
            _ => 0,
        };
        // Keep the compact row until the spring has made room for both lines and their hit boxes.
        let body = if let Activity::AddOn(n) = &a && !n.actions.is_empty() && notice_id != 0 && cap[3] >= 96.0 {
            self.note_track(&a, None);
            let head = capsule(&a, None, minimal.as_ref(), ink);
            notice_card(head, notice_id, &n.actions, &look, cx)
        } else if form == Form::Expanded {
            expanded(&a, cover, player, app_icon, self.scrub, self.bar.clone(), ink, cx)
        } else {
            self.note_track(&a, cover.clone());
            let t = self.swap.as_ref().map(|s| s.started.elapsed().as_secs_f32() * 1000.0 / SWAP_MS);
            match (self.swap.as_ref(), t) {
                (Some(s), Some(t)) if t < 1.0 => {
                    window.request_animation_frame();
                    let (old, old_cover) = (s.old.clone(), s.old_cover.clone());
                    sliding(|| capsule(&old, old_cover.clone(), None, ink), || capsule(&a, cover.clone(), minimal.as_ref(), ink), t, cap[2])
                }
                _ => {
                    self.swap = None;
                    capsule(&a, cover, minimal.as_ref(), ink)
                }
            }
        };
        div()
            .id("hyperisland")
            .relative()
            .size_full()
            .child(div().absolute().left(px(cap[0])).top(px(cap[1])).w(px(cap[2])).h(px(cap[3])).rounded(px(radius)).bg(fill).bg(ink.capsule))
            .text_size(px(13.))
            .text_color(ink.text)
            .track_focus(&self.focus)
            // (a drag on the track's bar goes on wherever the pointer is, until the button comes up)
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if this.scrub.is_some() {
                    if ev.pressed_button == Some(MouseButton::Left) { this.scrub_to(ev.position.x, cx) } else { this.scrub_end(cx) }
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| this.scrub_end(cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, cx| this.scrub_end(cx)))
            .on_key_down(cx.listener(|_, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    cx.stop_propagation();
                    cx.defer(|cx| super::apply(Event::Collapse, cx));
                }
            }))
            .child(
                // (the content fades in as the capsule opens: nothing is squeezed while it is still a pill)
                div().absolute().left(px(cap[0])).top(px(cap[1])).w(px(cap[2])).h(px(cap[3])).overflow_hidden().opacity(if cap[3] < 20.0 { 0.0 } else { 1.0 }).child(body)
                .id(("hyperisland-body", notice_id))
                .cursor_pointer()
                .when(notice_id != 0, |d| d.on_hover(move |over, _, cx| super::hover_notice(notice_id, *over, cx)))
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if ev.click_count >= 2 {
                        // (the first click's opening is called off: a double click only brings the next activity round)
                        this.pending_click = None;
                        cx.defer(|cx| super::apply(Event::Cycle, cx));
                        return;
                    }
                    // Keep what was drawn under the pointer. Another notice can arrive before the timer fires.
                    let notice = match &a {
                        Activity::AddOn(n) if form != Form::Hidden && cap[3] >= 20.0 && n.open.is_some() => Some(n.clone()),
                        Activity::AddOn(_) => return,
                        _ => None,
                    };
                    if notice.is_none() && form == Form::Expanded {
                        cx.defer(|cx| super::apply(Event::Collapse, cx));
                        return;
                    }
                    let wait = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() };
                    this.pending_click = Some(cx.spawn_in(window, async move |this, cx| {
                        cx.background_executor().timer(std::time::Duration::from_millis(u64::from(wait))).await;
                        let _ = this.update_in(cx, |this, window, cx| {
                            this.pending_click = None;
                            if let Some(n) = notice {
                                cx.background_executor().spawn(async move { super::open::follow(n, None) }).detach();
                                return;
                            }
                            if matches!(super::model(cx).and_then(|m| m.compact()), Some(Activity::AddOn(_))) {
                                return;
                            }
                            // (the expanded form takes the keyboard, so that Escape puts it back)
                            rf_win::window::bring_to_front_quietly(this.hwnd);
                            window.focus(&this.focus, cx);
                            cx.defer(|cx| super::apply(Event::Expand, cx));
                        });
                    }));
                })),
            )
            .into_any_element()
    }
}

/// Give the words and the buttons separate lines, inset from the round ends even at maximum label length.
fn notice_card(head: AnyElement, id: usize, actions: &[rules::notice::Action], look: &Look, cx: &mut Context<HyperView>) -> AnyElement {
    let (hover, pressed) = (look.pal.hover_fill().hsla(), look.pal.pressed_fill().hsla());
    let mut buttons = h_flex().w_full().gap(px(8.)).justify_center();
    for (i, action) in actions.iter().enumerate() {
        let action = action.clone();
        let button = div()
            // A second check can finish during a press and change which action is first.
            .id(("hi-action", actions.len() * 2 + i))
            .min_w_0()
            .max_w(relative(if actions.len() == 2 { 0.48 } else { 1.0 }))
            .h(px(28.))
            .px(px(12.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .cursor_pointer()
            .bg(look.pal.field_fill().hsla())
            .hover(move |s| s.bg(hover))
            .active(move |s| s.bg(pressed))
            .child(div().min_w_0().truncate().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).child(action.label.clone()))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.pending_click = None;
            }))
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.stop_propagation();
                let action = action.clone();
                cx.defer(move |cx| super::press_notice(id, action, cx));
            }));
        buttons = buttons.child(button);
    }
    v_flex().size_full().px(px(28.)).justify_center().gap(px(10.))
        .child(div().w_full().h(px(rules::COMPACT_H)).flex_shrink_0().child(head))
        .child(buttons)
        .into_any_element()
}

/// The level as a line: the part that is filled in the accent colour. `None` width: it takes the room it is given.
fn level_line(level: f32, width: Option<f32>, ink: Ink) -> Div {
    let fill = div().h_full().rounded_full().bg(ink.accent);
    let line = div().h(px(5.)).rounded_full().bg(ink.track);
    match width {
        Some(w) => line.w(px(w)).child(fill.w(px(w * level.clamp(0.0, 1.0)))),
        None => line.flex_1().min_w(px(40.)).child(fill.w(relative(level.clamp(0.0, 1.0)))),
    }
}

/// The compact form: the activity's symbol on a small round plate, then either its level as a line across the capsule with the
/// number at its end (the volume, the brightness), or its words, centred; the activity before it as a small circle at the end.
fn capsule(a: &Activity, cover: Option<std::sync::Arc<RenderImage>>, minimal: Option<&Activity>, ink: Ink) -> AnyElement {
    let (main, second, level) = words_of(a);
    let plate = match cover {
        // (the track's cover, when it has one, in place of the symbol)
        Some(c) => gpui::img(c).size(px(24.)).flex_shrink_0().rounded(px(6.)).into_any_element(),
        None => div().size(px(24.)).flex_shrink_0().rounded_full().bg(ink.accent.opacity(0.20)).flex().items_center().justify_center().child(Icon::new(icon_of(a)).size(px(13.)).text_color(ink.accent)).into_any_element(),
    };
    let mut row = h_flex().size_full().pl(px(6.)).pr(px(14.)).gap(px(10.)).items_center().justify_center().child(plate);
    // (the end box keeps 36px as a floor for a percent value and grows to a wider word such as the muted word of #3421
    // while the level bar gives up the room: a fixed 36px box wrapped that word onto two lines)
    // (a running operation says what it is before its bar: "Copying 12 items ━━━━ 40%")
    if let Activity::Transfer { title, state: TransferState::Running, fraction: Some(_) } = a {
        row = row.child(div().max_w(px(165.)).min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(title.clone()));
    }
    row = match (a, level) {
        (_, Some(l)) => row.child(level_line(l, None, ink)).child(div().min_w(px(36.)).flex_shrink_0().whitespace_nowrap().text_right().font_weight(FontWeight::SEMIBOLD).child(main)),
        (Activity::AddOn(n), None) => {
            // The sender comes first on the quiet line so a long file name never hides it.
            let detail = second.map_or_else(|| n.app.clone(), |s| format!("{} · {s}", n.app));
            row.child(
                v_flex().flex_1().min_w_0()
                    .child(div().w_full().truncate().line_height(px(16.)).font_weight(FontWeight::SEMIBOLD).child(main))
                    .child(div().w_full().truncate().text_size(px(11.)).line_height(px(13.)).text_color(ink.quiet).child(detail)),
            )
        }
        (_, None) => row.child(
            h_flex()
                .flex_1()
                .min_w_0()
                .justify_center()
                .gap(px(6.))
                .items_baseline()
                .child(div().truncate().font_weight(FontWeight::SEMIBOLD).child(main))
                .children(second.map(|s| div().truncate().text_size(px(11.)).text_color(ink.quiet).child(s))),
        ),
    };
    row.children(minimal.map(|m| {
        div().size(px(22.)).flex_shrink_0().rounded_full().bg(ink.track).flex().items_center().justify_center().child(Icon::new(icon_of(m)).size(px(11.)).text_color(ink.quiet))
            // The circle has no label and belongs to a different activity from the words beside it.
            .id("hi-minimal")
            .when(matches!(a, Activity::AddOn(_)) || matches!(m, Activity::AddOn(_)), |d| d.on_mouse_down(MouseButton::Left, |ev, _, cx| {
                if ev.click_count == 1 {
                    cx.stop_propagation();
                }
            }))
    }))
    .into_any_element()
}

/// A track change `t` (0 to 1) of the way through: the old row leaves to the left and fades, the new one comes in from the right, as
/// one strip `width` wide. The motion blur is a trail of fainter copies behind each row (to its right, as both move left), as long
/// as the rows are fast: GPUI has no blur for an element, and three copies at the speed's own length read as one.
fn sliding(old: impl Fn() -> AnyElement, new: impl Fn() -> AnyElement, t: f32, width: f32) -> AnyElement {
    let (moved, speed) = swap_at(t);
    let at = |x: f32, row: AnyElement, opacity: f32| div().absolute().top_0().left(px(x)).w(px(width)).h_full().opacity(opacity.clamp(0.0, 1.0)).child(row);
    let (old_x, new_x) = (-moved * width, (1.0 - moved) * width);
    let (old_o, new_o) = (1.0 - moved, 0.35 + 0.65 * moved);
    let mut strip = div().relative().size_full();
    for k in 1..=3 {
        let behind = speed * TRAIL_PX * k as f32 / 3.0;
        let faint = 0.30 * speed * (1.0 - k as f32 / 4.0);
        strip = strip.child(at(old_x + behind, old(), faint * old_o)).child(at(new_x + behind, new(), faint * new_o));
    }
    strip.child(at(old_x, old(), old_o)).child(at(new_x, new(), new_o)).into_any_element()
}

/// The track's bar with the time gone and the whole length, clickable where the player allows a jump.
fn seek_bar(p: &super::sources::Player, scrub: Option<f32>, bar: Rc<Cell<Bounds<Pixels>>>, ink: Ink, cx: &mut Context<HyperView>) -> Option<Div> {
    use rf_win::sysstatus::media::clock;
    let t = p.timeline?;
    let now = std::time::Instant::now();
    let at = scrub.unwrap_or_else(|| t.fraction_at(now, p.playing));
    let gone = scrub.map_or_else(|| t.position_at(now, p.playing), |s| (t.duration_ms as f64 * f64::from(s)) as u64);
    let time = |ms: u64| div().w(px(TIME_W)).flex_shrink_0().text_size(px(11.)).text_color(ink.quiet).whitespace_nowrap().child(clock(ms));
    let can = p.can_seek;
    let line = div()
        .id("hi-seek")
        .relative()
        .w(px(BAR_W))
        .h(px(16.))
        .flex()
        .items_center()
        .when(can, |d| d.cursor_pointer())
        .child(canvas(move |bounds, _, _| bar.set(bounds), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
        .child(level_line(at, Some(BAR_W), ink))
        .on_mouse_down(MouseButton::Left, cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
            // (a click on the bar never closes the island, whether the player takes a jump or not)
            cx.stop_propagation();
            if can {
                this.scrub_to(ev.position.x, cx);
            }
        }));
    Some(h_flex().gap(px(TIME_GAP)).items_center().child(time(gone).text_right()).child(line).child(time(t.duration_ms)))
}

/// The expanded form: the activity larger and centred; the music gets its track's bar and three buttons, a level its full-width line.
fn expanded(
    a: &Activity,
    cover: Option<std::sync::Arc<RenderImage>>,
    player: Option<super::sources::Player>,
    app_icon: Option<std::sync::Arc<RenderImage>>,
    scrub: Option<f32>,
    bar: Rc<Cell<Bounds<Pixels>>>,
    ink: Ink,
    cx: &mut Context<HyperView>,
) -> AnyElement {
    let (main, second, level) = words_of(a);
    let symbol = match cover {
        Some(c) => gpui::img(c).size(px(44.)).flex_shrink_0().rounded(px(9.)).into_any_element(),
        None => div().size(px(32.)).flex_shrink_0().rounded_full().bg(ink.accent.opacity(0.18)).flex().items_center().justify_center().child(Icon::new(icon_of(a)).size(px(17.)).text_color(ink.accent)).into_any_element(),
    };
    // (which program plays, small, under the artist; with more than one, "Spotify · 2/3", and a click turns to the next)
    let app = player.as_ref().filter(|p| !p.app.is_empty()).map(|p| {
        let line = h_flex()
            .gap(px(5.))
            .items_center()
            .text_size(px(11.))
            .text_color(ink.quiet)
            .children(app_icon.map(|i| gpui::img(i).size(px(13.)).flex_shrink_0()))
            .child(div().truncate().child(super::super::cc_model::media_source_line(&p.app, p.source, p.sources)));
        if p.sources < 2 {
            return line.into_any_element();
        }
        line.id("hi-source")
            .cursor_pointer()
            .hover(move |s| s.text_color(ink.text))
            .child(Icon::new(L::Repeat).size(px(11.)))
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| {
                // (not the player's click: the line turns the card, it does not open the program)
                cx.stop_propagation();
                super::next_source(cx);
            }))
            .into_any_element()
    });
    let app = match a {
        Activity::AddOn(n) => Some(div().truncate().text_size(px(11.)).text_color(ink.quiet).child(n.app.clone()).into_any_element()),
        _ => app,
    };
    let head = h_flex()
        .gap(px(10.))
        .items_center()
        .justify_center()
        .when(matches!(a, Activity::AddOn(_)), |d| d.max_w_full())
        .child(symbol)
        .child(
            v_flex()
                .min_w_0()
                .child(div().truncate().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(main))
                .children(second.map(|s| div().truncate().text_size(px(12.)).text_color(ink.quiet).child(s)))
                .children(app),
        );
    // (the cover and the words bring the player forward)
    let head = match player.as_ref().is_some_and(|p| !p.aumid.is_empty()) {
        true => head
            .id("hi-player")
            .max_w_full()
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| {
                cx.stop_propagation();
                super::sources::open_player();
                cx.defer(|cx| super::apply(Event::Collapse, cx));
            }))
            .into_any_element(),
        false => head.into_any_element(),
    };
    // (before the buttons: their closure holds `cx`)
    let track = player.as_ref().and_then(|p| seek_bar(p, scrub, bar, ink, cx));
    let button = |id: &'static str, icon: L, t: rf_win::sysstatus::media::Transport, big: bool, on: bool| {
        let d = if big { 36.0 } else { 30.0 };
        div()
            .id(id)
            .size(px(d))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            // (play / pause: a white disc with a black symbol, as the switches' white knob, readable on any accent and any cover;
            // the accent fill with a white symbol was faint on light accents)
            .when(big, |b| b.bg(gpui::white()))
            // (what the player does not allow is dimmed; it still takes the click, which would otherwise close the island)
            .when(!on, |b| b.opacity(0.35).cursor_default())
            .when(on, |b| b.hover(move |s| s.bg(if big { gpui::white().opacity(0.85) } else { ink.track })))
            .child(Icon::new(icon).size(px(if big { 17. } else { 15. })).text_color(if big { Hsla::black() } else { ink.text }))
            .on_mouse_down(MouseButton::Left, cx.listener(move |_, _, _, cx| {
                cx.stop_propagation();
                if on {
                    super::transport(t, cx);
                }
            }))
    };
    let gap = if matches!(a, Activity::Music { .. }) { 8. } else { 12. };
    let mut col = v_flex().size_full().items_center().justify_center().gap(px(gap)).px(px(PAD)).child(head).children(track);
    if let Activity::Music { playing, .. } = a {
        use rf_win::sysstatus::media::Transport;
        let can = player.unwrap_or_default();
        col = col.child(
            h_flex()
                .gap(px(14.))
                .items_center()
                .child(button("hi-prev", L::SkipBack, Transport::Previous, false, can.can_previous))
                .child(button("hi-toggle", if *playing { L::Pause } else { L::Play }, Transport::PlayPause, true, can.can_toggle))
                .child(button("hi-next", L::SkipForward, Transport::Next, false, can.can_next)),
        );
    }
    if let Some(l) = level {
        col = col.child(level_line(l, Some(280.0), ink));
    }
    col.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{Activity, bar_fraction, is_new_track, swap_at};

    #[test]
    fn the_pointer_on_the_bar_is_a_place_in_the_track() {
        assert_eq!(bar_fraction(150.0, 100.0, 200.0), 0.25);
        assert_eq!(bar_fraction(20.0, 100.0, 200.0), 0.0, "left of it: the start");
        assert_eq!(bar_fraction(900.0, 100.0, 200.0), 1.0);
        assert_eq!(bar_fraction(150.0, 100.0, 0.0), 0.0, "not drawn yet");
    }

    fn song(title: &str, artist: &str, playing: bool) -> Activity {
        Activity::Music { title: title.into(), artist: artist.into(), app: "Spotify".into(), playing }
    }

    #[test]
    fn only_another_title_or_artist_is_a_new_track() {
        assert!(is_new_track(&song("A", "X", true), &song("B", "X", true)));
        assert!(is_new_track(&song("A", "X", true), &song("A", "Y", true)));
        assert!(!is_new_track(&song("A", "X", true), &song("A", "X", false)), "a pause is the same track");
        assert!(!is_new_track(&Activity::Brightness { level: 0.5 }, &song("A", "X", true)));
    }

    #[test]
    fn the_rows_start_and_end_at_rest_and_move_fastest_midway() {
        assert_eq!(swap_at(0.0), (0.0, 0.0));
        let (end, still) = swap_at(1.0);
        assert!((end - 1.0).abs() < 1e-6 && still.abs() < 1e-6);
        let (mid, fastest) = swap_at(0.5);
        assert!((mid - 0.5).abs() < 1e-6 && (fastest - 1.0).abs() < 1e-6);
        assert!(swap_at(0.25).1 < fastest && swap_at(0.75).1 < fastest);
        let mut last = -1.0;
        for i in 0..=20 {
            let (m, _) = swap_at(i as f32 / 20.0);
            assert!(m >= last, "the rows never move back");
            last = m;
        }
    }
}
