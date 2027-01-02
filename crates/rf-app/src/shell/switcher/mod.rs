//! Our own window switcher (shell plan increment G1), the app's side: a centred glass panel with one card per window, a live picture
//! through DWM on each card, opened by a command or by a function the shell host calls. The model, the rules, the chord, the layout
//! and the activation sequence are `rf_win::switcher` (pure where they can be, tested there); this module makes the window.
//!
//! HOW IT IS OPENED IN THIS TRACK. Only `rustyfiles --switcher-preview` (see [`open_preview`]): the switcher is shown once, as if
//! the chord had been pressed, and stays until a window is chosen (Enter, a click), Escape, Alt+F4, or the window loses the
//! foreground (a click outside it, or a foreground that stays somebody else's, also put it away: `rf_win::switcher::watch`).
//! Tab / Shift+Tab step, the arrows move over the grid. NO global hotkey and NO keyboard hook is registered by anything
//! that runs here. The shell host, later, calls [`open`] when its chord fires and feeds the chord's effects to [`apply_effect`]
//! (the chord and the hook are `rf_win::switcher::{chord, hook}`).
//!
//! WHAT EXISTS WHEN. Nothing while the switcher is closed: no window, no thumbnails, no timer (one idle thread stays: `sta::call_desktops`). [`open`] makes
//! the window (a transparent pop-up, created when needed, not kept hidden: creating it is the cost, measured live and logged at
//! info level as "switcher: opened in ..."), lists the windows once, and registers one DWM picture per live card; [`close`] removes
//! all of it. Only a few dozen small icon bitmaps are kept in memory between two openings (`view::forget_icons` lets go of them).
//!
//! WHERE IT OPENS. On the monitor under the pointer (with `dock_switcher_this_monitor` on, it lists only that monitor's windows),
//! centred in its work area, sized by `rf_win::switcher::layout` for the number of
//! windows (up to about 12 at full size, more scale the cards down). It takes the foreground (the click or the chord that opened
//! it was ours), so choosing a window can bring that window forward by the ordinary rules; Escape and losing the foreground give
//! the window that was in front before its place back.

pub mod keys;
mod plate;
mod view;

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::*;
use rf_win::dock::panel as geo;
use rf_win::switcher::activate::{self, Outcome, Win32Ops};
use rf_win::switcher::chord::{Effect, Scope};
use rf_win::switcher::layout;
use rf_win::switcher::session::Session;
use rf_win::switcher::{ComRoute, Options};

pub use view::{SwitcherView, forget_icons};

/// The command-line argument that shows the switcher once.
pub const ARG: &str = "--switcher-preview";

/// What the switcher is asked to open with.
#[derive(Clone)]
pub struct OpenRequest {
    pub scope: Scope,
    /// Shift+Tab opened it: start on the oldest window instead of the previous one.
    pub backwards: bool,
    /// The keys come from the host's keyboard hook ([`apply_effect`]), so the switcher's window is not expected to be the one in
    /// front: only a click outside puts it away on its own (the host ends it on Alt's release, Escape and so on). False for a
    /// switcher opened by a command, which also goes when the foreground stays somebody else's.
    pub hooked: bool,
    /// Called once, after the switcher has closed for ANY reason (a card chosen, Escape, a click, the foreground lost), so that a
    /// host can tell its chord (`Chord::closed_elsewhere`): otherwise its chord would stay open and go on swallowing Tab, the
    /// arrows, Enter and Escape for a switcher that is gone.
    pub on_closed: Option<Rc<dyn Fn(Closing, &mut App)>>,
}

impl Default for OpenRequest {
    fn default() -> Self {
        OpenRequest { scope: Scope::AllWindows, backwards: false, hooked: false, on_closed: None }
    }
}

/// Why the switcher closes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closing {
    /// A window was chosen: it is brought to the front.
    Chosen(isize),
    /// Escape, Alt+F4: the window that was in front gets its place back.
    Cancelled,
    /// Another window took the foreground: the foreground is left alone.
    LostForeground,
}

struct Active {
    handle: WindowHandle<SwitcherView>,
    on_closed: Option<Rc<dyn Fn(Closing, &mut App)>>,
}
impl Global for Active {}

/// Whether the switcher is open.
pub fn is_open(cx: &App) -> bool {
    cx.has_global::<Active>()
}

/// `--switcher-preview`: the switcher once, as if the chord had been pressed. False when no window could be made (the caller then
/// ends the process: a preview without a window would stay in memory with nothing to see and nothing to click).
pub fn open_preview(cx: &mut App) -> bool {
    open(OpenRequest::default(), cx)
}

/// Win+Tab with no Explorer (issue 4366): the first press opens the switcher to stay and every later press while it is open
/// steps the selection forward. The keyboard layer takes each Win+Tab press before the switcher window can see the Tab key
/// so a later press that only asked to open again left the selection where it was.
pub fn open_task_view(cx: &mut App) -> bool {
    if is_open(cx) {
        apply_effect(Effect::Step { backwards: false }, cx);
        return true;
    }
    open(OpenRequest::default(), cx)
}

/// Opens the switcher (does nothing when it is open). The windows are listed now, the panel is made on the monitor under the
/// pointer and shown, and the pictures are registered once it is on the screen. False when it could not be opened (no monitor
/// under the pointer, the window could not be made); true when it is open, already or now.
pub fn open(req: OpenRequest, cx: &mut App) -> bool {
    if is_open(cx) {
        return true;
    }
    // Hand off any active internal desktop file drag to Windows OLE drag while the desktop window
    // still holds foreground and mouse capture, so switching windows via Alt+Tab keeps the drag alive.
    super::cover::handoff_drag(cx);
    let started = Instant::now();
    let Some(mon) = rf_win::switcher::monitor_at_cursor() else {
        log::warn!("switcher: no monitor under the pointer");
        return false;
    };
    let mut listing = rf_win::switcher::list(ComRoute::OwnThread, Options::default());
    // (only the windows of the monitor the switcher opens on; Alt+` keeps all of the front app's windows)
    if req.scope == Scope::AllWindows && cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_switcher_this_monitor) {
        listing.keep_monitor(mon.handle, rf_win::dock::monitors::monitor_of_window);
    }
    let listed_at = started.elapsed();
    let previous = rf_win::dock::foreground_root();
    let mut session = Session::open_from(listing.items, req.scope, req.backwards, listing.front_listed);
    let plan = layout::plan(session.items().len(), mon.work, mon.scale());
    session.fit(&plan);
    let dark = rf_win::accent::system_is_dark();

    let display = DisplayId::new(mon.handle as u64);
    let (w, h) = plan.window_logical();
    let bounds = Bounds::centered(Some(display), size(px(w), px(h)), cx);
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        display_id: Some(display),
        titlebar: None,
        focus: false,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        // (opened by the hook it is never the active window, and GPUI would draw it at 30 frames a second: the selection slides)
        inactive_frame_interval: None,
        ..Default::default()
    };
    let hooked = req.hooked;
    // (read before the switcher's own window is there)
    let take_front = !hooked || rf_win::switcher::pointer_is_held();
    let only_monitor = (req.scope == Scope::AllWindows && cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_switcher_this_monitor)).then_some(mon.handle);
    let opened = cx.open_window_sync(opts, move |window, cx| {
        cx.new(|cx| {
            let mut view = SwitcherView::new(session, plan, mon.work, previous, dark, hooked, window, cx);
            view.only_monitor = only_monitor;
            view
        })
    });
    let handle = match opened {
        Ok(h) => h,
        Err(e) => {
            log::error!("switcher: cannot make the window: {e:#}");
            return false;
        }
    };
    let created_at = started.elapsed();
    let Ok(hwnd) = handle.update(cx, |v, _, _| v.hwnd()) else { return false };
    if hooked {
        // a hooked switcher stands over a full-screen program: a click on a card must still choose, never activate
        // the switcher and take the foreground at the press (choosing activates the target itself)
        rf_win::window::answer_no_activate(hwnd);
    }
    cx.set_global(Active { handle, on_closed: req.on_closed });
    let counts = listing.counts;
    let took = listing.took;
    // (showing, ordering and focusing a window send it messages: from a task, with nothing borrowed, like the dock's panels)
    cx.spawn(async move |cx| {
        rf_win::window::set_dark_mode(hwnd, dark);
        rf_win::switcher::mark_shell_window(hwnd);
        // (it stands there cloaked until its glass and its pictures are drawn: `SwitcherView::reveal_when_drawn`)
        rf_win::glass::set_opening(hwnd, true);
        rf_win::window::set_cloaked(hwnd, true);
        geo::show_at(hwnd, plan.window);
        // Again: on a monitor whose scale is not the one the window was made at, the first move changes the window's DPI, and the
        // size Windows suggests for the new DPI (which GPUI takes) is the old one scaled, so the cards were cut off (issue 282:
        // 125 % and 100 % monitors). The second time the DPI is the monitor's and the size stays as planned.
        geo::show_at(hwnd, plan.window);
        // A switcher the keyboard hook opened leaves the window in front where it is, so a full-screen program is not disturbed. A game
        // that holds the pointer is the exception: it has to go to the back to let go of it, as with Windows' own Alt+Tab.
        if take_front {
            // (the quiet kind: no tap of the Alt key into the program that is in front)
            rf_win::window::bring_to_front_quietly(hwnd);
        }
        let shown_at = started.elapsed();
        let (cards, live) = cx.update(|cx| handle.update(cx, |v, window, cx| {
            v.on_shown(window, cx);
            v.counts()
        })
        .unwrap_or((0, 0)));
        log::info!(
            "switcher: opened in {:?}: listing {:?} (facts {:?}, desktops {:?}, items {:?}; {} windows seen, {} listed, {} minimized, {} suspended, {} on other desktops), window made at {:?}, shown at {:?}, pictures and glass done at {:?}; {cards} cards, {live} live pictures",
            started.elapsed(),
            listed_at,
            took.facts,
            took.desktops,
            took.items,
            counts.windows_seen,
            counts.listed,
            counts.minimized,
            counts.suspended,
            counts.on_other_desktop,
            created_at,
            shown_at,
            started.elapsed(),
        );
    })
    .detach();
    true
}

/// An effect of the chord, from the shell host's keyboard feed (the keys never reach the switcher's window then: the hook swallowed
/// them). Does nothing when the switcher is closed.
pub fn apply_effect(effect: Effect, cx: &mut App) {
    let Some(active) = cx.try_global::<Active>().map(|a| a.handle) else { return };
    let _ = active.update(cx, |v, _, cx| v.apply(effect, cx));
}

/// How long the switcher waits for the chosen window to come forward. The ordinary waits of `activate` end within about half a second.
const ACTIVATE_LIMIT: Duration = Duration::from_millis(1500);

/// What `answer` brings before `limit` is over, or nothing.
async fn within<T>(answer: impl Future<Output = T>, limit: impl Future<Output = ()>) -> Option<T> {
    match futures::future::select(std::pin::pin!(answer), std::pin::pin!(limit)).await {
        futures::future::Either::Left((t, _)) => Some(t),
        futures::future::Either::Right(_) => None,
    }
}

/// Closes the switcher: a chosen window is brought to the front (while the switcher still holds the foreground), the pictures are
/// unregistered, the glass is let go and the window removed; then the request's `on_closed` is called. Does nothing when it is
/// closed.
pub fn close(how: Closing, cx: &mut App) {
    let Some((active, on_closed)) = cx.try_global::<Active>().map(|a| (a.handle, a.on_closed.clone())) else { return };
    // from here on the switcher counts as closed: a second close, a key or a click does nothing
    cx.remove_global::<Active>();
    cx.spawn(async move |cx| {
        // The activation can wait for a minimised window to restore and for a cloaked window to show itself. That wait
        // runs off the interface thread. The switcher window is removed only after it ends so the switcher still holds
        // the foreground while the chosen window is brought forward.
        // (never without an end: from here on nothing else can close the switcher's window, and a chosen program that hung kept it on
        // the screen until the Dock was ended, issue 5515. On a thread of its own, as such a call may stay for as long as the program)
        let outcome = match how {
            Closing::Chosen(hwnd) => {
                let (tx, rx) = futures::channel::oneshot::channel();
                std::thread::spawn(move || {
                    let _ = tx.send(activate::activate(&mut Win32Ops, hwnd));
                });
                let limit = cx.background_executor().timer(ACTIVATE_LIMIT);
                let came = within(rx, limit).await;
                if came.is_none() {
                    log::warn!("switcher: the chosen window's program does not answer; the switcher goes without waiting for it");
                }
                came.and_then(Result::ok)
            }
            _ => None,
        };
        let gone = cx.update(|cx| {
            active
                .update(cx, |v, window, cx| {
                    if crate::fluent_menu::is_open_for(window.window_handle().window_id(), cx) {
                        crate::fluent_menu::close(window, cx);
                    }
                    let ids = (v.hwnd(), v.previous());
                    v.teardown(cx);
                    window.remove_window();
                    ids
                })
                .ok()
        });
        if let (Some((hwnd, previous)), Closing::Cancelled) = (gone, how) {
            // Escape: the window that was in front is in front again (a click elsewhere or another program's window is left alone)
            let fg = rf_win::dock::foreground_root();
            if let Some(target) = geo::restore_to(previous, fg, hwnd, geo::exists(previous)) {
                geo::give_back(target);
            }
        }
        match outcome {
            Some(Outcome::Done) | None => {}
            Some(Outcome::Gone) => log::debug!("switcher: the chosen window is gone"),
            Some(Outcome::Flashed) => log::info!("switcher: the chosen window would not come forward; its button flashes"),
        }
        if let Some(f) = on_closed {
            cx.update(|cx| f(how, cx));
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    /// Issue 5515: a chosen program that never answers does not keep the switcher on the screen.
    #[test]
    fn the_switcher_does_not_wait_for_ever_for_the_chosen_window() {
        use super::within;
        use futures::executor::block_on;
        use std::future::{pending, ready};
        assert_eq!(block_on(within(pending::<u8>(), ready(()))), None);
        assert_eq!(block_on(within(ready(7u8), pending())), Some(7));
    }
}
