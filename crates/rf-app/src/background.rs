//! Running in the background (tray icon after the last window closes) and notifications for
//! long operations — Files' "leave app running in the background" and its toasts.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::*;

use crate::status_center::{OpPhase, Ops};
use crate::t;

/// Set while "Quit" from the tray closes the windows (so closing them really exits).
static QUITTING: AtomicBool = AtomicBool::new(false);
static TRAY_ON: AtomicBool = AtomicBool::new(false);
/// True when this process holds the single-instance lock for the main app (not `--dock`, `--bar-preview`, `--snip`, or multi-instance tests)
/// and may promote itself from a `--pick` / `--quick-search` launch into the full main process.
static PROMOTABLE_PRIMARY: AtomicBool = AtomicBool::new(false);
/// True once main-process services (Explorer window catch, Win+E keylayer, state pipe, Dock, organizer, Ferry) have been started.
static MAIN_SERVICES_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Operations shorter than this never notify.
const NOTIFY_AFTER: Duration = Duration::from_secs(10);

/// The argument of the start at sign-in (`rf_win::dialogs::set_start_with_windows`): the app starts with no window. What runs in the
/// background starts as at any start (the Dock, DirectLook, the update check, the tray icon when the setting has it); the first window
/// comes when the user opens rustyfiles, at once, since the process is already there. A start like this while rustyfiles already runs
/// only greets it (`search_pipe::START_MSG`, which opens nothing).
pub const START_ARG: &str = "--background";

pub fn quitting() -> bool {
    QUITTING.load(Ordering::Relaxed)
}

fn labels() -> rf_win::tray::Labels {
    rf_win::tray::Labels {
        tooltip: "rustyfiles".into(),
        open: t!("rustyfiles'ı aç").into(),
        new_window: t!("Yeni pencere").into(),
        settings: t!("Ayarlar").into(),
        quit: t!("Çıkış").into(),
    }
}

/// Bu süreç DirectLook: rustyfiles'ın bildirim alanı simgesi gösterilmez (DirectLook'un kendisi var).
pub static DIRECTLOOK_PROCESS: AtomicBool = AtomicBool::new(false);

/// This process is the dock (`rustyfiles --dock`): a side process like DirectLook, so it owns no tray icon, no name index and no
/// hotkey, and does not start or stop the dock itself.
pub static DOCK_PROCESS: AtomicBool = AtomicBool::new(false);

/// This process is a one-shot window opened beside an already running instance it cannot hand over to, an elevated one (issue
/// 2591) or one that does not answer: it owns no tray icon, does not stay in the background when closed, and leaves machine-wide
/// services (Dock, DirectLook, Explorer catch, name index, handover/search pipes) to that instance.
pub static ONE_SHOT_PROCESS: AtomicBool = AtomicBool::new(false);

/// A process that only helps the main rustyfiles (DirectLook, the dock) and must leave the machine-wide things to it.
pub fn side_process() -> bool {
    DIRECTLOOK_PROCESS.load(Ordering::Relaxed) || DOCK_PROCESS.load(Ordering::Relaxed)
}

/// True when this process is a one-shot window opened beside an instance it cannot reach.
pub fn one_shot() -> bool {
    ONE_SHOT_PROCESS.load(Ordering::Relaxed)
}

/// Records whether this process owns the main single-instance lock and can activate main-process services.
pub fn allow_main_services_promotion(allow: bool) {
    PROMOTABLE_PRIMARY.store(allow, Ordering::Relaxed);
}

/// Claims the one-time activation of main-process services. Returns true on the first call when this process is eligible.
pub fn try_activate_main_services() -> bool {
    PROMOTABLE_PRIMARY.load(Ordering::Relaxed) && !MAIN_SERVICES_ACTIVE.swap(true, Ordering::AcqRel)
}

/// Pure decision: whether `sync_explorer_catch` may start/keep the Explorer window hook for this process.
/// A `--pick` launch starts without it, unless the process has been promoted into the primary main process.
pub(crate) fn explorer_catch_allowed(side: bool, is_pick: bool, main_active: bool) -> bool {
    !side && (!is_pick || main_active)
}

/// Tray residency matters only when the last window closes (#1955).
pub(crate) fn should_activate_main_services_at_start(is_pick: bool, quick_search: bool) -> bool {
    !is_pick && !quick_search
}

/// Settings changed: Explorer windows that other programs open are taken over while the setting is on (issue 37). Only the file
/// manager's own process watches (not the Dock's, DirectLook's or a transient Open / Save dialog process); once a `--pick` process
/// becomes the primary background/main instance, `MAIN_SERVICES_ACTIVE` lifts the skip so Explorer catch turns on too.
pub fn sync_explorer_catch(on: bool) {
    let is_pick = crate::args().nth(1).as_deref() == Some("--pick");
    if !explorer_catch_allowed(side_process() || one_shot(), is_pick, MAIN_SERVICES_ACTIVE.load(Ordering::Relaxed)) {
        return;
    }
    rf_win::explorer_catch::set(on, |c| {
        if let Ok(exe) = std::env::current_exe() {
            if let Err(e) = std::process::Command::new(exe).args(rf_win::explorer_catch::args_for(&c)).spawn() {
                log::warn!("explorer catch: {e}");
            }
        }
    });
}

/// Pure decision: whether the main app should show its notification-area (tray) icon (issue 2504).
/// Side processes (DirectLook, the dock) never own the main app's tray icon; otherwise it is shown
/// while background mode is on unless the user chose to hide the tray icon.
pub(crate) fn tray_icon_visible(run_in_background: bool, hide_tray_icon: bool, side: bool) -> bool {
    !side && run_in_background && !hide_tray_icon
}

/// Settings changed: the tray icon is there while background mode is on and "Hide system tray icon" is off (issue 2504).
pub fn sync_tray(run_in_background: bool, hide_tray_icon: bool) {
    if side_process() || one_shot() {
        return;
    }
    let on = tray_icon_visible(run_in_background, hide_tray_icon, false);
    if TRAY_ON.swap(on, Ordering::Relaxed) == on {
        return;
    }
    if on {
        rf_win::tray::show(labels());
    } else {
        rf_win::tray::hide();
    }
    // One icon in the notification area: while ours is there DirectLook leaves its own out. That ours IS there it sees from this
    // sign, not from the setting alone: with background mode on and rustyfiles quit (or never started) there was no icon at all,
    // DirectLook's settings and its Quit out of reach. The sign goes with this process however it ends.
    thread_local! {
        static HERE: std::cell::RefCell<Option<rf_win::single_instance::Presence>> = const { std::cell::RefCell::new(None) };
    }
    HERE.with(|h| *h.borrow_mut() = on.then(|| rf_win::single_instance::announce(&tray_sign())).flatten());
    if on {
        // (a DirectLook that runs already shows its own: it looks again. Taking ours away needs no word, it waits on the sign.)
        std::thread::spawn(|| {
            let _ = rf_win::single_instance::send_to(&crate::look::ipc::app_name(), &crate::look::ipc::Msg::Reload.encode());
        });
    }
}

/// The name of the sign "rustyfiles has its icon in the notification area" (see [`sync_tray`]).
pub fn tray_sign() -> String {
    format!("{}-tray", rf_win::single_instance::instance_name())
}

/// Routes tray clicks to the app (call once at startup).
pub fn init(cx: &mut App) {
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<rf_win::tray::TrayEvent>();
    rf_win::tray::set_handler(move |e| {
        let _ = tx.unbounded_send(e);
    });
    cx.spawn(async move |cx| {
        use futures::StreamExt;
        while let Some(e) = rx.next().await {
            cx.update(|cx| on_tray(e, cx));
        }
    })
    .detach();
}

fn on_tray(e: rf_win::tray::TrayEvent, cx: &mut App) {
    use rf_win::tray::TrayEvent;
    match e {
        TrayEvent::Open => {
            // bring an open main window forward (not whichever window comes first: that can be a pop-up), or open one (restoring
            // the last session)
            // (restored too if it was minimised, as a second start brings it)
            if !crate::workspace::bring_forward_open_window(cx) {
                match crate::workspace::main_windows(cx).into_iter().next() {
                    Some(w) => {
                        let _ = w.update(cx, |_, window, _| window.activate_window());
                    }
                    None if crate::restart_windows::reopen_session(cx) > 0 => {}
                    None => crate::open_main_window(None, None, None, cx),
                }
            }
        }
        TrayEvent::NewWindow => {
            let start = crate::workspace::untargeted_launch_tab(cx.global::<crate::settings::Settings>());
            crate::open_main_window(Some(start), None, None, cx);
        }
        TrayEvent::Settings => {
            crate::workspace::show_settings(cx);
        }
        TrayEvent::Quit => quit_all(cx),
    }
}

/// "Çıkış" (the tray icon's, the toolbar's "..." menu's and the dock's, issue 410): the sessions are saved and every window closes, so
/// the process ends whatever keeps it running otherwise (background mode). The Dock and DirectLook, processes of their own, are told
/// to end too (the reporter on 1.0.3: "clicking Exit only closes the file explorer window. The Dock and other background processes
/// continue running"); the next start of rustyfiles brings the Dock back, its switch is left as it is. NOT the Dock while there is no
/// Explorer: it is the taskbar then, and quitting the file manager must not take the taskbar away.
pub fn quit_all(cx: &mut App) {
    #[cfg(windows)]
    if crate::hyperdrive::mount::defer(crate::hyperdrive::mount::End::Quit, cx) { return; }
    QUITTING.store(true, Ordering::Relaxed);
    crate::dock::control::stop_now();
    // (sent here and now, not from a thread of its own: this process is about to end). Not when DirectLook has work of its own, the
    // Space key in Explorer and on the desktop (issue 681: after an Exit, Space in Explorer no longer worked until the next sign-in).
    if !crate::look::config::LookSettings::load().stays_alone() {
        rf_win::single_instance::send_to(&crate::look::ipc::app_name(), &crate::look::ipc::Msg::Quit.encode());
    }
    // Hide first: `remove_window` below bypasses `on_window_should_close`, and the loop's last
    // `on_window_closed` runs `save_and_quit`'s indexer wait with the windows still up (issue 3699).
    crate::workspace::hide_all_windows(cx);
    crate::workspace::save_all_sessions(cx);
    let windows = cx.windows();
    if !crate::workspace::any_main_window(cx) {
        crate::quit_when_idle(cx);
    }
    for w in windows {
        let _ = w.update(cx, |_, window, _| window.remove_window());
    }
}

/// An operation ended: notify when it was long and rustyfiles is not in front, and give a sound when it was long, if so set.
pub fn op_finished(ops: &Entity<Ops>, id: u64, cx: &mut App) {
    let (notify, sound) = {
        let s = cx.global::<crate::settings::Settings>();
        (s.notify_long_ops, s.sound_long_ops)
    };
    if !notify && !sound {
        return;
    }
    let Some((title, phase, took)) = ops.read(cx).summary(id) else { return };
    let skipped = ops.read(cx).all_skipped(id);
    if took < NOTIFY_AFTER {
        return;
    }
    let toast = notify && !rf_win::window::app_in_front();
    // a chime as the copy ends, in front or not (discussion 929: "like in TeraCopy"); Windows' own sounds, as the user set them. Not
    // with the notification, which sounds itself.
    if sound && !toast {
        match phase {
            // (everything was skipped: nothing arrived that a chime could announce, issue 8970)
            OpPhase::Done if skipped.is_some() => {}
            OpPhase::Done => rf_win::sound::notify(),
            OpPhase::Failed(_) => rf_win::sound::error(),
            OpPhase::Cancelled | OpPhase::Running => {}
        }
    }
    if !toast {
        return;
    }
    let (head, body) = match phase {
        // the time counts the wait for the answer too, so a skipped file's question alone can make it long (issue 8970)
        OpPhase::Done => (skipped.as_deref().unwrap_or(t!("İşlem tamamlandı")), title),
        OpPhase::Failed(e) => (t!("İşlem başarısız oldu"), format!("{title}\n{e}")),
        OpPhase::Cancelled | OpPhase::Running => return,
    };
    rf_win::tray::notify(head, &body);
}

#[cfg(test)]
mod tests {
    use super::{explorer_catch_allowed, should_activate_main_services_at_start, tray_icon_visible};

    #[test]
    fn tray_icon_visibility_respects_background_hide_setting_and_side_process() {
        assert!(tray_icon_visible(true, false, false));
        assert!(!tray_icon_visible(true, true, false));
        assert!(!tray_icon_visible(false, false, false));
        assert!(!tray_icon_visible(false, true, false));
        assert!(!tray_icon_visible(true, false, true));
        assert!(!tray_icon_visible(true, true, true));
    }

    #[test]
    fn explorer_catch_skips_side_and_unpromoted_pick_but_runs_when_promoted() {
        assert!(explorer_catch_allowed(false, false, false));
        assert!(explorer_catch_allowed(false, false, true));
        assert!(!explorer_catch_allowed(false, true, false));
        assert!(explorer_catch_allowed(false, true, true));
        assert!(!explorer_catch_allowed(true, false, true));
        assert!(!explorer_catch_allowed(true, true, true));
    }

    #[test]
    fn pick_and_quick_search_defer_services_even_when_the_tray_is_enabled() {
        assert!(should_activate_main_services_at_start(false, false));
        assert!(!should_activate_main_services_at_start(true, false));
        assert!(!should_activate_main_services_at_start(false, true));
    }
}
