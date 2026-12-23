//! The input language shown for a moment where the user types, when it was switched (the setting "Dil değişince göster", off by
//! default): the language's short name in a small plate under the text caret of the window with the keyboard, or beside the pointer,
//! for about a second, then it fades. What is a switch, where the caret is and where the plate goes are `rf_win::dock::lang_hint`
//! (pure where it can be, and tested); this is the looking and the window.
//!
//! WHY THE DOCK SHOWS IT. The dock is the process that runs all the time while the user has it in the taskbar's place (rustyfiles' own
//! windows may all be closed), its right island already shows the language of the window in front, and it already owns pop-ups that
//! are never activated. A sign of its own in the main app would have to be running when the user types elsewhere, which it is not. So
//! the sign is the dock's: with the dock off there is none (the setting is on the Dock page, inert while the dock is off), as Windows'
//! own language indicator goes with the taskbar.
//!
//! THE NAME is the one the right island's button shows (`rf_win::inputlang::code`: "ENG", "RUS", "UKR", the three letters Windows'
//! own indicator writes), so that the sign and the button never disagree.
//!
//! THE WINDOW is made when the first switch is seen, never at the dock's start, and kept hidden afterwards (as the tray's tip). It is
//! never activated and never takes the keyboard (an island-styled tool window, shown with `SWP_NOACTIVATE`), and the pointer and every
//! click go through it (`rf_win::dock::island::make_click_through`): it stands over the text the user is working in. A full-screen
//! program in front gets no sign.
//!
//! WHAT RUNS. While the setting is on, one worker looks at the keyboard's window and its layout a few times a second (the same two
//! system calls as the right island's look; every few seconds only, while the user has one layout). The caret is read only for a
//! switch. With the setting off nothing runs.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gpui::*;
use rf_win::dock::lang_hint::{self as rules, Anchor, SwitchWatch};
use rf_win::dock::layout::Rect;
use rf_win::dock::panel as geo;

use super::host;
use super::look::{self, Tint};
use super::popup_win;

/// How often the keyboard is looked at while the user has two layouts or more (a switch shows at most this late).
const LOOK_EVERY: Duration = Duration::from_millis(100);
/// The same with one layout: only whether a second one was added.
const LOOK_IDLE: Duration = Duration::from_secs(5);
/// The longest the worker looks without asking whether it is still wanted (the setting may have gone off, the dock may be ending).
const ROUND: Duration = Duration::from_secs(10);
/// A frame of the fade.
const FRAME: Duration = Duration::from_millis(16);

struct Made {
    handle: WindowHandle<HintView>,
    hwnd: isize,
}

struct HintHost {
    on: bool,
    /// Bumped whenever the looking starts or stops (the setting, the dock's end): a worker of an earlier one ends. Shared with the
    /// worker, which looks at it before every reading: switched off, it stops at once and asks no program for its caret any more.
    looking: Arc<AtomicU64>,
    made: Option<Made>,
    /// Bumped at every showing: the fade of an earlier one stops.
    shown: u64,
}

impl Global for HintHost {}

/// The dock starts: the looking begins if the setting is on.
pub fn start(cx: &mut App) {
    if !cx.has_global::<HintHost>() {
        cx.set_global(HintHost { on: false, looking: Arc::new(AtomicU64::new(0)), made: None, shown: 0 });
    }
    on_settings(cx);
}

/// The settings were read again: the looking follows the switch. A sign that is up when it goes off goes at once.
pub fn on_settings(cx: &mut App) {
    let want = cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_language_hint);
    let Some(h) = cx.try_global::<HintHost>() else { return };
    if h.on == want {
        return;
    }
    let h = cx.global_mut::<HintHost>();
    h.on = want;
    let looking = h.looking.fetch_add(1, Ordering::AcqRel) + 1;
    let live = h.looking.clone();
    if want {
        watch(looking, live, cx);
    } else {
        hide(cx);
    }
}

/// The toolkit's id of the window, when it has been made.
pub fn window_ids(cx: &App) -> Vec<WindowId> {
    cx.try_global::<HintHost>().and_then(|h| h.made.as_ref().map(|m| m.handle.window_id())).into_iter().collect()
}

/// The dock ends: the looking stops and the window goes.
pub fn shutdown(cx: &mut App) {
    if !cx.has_global::<HintHost>() {
        return;
    }
    let host = cx.remove_global::<HintHost>();
    host.looking.fetch_add(1, Ordering::AcqRel);
    if let Some(m) = host.made {
        let _ = m.handle.update(cx, |_, window, _| window.remove_window());
    }
}

fn still_looking(looking: u64, cx: &App) -> bool {
    cx.try_global::<HintHost>().is_some_and(|h| h.on && h.looking.load(Ordering::Acquire) == looking)
}

/// A switch that was seen, with what the sign needs: the name, where it goes, and that place's monitor.
struct Seen {
    code: String,
    anchor: Anchor,
    monitor: rf_win::dock::MonitorInfo,
}

/// The looking: a worker reads the keyboard and comes back with a switch (or after [`ROUND`], to ask whether it is still wanted).
fn watch(looking: u64, live: Arc<AtomicU64>, cx: &mut App) {
    cx.spawn(async move |cx| {
        let t0 = Instant::now();
        let mut switches = SwitchWatch::new();
        loop {
            let (timers, live) = (cx.background_executor().clone(), live.clone());
            let (back, seen) = cx
                .background_executor()
                .spawn(async move {
                    let began = Instant::now();
                    loop {
                        // (switched off, or the dock is ending: no more reading, no program asked for its caret)
                        if live.load(Ordering::Acquire) != looking {
                            return (switches, None);
                        }
                        let layouts = rf_win::inputlang::layouts().len();
                        let reading = if layouts >= 2 { rules::read() } else { None };
                        if let Some(layout) = switches.see(t0.elapsed().as_millis() as u64, layouts, reading) {
                            let seen = reading.and_then(|r| locate(r.window, rf_win::inputlang::code(layout)));
                            return (switches, seen);
                        }
                        if began.elapsed() >= ROUND {
                            return (switches, None);
                        }
                        timers.timer(if layouts >= 2 { LOOK_EVERY } else { LOOK_IDLE }).await;
                    }
                })
                .await;
            switches = back;
            let go_on = cx.update(|cx| {
                if !still_looking(looking, cx) {
                    return false;
                }
                if let Some(seen) = seen {
                    show(seen, cx);
                }
                true
            });
            if !go_on {
                break;
            }
        }
    })
    .detach();
}

/// Where the sign of a switch in `window` goes: at its caret, else at the pointer (worker thread: the caret may be asked of the program).
fn locate(window: isize, code: String) -> Option<Seen> {
    if code.is_empty() {
        return None;
    }
    let anchor = rules::caret(window).map(Anchor::Caret).or_else(|| geo::cursor().map(|(x, y)| Anchor::Pointer(x, y)))?;
    let (x, y) = anchor.point();
    let monitor = rules::monitor_at(x, y)?;
    Some(Seen { code, anchor, monitor })
}

/// The window, made now if it was not. `None` when it cannot be made.
fn ensure_window(near: Rect, scale: f32, cx: &mut App) -> Option<(WindowHandle<HintView>, isize)> {
    if let Some(m) = cx.try_global::<HintHost>().and_then(|h| h.made.as_ref()) {
        return Some((m.handle, m.hwnd));
    }
    let display = cx.primary_display().map(|d| d.id());
    let handle = popup_win::open_hidden(rules::size("ENG"), display, near, scale, hide, |_, _| HintView::default(), cx)?;
    let hwnd = handle.update(cx, |_, window, _| crate::look::window::hwnd_of(window)).ok().filter(|h| *h != 0)?;
    if let Err(e) = rf_win::dock::island::make_click_through(hwnd) {
        log::warn!("dock: the language sign's window could not be styled: {e:#}");
    }
    cx.global_mut::<HintHost>().made = Some(Made { handle, hwnd });
    Some((handle, hwnd))
}

/// Shows the sign for a switch (again, with the new name, when one is up), then fades it.
fn show(seen: Seen, cx: &mut App) {
    if host::any_fullscreen(cx) {
        return;
    }
    let scale = seen.monitor.scale();
    let rect = rules::place(seen.anchor, rules::size(&seen.code), scale, seen.monitor.work);
    let Some((handle, hwnd)) = ensure_window(rect, scale, cx) else { return };
    let dark = cx.try_global::<look::Env>().is_none_or(|e| e.dark);
    let _ = handle.update(cx, |v, _, cx| v.set(seen.code, dark, cx));
    let shown = {
        let h = cx.global_mut::<HintHost>();
        h.shown += 1;
        h.shown
    };
    let animate = crate::settings::animations();
    cx.spawn(async move |cx| {
        // the new name is drawn first, then the window is shown (as the tray's tip: never a frame of the previous name)
        let _ = handle.update(cx, |_, window, _| window.refresh());
        cx.background_executor().timer(FRAME).await;
        if !cx.update(|cx| is_showing(shown, cx)) {
            return;
        }
        // Shown from here, outside any update: moving the window makes Windows send it its messages at once. On a monitor of another
        // DPI the toolkit takes the size Windows suggests for the new DPI; the second placing puts back the one worked out here.
        geo::show_at(hwnd, rect);
        if rf_win::dock::island::rect(hwnd) != Some(rect) {
            geo::show_at(hwnd, rect);
        }
        let began = Instant::now();
        cx.background_executor().timer(Duration::from_millis(rules::HOLD_MS)).await;
        loop {
            let opacity = rules::opacity_at(began.elapsed().as_millis() as u64, animate);
            let going = cx.update(|cx| {
                if !is_showing(shown, cx) {
                    return false;
                }
                match opacity {
                    Some(o) => {
                        let _ = handle.update(cx, |v, _, cx| v.fade(o, cx));
                        true
                    }
                    None => false,
                }
            });
            if !going {
                break;
            }
            cx.background_executor().timer(FRAME).await;
        }
        if cx.update(|cx| is_showing(shown, cx)) {
            geo::hide(hwnd);
            cx.update(|cx| {
                let _ = handle.update(cx, |v, _, cx| v.clear(cx));
            });
        }
    })
    .detach();
}

/// Whether the showing `shown` is still the one on the screen.
fn is_showing(shown: u64, cx: &App) -> bool {
    cx.try_global::<HintHost>().is_some_and(|h| h.on && h.shown == shown)
}

/// The sign goes now (the setting went off; Alt+F4 on it). A fade that is running sees the new showing count and stops.
fn hide(cx: &mut App) {
    let Some(h) = cx.try_global::<HintHost>() else { return };
    let Some(m) = h.made.as_ref() else { return };
    let (handle, hwnd) = (m.handle, m.hwnd);
    cx.global_mut::<HintHost>().shown += 1;
    cx.spawn(async move |cx| {
        geo::hide(hwnd);
        cx.update(|cx| {
            let _ = handle.update(cx, |v, _, cx| v.clear(cx));
        });
    })
    .detach();
}

// ---------------------------------------------------------------- the view

/// The plate: as opaque as the islands' own fill when they are drawn without glass, so that the name reads over any text.
fn plate(dark: bool) -> Tint {
    if dark { Tint::new(0x1C1C1E, 0.94) } else { Tint::new(0xF5F5F7, 0.96) }
}

#[derive(Default)]
pub struct HintView {
    code: SharedString,
    dark: bool,
    opacity: f32,
}

impl HintView {
    fn set(&mut self, code: String, dark: bool, cx: &mut Context<Self>) {
        self.code = code.into();
        self.dark = dark;
        self.opacity = 1.0;
        cx.notify();
    }

    fn fade(&mut self, opacity: f32, cx: &mut Context<Self>) {
        self.opacity = opacity;
        cx.notify();
    }

    /// Hidden: nothing is drawn until the next showing.
    fn clear(&mut self, cx: &mut Context<Self>) {
        self.code = SharedString::default();
        cx.notify();
    }
}

impl Render for HintView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        if self.code.is_empty() {
            return div().size_full().into_any_element();
        }
        div()
            .size_full()
            .opacity(self.opacity)
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(7.))
            .border_1()
            .border_color(look::separator(self.dark).hsla())
            .bg(plate(self.dark).hsla())
            .text_color(look::text(self.dark).hsla())
            .text_size(px(rules::TEXT))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .child(self.code.clone())
            .into_any_element()
    }
}
