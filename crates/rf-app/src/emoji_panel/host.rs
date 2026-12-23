//! One opening owns the target, window and ordered input stream across all four tabs.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures::{StreamExt as _, channel::mpsc};
use gpui::*;
use rf_win::inputlang::search as keyboard;
use rf_win::cliphist::{caret, paste};
use rf_win::dock::panel;
use rf_win::shellhost::input_panel::{self, View};
use rf_win::winkey::{EmojiKey, Shared};

use super::data;
use super::grid::{Grid, Layout};
use super::history::worker::History;
use super::view::Panel;
use super::tabs::Tab;
use crate::clip_panel;
use crate::settings::Settings;
use crate::shell::keylayer;

static GENERATION: AtomicU64 = AtomicU64::new(0);

struct Session {
    generation: u64,
    target: isize,
    shared: Arc<Shared>,
    shown: Option<Layout>,
    origin: View,
    tab: Tab,
    route: u16,
    emoji_ready: bool,
    waiting_for_emoji: bool,
    input: mpsc::Sender<(u16, EmojiKey)>,
    pending_edits: usize,
    language: &'static str,
}

impl Global for Session {}

struct Popup {
    handle: WindowHandle<Panel>,
    hwnd: isize,
    surface: rf_ui::look::Popup,
}

impl Global for Popup {}

fn token(generation: u64) -> u16 {
    (generation % u64::from(u16::MAX)) as u16 + 1
}

/// Only an actual failure belongs to Windows. A cancelled opening must leave both panels shut.
fn request_windows(generation: u64, latest: u64, target: isize, front: isize) -> bool {
    generation == latest && (target == 0 || target == front)
}

fn current(generation: u64, cx: &App) -> bool {
    cx.try_global::<Session>().is_some_and(|s| s.generation == generation)
}

fn valid(s: &Session, cx: &App) -> bool {
    let enabled = match s.origin {
        View::Emoji => keylayer::emoji_enabled(cx) && s.shared.emoji_on(),
        View::Clipboard => clip_panel::status(cx) == clip_panel::Status::Ready,
    };
    enabled && s.language == rf_i18n::active().code() && !s.shared.standing_down()
        && rf_win::window::foreground() == s.target
        && (s.shown.is_none() || s.shared.emoji_session() == s.route)
}

#[derive(Debug, PartialEq)]
enum Press { Close, Switch, Open, Windows }

fn press(tab: Option<Tab>, view: View, ours: bool) -> Press {
    if !ours { Press::Windows }
    else if tab == Some(Tab::shortcut(view)) { Press::Close }
    else if tab.is_some() { Press::Switch }
    else { Press::Open }
}

fn next_route() -> u16 {
    static ROUTE: AtomicU64 = AtomicU64::new(0);
    token(ROUTE.fetch_add(1, Ordering::Relaxed))
}

pub(super) type Ready = (Arc<data::Index>, Grid, u8, keyboard::Layout);

pub(crate) fn toggle(view: View, ours: bool, shared: Arc<Shared>, cx: &mut App) {
    let tab = Tab::shortcut(view);
    let session = cx.try_global::<Session>();
    let active = session.map(|s| if s.waiting_for_emoji { Tab::Emoji } else { s.tab });
    match press(active, view, ours) {
        Press::Close => {
            let s = cx.global::<Session>();
            if s.shown.is_some() { dismiss(s.generation, cx); } else { cancel(cx); }
            return;
        }
        Press::Switch => {
            let s = cx.global::<Session>();
            if s.shown.is_some() && valid(s, cx) {
                // Win+V can beat the names and the IME probe. Keep the same
                // window and list until it is safe to take the first letter.
                if tab == Tab::Emoji && !s.emoji_ready {
                    let handle = cx.global::<Popup>().handle;
                    if handle.update(cx, |v, _, _| v.loading()).unwrap_or(false) {
                        cx.global_mut::<Session>().waiting_for_emoji = true;
                        return;
                    }
                }
                let handle = cx.global::<Popup>().handle;
                cx.global_mut::<Session>().origin = view;
                if handle.update(cx, |v, _, cx| v.select(tab, false, cx)).unwrap_or(false) {
                    return;
                }
            }
            // A press before the window appears supersedes its pending workers.
        }
        Press::Windows => {
            cancel(cx);
            windows(view, GENERATION.load(Ordering::Acquire), rf_win::window::foreground(), shared, cx);
            return;
        }
        Press::Open => {}
    }
    cancel(cx);
    let generation = GENERATION.load(Ordering::Acquire);
    let target = rf_win::window::foreground();
    let (input, mut keys) = mpsc::channel(rf_win::winkey::queue::CAPACITY);
    cx.set_global(Session { generation, target, shared, shown: None, input, pending_edits: 0,
        origin: view, tab, route: next_route(), emoji_ready: false, waiting_for_emoji: false, language: rf_i18n::active().code() });
    if target == 0 {
        fallback(generation, target, cx);
        return;
    }
    let names = data::load(cx);
    let history = History::start(cx);
    let placement = cx.background_executor().spawn(async move { Layout::monitor(caret::find_anchor(target)) });
    let keyboard = cx.background_executor().spawn(async move { keyboard::layout(target) });
    cx.spawn(async move |cx| {
        let Some(layout) = placement.await else {
            cx.update(|cx| fallback(generation, target, cx));
            return;
        };
        // History can open with an active IME, missing names or a slow drive.
        if view == View::Clipboard && !cx.update(|cx| open(layout, None, generation, target, cx)) {
            return;
        }
        let index = names.await;
        let keyboard = keyboard.await;
        let executor = cx.background_executor().clone();
        let ready = cx.background_executor().spawn(async move {
            let index = index?;
            let read = history.open(index.entries());
            let timeout = executor.timer(Duration::from_millis(150));
            futures::pin_mut!(read, timeout);
            let prefs = match futures::future::select(read, timeout).await {
                futures::future::Either::Left((prefs, _)) => prefs,
                futures::future::Either::Right(_) => Default::default(),
            };
            let grid = Grid::new(layout, prefs.recent, index.entries().iter().enumerate()
                .filter(|(id, e)| *id == e.family).map(|(id, e)| (id, usize::from(e.group))))?;
            Some((index, grid, prefs.tone, keyboard?))
        }).await;
        cx.update(|cx| {
            if !current(generation, cx) { return; }
            if view == View::Emoji {
                open(layout, ready, generation, target, cx);
            } else {
                let waiting = cx.global::<Session>().waiting_for_emoji;
                let available = ready.is_some();
                cx.global_mut::<Session>().emoji_ready = available;
                let handle = cx.global::<Popup>().handle;
                let loaded = handle.update(cx, |v, _, cx| v.loaded(ready, cx)).is_ok();
                if waiting && valid(cx.global::<Session>(), cx) {
                    let ours = available && loaded && keylayer::emoji_enabled(cx);
                    let shared = cx.global::<Session>().shared.clone();
                    cx.global_mut::<Session>().waiting_for_emoji = false;
                    toggle(View::Emoji, ours, shared, cx);
                }
            }
        });
    }).detach();

    cx.spawn(async move |cx| {
        while let Some((route, key)) = keys.next().await {
            if GENERATION.load(Ordering::Acquire) != generation { break; }
            // Navigation uses no keyboard layout. Keep it ordered behind text,
            // including a translation still in flight when the user clicks a tab.
            let stroke = match key {
                EmojiKey::Nav(k) => Some((None, keyboard::Stroke::Nav(k))),
                EmojiKey::BackTab => Some((None, keyboard::Stroke::BackTab)),
                _ => cx.background_executor().spawn(async move { keyboard::translate(target, key) }).await
                    .map(|(layout, stroke)| (Some(layout), stroke)),
            };
            if !cx.update(|cx| {
                if !current(generation, cx) { return false; }
                let s = cx.global::<Session>();
                if route != s.route { return true; }
                if let Some((layout, stroke)) = stroke && valid(s, cx) {
                    if edits(key) {
                        cx.global_mut::<Session>().pending_edits -= 1;
                    }
                    let handle = cx.global::<Popup>().handle;
                    if handle.update(cx, |v, _, cx| v.input(layout, stroke, cx)).is_ok() {
                        return true;
                    }
                }
                cancel(cx);
                false
            }) { break; }
        }
    }).detach();
}

fn open(layout: Layout, ready: Option<Ready>, generation: u64, target: isize, cx: &mut App) -> bool {
    if !current(generation, cx) { return false; }
    if target != rf_win::window::foreground() {
        cancel(cx);
        return false;
    }
    if (ready.is_some() || cx.global::<Session>().origin == View::Clipboard)
        && show(layout, ready, generation, cx) {
        return true;
    }
    fallback(generation, target, cx);
    false
}

pub(super) fn switch(generation: u64, tab: Tab, keyboard: bool, cx: &mut App) -> bool {
    if !current(generation, cx) { return false; }
    let s = cx.global::<Session>();
    if !valid(s, cx) || (tab == Tab::Emoji && !s.emoji_ready) { return false; }
    // A pointer click or shortcut supersedes queued keys. Arrow navigation
    // belongs to that queue and must keep its following Enter.
    let route = if keyboard { s.route } else { next_route() };
    if !s.shared.switch_panel(s.route, route, tab.mode()) { return false; }
    let s = cx.global_mut::<Session>();
    if !keyboard { s.pending_edits = 0; }
    s.waiting_for_emoji = false;
    s.route = route;
    s.tab = tab;
    true
}

fn fallback(generation: u64, target: isize, cx: &mut App) {
    if !current(generation, cx) { return; }
    let s = cx.remove_global::<Session>();
    windows(s.origin, generation, target, s.shared, cx);
}

fn windows(view: View, generation: u64, target: isize, shared: Arc<Shared>, cx: &mut App) {
    cx.background_executor().spawn(async move {
        let current_target = || request_windows(generation, GENERATION.load(Ordering::Acquire), target, rf_win::window::foreground());
        if current_target() && let Err(e) = input_panel::show_after_capture(view, current_target) && current_target() {
            shared.panel_failed(view);
            log::warn!("{}: Windows could not open its input panel: {e}", view.shortcut());
        }
    }).detach();
}

fn window_for(layout: Layout, cx: &mut App) -> Option<(WindowHandle<Panel>, isize)> {
    let s = cx.global::<Settings>();
    let surface = crate::theme::popup(cx, s.backdrop_in_use() == crate::settings::BackdropPref::Glass, false);
    if let Some(w) = cx.try_global::<Popup>() {
        if w.surface == surface && panel::exists(w.hwnd) {
            return Some((w.handle, w.hwnd));
        }
        let old = cx.remove_global::<Popup>();
        let _ = old.handle.update(cx, |_, window, _| window.remove_window());
    }

    let r = layout.rect;
    let origin = point(px(r.left as f32 / layout.scale), px(r.top as f32 / layout.scale));
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, size(px(layout.width), px(layout.height))))),
        titlebar: None,
        focus: false,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        inactive_frame_interval: None,
        window_background: surface.background(false),
        ..Default::default()
    };
    let handle = cx.open_window_sync(opts, move |window, cx| {
        window.on_window_should_close(cx, |_, cx| {
            cx.defer(cancel);
            false
        });
        cx.new(|_| Panel::new(surface))
    }).ok()?;
    let hwnd = handle.update(cx, |_, window, cx| {
        crate::theme::style_popup(window, cx, crate::theme::Palette::for_window(window).dark, false)
    }).ok()?;
    if hwnd == 0 || !rf_win::cliphist::make_no_activate(hwnd) {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
        return None;
    }
    cx.set_global(Popup { handle, hwnd, surface });
    Some((handle, hwnd))
}

fn show(layout: Layout, ready: Option<Ready>, generation: u64, cx: &mut App) -> bool {
    let tab = cx.global::<Session>().tab;
    let emoji_ready = ready.is_some();
    let Some((handle, hwnd)) = window_for(layout, cx) else { return false };
    if !valid(cx.global::<Session>(), cx) || !panel::show_at(hwnd, layout.rect) {
        return false;
    }
    if !rf_win::cliphist::panel_visible(hwnd) || rf_win::window::foreground() != cx.global::<Session>().target {
        panel::hide(hwnd);
        return false;
    }
    if handle.update(cx, |v, window, cx| v.show(layout, tab, ready, generation, hwnd, window, cx)).is_err() {
        panel::hide(hwnd);
        return false;
    }
    let s = cx.global_mut::<Session>();
    s.shown = Some(layout);
    s.emoji_ready = emoji_ready;
    s.shared.set_panel_session(s.route, tab.mode());
    cx.spawn(async move |cx| {
        let mut layout = layout;
        let mut ticks = 0;
        loop {
            cx.background_executor().timer(Duration::from_millis(50)).await;
            ticks += 1;
            let next = if ticks == 10 {
                ticks = 0;
                cx.background_executor().spawn(async move { Layout::monitor(layout.anchor) }).await
            } else {
                Some(layout)
            };
            if !cx.update(|cx| {
                if !current(generation, cx) {
                    return false;
                }
                let s = cx.global::<Session>();
                let outside = panel::any_button_down() && panel::cursor().is_some_and(|(x, y)| !layout.rect.contains(x, y));
                if outside || !valid(s, cx) || !rf_win::cliphist::panel_visible(hwnd) {
                    cancel(cx);
                    return false;
                }
                let Some(next) = next else {
                    cancel(cx);
                    return false;
                };
                if !s.shared.renew_emoji(s.route) {
                    cancel(cx);
                    return false;
                }
                if s.tab == Tab::Clipboard {
                    let _ = handle.update(cx, |v, _, cx| v.refresh_clipboard(cx));
                }
                if next != layout {
                    if !panel::reposition(hwnd, next.rect) || handle.update(cx, |v, _, cx| v.resize(next, cx)).is_err() {
                        cancel(cx);
                        return false;
                    }
                    layout = next;
                    cx.global_mut::<Session>().shown = Some(next);
                }
                true
            }) {
                break;
            }
        }
    }).detach();
    true
}

pub(crate) fn settings_changed(cx: &mut App) {
    if let Some(s) = cx.try_global::<Session>() {
        if !valid(s, cx) {
            cancel(cx);
        } else if s.waiting_for_emoji && !keylayer::emoji_enabled(cx) {
            cx.global_mut::<Session>().waiting_for_emoji = false;
        }
    }
}

pub(crate) fn cancel(cx: &mut App) {
    GENERATION.fetch_add(1, Ordering::AcqRel);
    if cx.has_global::<Session>() {
        let s = cx.remove_global::<Session>();
        if s.shown.is_some() {
            s.shared.set_emoji_session(0);
        }
    }
    hide(cx);
}

fn hide(cx: &mut App) {
    let Some(w) = cx.try_global::<Popup>() else { return };
    let (hwnd, handle) = (w.hwnd, w.handle);
    if rf_win::cliphist::panel_visible(hwnd) {
        panel::hide(hwnd);
    }
    let _ = handle.update(cx, |v, _, cx| v.hide(cx));
}

pub(super) fn dismiss(generation: u64, cx: &mut App) {
    if !current(generation, cx) {
        return;
    }
    let s = cx.remove_global::<Session>();
    s.shared.set_emoji_session(0);
    if !crate::settings::animations() {
        hide(cx);
        return;
    }
    let handle = cx.global::<Popup>().handle;
    let _ = handle.update(cx, |v, _, cx| v.closing(cx));
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_millis(u64::from(panel::ANIM_MS))).await;
        cx.update(|cx| {
            if GENERATION.load(Ordering::Acquire) == generation {
                hide(cx);
            }
        });
    }).detach();
}

fn edits(key: EmojiKey) -> bool {
    matches!(key, EmojiKey::Text { .. } | EmojiKey::Backspace)
}

pub(crate) fn key(key: EmojiKey, session: u16, cx: &mut App) {
    let Some(s) = cx.try_global::<Session>() else { return };
    if s.shown.is_none() || s.route != session {
        return;
    }
    if !valid(s, cx) {
        cancel(cx);
        return;
    }
    let s = cx.global_mut::<Session>();
    s.waiting_for_emoji = false;
    if s.input.try_send((session, key)).is_err() {
        cancel(cx);
    } else if edits(key) {
        s.pending_edits += 1;
    }
}

pub(super) enum Choice {
    Text(String, Option<usize>),
    Clipboard(u64),
}

pub(super) fn choose(generation: u64, tab: Tab, choice: Choice, cx: &mut App) {
    if !current(generation, cx) { return; }
    let s = cx.global::<Session>();
    let Some(layout) = s.shown else { return };
    if s.pending_edits != 0 || s.tab != tab { return; }
    if !valid(s, cx) {
        cancel(cx);
        return;
    }
    let (target, owner) = (s.target, cx.global::<Popup>().hwnd);
    dismiss(generation, cx);
    let job = match choice {
        Choice::Clipboard(id) => {
            let Some(job) = clip_panel::paste_entry(id, target, cx) else { return };
            job
        }
        Choice::Text(text, id) => {
            let listener = clip_panel::listener(cx);
            let history = cx.global::<History>().clone();
            cx.background_executor().spawn(async move {
                paste::paste_text_with(text, target, owner, listener.as_deref(), || {
                    if let Some(id) = id { history.pick(id); }
                })
            })
        }
    };
    cx.spawn(async move |cx| {
        let result = job.await;
        let Some(note) = clip_panel::note_for(result) else { return };
        cx.update(|cx| {
            if GENERATION.load(Ordering::Acquire) != generation { return; }
            // Reuse the same non-activating window. Retire the closing animation first.
            cancel(cx);
            let generation = GENERATION.load(Ordering::Acquire);
            let Some((handle, hwnd)) = window_for(layout, cx) else { return };
            let mut rect = layout.rect;
            rect.bottom = rect.top + (72. * layout.scale).round() as i32;
            if !panel::show_at(hwnd, rect) { return; }
            let _ = handle.update(cx, |v, window, cx| v.note(note, hwnd, window, cx));
            cx.spawn(async move |cx| {
                cx.background_executor().timer(Duration::from_secs(3)).await;
                cx.update(|cx| {
                    if GENERATION.load(Ordering::Acquire) == generation { hide(cx); }
                });
            }).detach();
        });
    }).detach();
}

pub(super) fn settings(generation: u64, cx: &mut App) {
    if current(generation, cx) && cx.global::<Session>().tab == Tab::Clipboard {
        let page = if clip_panel::status(cx) == clip_panel::Status::Unavailable { "shell/dockleft" } else { "input/shortcuts" };
        cancel(cx);
        crate::dock::actions::run_rustyfiles(vec![format!("--settings={page}")]);
    }
}

#[cfg(test)]
mod tests {
    use super::{request_windows, token, press, Press, Tab, View};

    #[test]
    fn shortcuts_toggle_the_visible_tab_only_when_owned() {
        for (view, tab, other) in [(View::Emoji, Tab::Emoji, Tab::Clipboard), (View::Clipboard, Tab::Clipboard, Tab::Emoji)] {
            assert_eq!(press(None, view, true), Press::Open);
            assert_eq!(press(Some(tab), view, true), Press::Close);
            for active in [other, Tab::Symbols, Tab::Kaomoji] {
                assert_eq!(press(Some(active), view, true), Press::Switch);
                assert_eq!(press(Some(active), view, false), Press::Windows);
            }
        }
    }

    #[test]
    fn a_failed_open_falls_back_only_for_the_same_request_and_target() {
        assert!(request_windows(7, 7, 10, 10));
        assert!(request_windows(7, 7, 0, 0));
        assert!(!request_windows(7, 8, 10, 10));
        assert!(!request_windows(7, 7, 10, 11));
        assert!(!request_windows(7, 8, 0, 0));
        assert_ne!(token(65535), 0);
        assert_ne!(token(65535), token(65536));
    }
}
