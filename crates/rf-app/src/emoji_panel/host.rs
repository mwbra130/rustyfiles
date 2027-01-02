//! One opening owns the target, window and ordered input stream across all four tabs.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use futures::{StreamExt as _, channel::mpsc};
use gpui::*;
use rf_win::inputlang::search as keyboard;
use rf_win::cliphist::{caret, paste};
use rf_win::dock::panel;
use rf_win::shellhost::input_panel::{self, View};
use rf_win::winkey::{EmojiEdit, EmojiKey, Shared};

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
        // a session never opens for voice typing: Windows is asked for it instead (issue 8314)
        View::Dictation => false,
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
    else if tab.is_some() && tab == Tab::shortcut(view) { Press::Close }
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
                if tab == Some(Tab::Emoji) && !s.emoji_ready {
                    let handle = cx.global::<Popup>().handle;
                    if handle.update(cx, |v, _, _| v.loading()).unwrap_or(false) {
                        cx.global_mut::<Session>().waiting_for_emoji = true;
                        return;
                    }
                }
                let handle = cx.global::<Popup>().handle;
                cx.global_mut::<Session>().origin = view;
                if let Some(tab) = tab && handle.update(cx, |v, _, cx| v.select(tab, false, cx)).unwrap_or(false) {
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
        // (a view with no tab of ours is asked of Windows above and never opens a session)
        origin: view, tab: tab.unwrap_or(Tab::Emoji), route: next_route(), emoji_ready: false, waiting_for_emoji: false, language: rf_i18n::active().code() });
    if target == 0 {
        fallback("no window in front", generation, target, cx);
        return;
    }
    let names = data::load(cx);
    let history = History::start(cx);
    let placement = cx.background_executor().spawn(async move { Layout::monitor(caret::find_anchor(target)) });
    let keyboard = cx.background_executor().spawn(async move { keyboard::layout(target) });
    cx.spawn(async move |cx| {
        let Some(layout) = placement.await else {
            cx.update(|cx| fallback("no place on the screen for it", generation, target, cx));
            return;
        };
        // History can open with an active IME, missing names or a slow drive.
        if view == View::Clipboard && !cx.update(|cx| open(layout, None, "its window did not open", generation, target, cx)) {
            return;
        }
        let index = names.await;
        let keyboard = keyboard.await;
        let missing = if index.is_none() {
            "the list of emojis could not be read"
        } else if keyboard.is_none() {
            "an input method is on, or the window in front changed"
        } else {
            "no emoji can be drawn, or its window did not open"
        };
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
            let grid = Grid::browse(layout, prefs.recent, &index)?;
            Some((index, grid, prefs.tone, keyboard?))
        }).await;
        cx.update(|cx| {
            if !current(generation, cx) { return; }
            if view == View::Emoji {
                open(layout, ready, missing, generation, target, cx);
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

fn open(layout: Layout, ready: Option<Ready>, why: &str, generation: u64, target: isize, cx: &mut App) -> bool {
    if !current(generation, cx) { return false; }
    if target != rf_win::window::foreground() {
        cancel(cx);
        return false;
    }
    if (ready.is_some() || cx.global::<Session>().origin == View::Clipboard)
        && show(layout, ready, generation, cx) {
        return true;
    }
    fallback(why, generation, target, cx);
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

/// Our panel cannot open: Windows' own is asked for. The log says why, because without Explorer Windows' panel may not show either.
fn fallback(why: &str, generation: u64, target: isize, cx: &mut App) {
    if !current(generation, cx) { return; }
    let s = cx.remove_global::<Session>();
    log::warn!("{}: our panel cannot open ({why}); asking Windows for its own", s.origin.shortcut());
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
                let button_down = panel::any_button_down();
                // Keep the panel open while dragging a text selection past the popup edge (issue 5981).
                let dragging = handle.update(cx, |v, _, cx| {
                    if !button_down && v.dragging() {
                        v.end_drag(cx);
                    }
                    v.dragging()
                }).unwrap_or(false);
                let s = cx.global::<Session>();
                let outside = !dragging && button_down && panel::cursor().is_some_and(|(x, y)| !layout.rect.contains(x, y));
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
    matches!(key, EmojiKey::Text { .. } | EmojiKey::Backspace
        | EmojiKey::Edit(EmojiEdit::Cut | EmojiEdit::Paste | EmojiEdit::WordBackspace | EmojiEdit::Delete | EmojiEdit::WordDelete))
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

/// Delay between consecutive queued pastes so the target app finishes reading the clipboard from the previous Ctrl+V
/// before we overwrite it with the next emoji (issue 5761).
const PASTE_SETTLE: Duration = Duration::from_millis(50);

struct PasteJob {
    generation: u64,
    layout: Layout,
    target: isize,
    owner: isize,
    choice: Choice,
    history: Option<History>,
}

struct PasteQueue(mpsc::UnboundedSender<PasteJob>);

impl Global for PasteQueue {}

/// Keep the panel open for clipboard picks when `clip_copy_only` is on (issue 9375),
/// and for text picks when `emoji_panel_stay_open` is on (issue 5761).
fn should_dismiss_after_choice(stay_open: bool, clip_copy_only: bool, choice: &Choice) -> bool {
    match choice {
        Choice::Clipboard(_) => !clip_copy_only,
        Choice::Text(..) => !stay_open,
    }
}

/// Serializes pastes on one ordered queue so rapid Enter presses or clicks while the panel stays open never overlap
/// `Own::expecting` or overwrite the clipboard before the target app processes the previous Ctrl+V (issue 5761).
fn paste_queue(cx: &mut App) -> mpsc::UnboundedSender<PasteJob> {
    if let Some(q) = cx.try_global::<PasteQueue>() {
        return q.0.clone();
    }
    let (tx, mut rx) = mpsc::unbounded::<PasteJob>();
    cx.set_global(PasteQueue(tx.clone()));
    cx.spawn(async move |cx| {
        let mut last_paste: Option<Instant> = None;
        let mut refused_generation: Option<u64> = None;
        while let Some(job) = rx.next().await {
            if refused_generation == Some(job.generation) {
                continue;
            }
            if let Some(prev) = last_paste
                && let Some(wait) = PASTE_SETTLE.checked_sub(prev.elapsed())
            {
                cx.background_executor().timer(wait).await;
                if refused_generation == Some(job.generation) {
                    continue;
                }
            }
            let copy_only = cx
                .update(|cx| cx.try_global::<Settings>().is_some_and(|s| s.clip_copy_only));
            if copy_only && let Choice::Clipboard(id) = job.choice {
                let task = cx.update(|cx| clip_panel::copy_entry(id, cx));
                if let Some(task) = task {
                    let _ = task.await;
                }
                continue;
            }
            let task = cx.update(|cx| match job.choice {
                Choice::Clipboard(id) => clip_panel::paste_entry(id, job.target, cx),
                Choice::Text(text, id) => {
                    let listener = clip_panel::listener(cx);
                    let (target, owner, history) = (job.target, job.owner, job.history);
                    Some(cx.background_executor().spawn(async move {
                        paste::paste_text_with(text, target, owner, listener.as_deref(), || {
                            if let Some(id) = id && let Some(history) = history { history.pick(id); }
                        })
                    }))
                }
            });
            let Some(task) = task else { continue };
            let result = task.await;
            last_paste = Some(Instant::now());
            if let Some(note) = clip_panel::note_for(result) {
                refused_generation = Some(job.generation);
                cx.update(|cx| show_paste_note(job.generation, job.layout, note, cx));
            }
        }
    }).detach();
    tx
}

fn show_paste_note(generation: u64, layout: Layout, note: &'static str, cx: &mut App) {
    if GENERATION.load(Ordering::Acquire) != generation { return; }
    // Reuse the same non-activating window. Retire the open session or closing animation first.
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
    let stay_open = cx.global::<Settings>().emoji_panel_stay_open;
    let clip_copy_only = cx.try_global::<Settings>().is_some_and(|s| s.clip_copy_only);
    if should_dismiss_after_choice(stay_open, clip_copy_only, &choice) {
        dismiss(generation, cx);
    }
    let history = matches!(choice, Choice::Text(..)).then(|| cx.global::<History>().clone());
    let _ = paste_queue(cx).unbounded_send(PasteJob { generation, layout, target, owner, choice, history });
}

pub(super) fn settings(generation: u64, cx: &mut App) {
    if current(generation, cx) && cx.global::<Session>().tab == Tab::Clipboard {
        let page = if clip_panel::status(cx) == clip_panel::Status::Unavailable { "dock/start" } else { "input/shortcuts" };
        cancel(cx);
        crate::dock::actions::run_rustyfiles(vec![format!("--settings={page}")]);
    }
}

#[cfg(test)]
mod tests {
    use super::{Choice, Press, Tab, View, press, request_windows, should_dismiss_after_choice, token};

    #[test]
    fn text_picks_stay_open_when_enabled_and_clipboard_stays_open() {
        let emoji = Choice::Text("😀".into(), Some(1));
        let symbol = Choice::Text("→".into(), None);
        let clip = Choice::Clipboard(42);
        assert!(should_dismiss_after_choice(false, false, &emoji));
        assert!(should_dismiss_after_choice(false, false, &symbol));
        assert!(should_dismiss_after_choice(false, false, &clip));
        assert!(!should_dismiss_after_choice(false, true, &clip));
        assert!(!should_dismiss_after_choice(true, false, &emoji));
        assert!(!should_dismiss_after_choice(true, false, &symbol));
        assert!(should_dismiss_after_choice(true, false, &clip));
        assert!(!should_dismiss_after_choice(true, true, &clip));
    }

    #[test]
    fn voice_typing_is_always_asked_of_windows() {
        // issue 8314: Win+H has no panel of ours, open or shut
        assert_eq!(press(None, View::Dictation, false), Press::Windows);
        assert_eq!(press(Some(Tab::Emoji), View::Dictation, false), Press::Windows);
        assert_eq!(press(Some(Tab::Clipboard), View::Dictation, false), Press::Windows);
    }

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
