//! A right click in the room between the islands, or between the Dock and the edge it stands at, opens the Dock's menu (setting "Adalar arasındaki boşlukta Dock menüsü",
//! `dock_gap_menu`, off by default).
//!
//! The windows and the rectangles are `rf_win::dock::gaps`; here they are kept up to date and their right clicks are carried out:
//! the menu of the empty glass, the one a right click on the backdrop strip opens (`host::open_backdrop_menu`). The dock's changes
//! call [`refresh`]. While the setting is on the mouse buttons are looked at a few times a second, so that a file dragged over a gap
//! still lands on what is behind it (`gaps::follow_buttons`). Nothing runs while the setting is off: no window and no task.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::StreamExt;
use gpui::*;

use super::host::{self, MonId};

/// False from [`stop`] on: an update still waiting in the message loop must not make the windows again.
static ON: AtomicBool = AtomicBool::new(false);

/// How often the mouse buttons are looked at (only while the setting is on): a drag is under way for longer than this before it
/// can end in a gap.
const BUTTONS_EVERY: Duration = Duration::from_millis(50);

/// The tasks that hear the right clicks and look at the buttons live as long as this.
struct Watch {
    _clicks: Task<()>,
    _buttons: Task<()>,
}

impl Global for Watch {}

/// Whether the gaps are to run (the setting) and whether they do. Pure.
fn step(want: bool, running: bool) -> Option<bool> {
    (want != running).then_some(want)
}

/// The setting was read (at the start, and whenever the settings file is read again): the gaps start or stop with it.
pub(super) fn on_settings(cx: &mut App) {
    let want = cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_gap_menu);
    match step(want, cx.has_global::<Watch>()) {
        Some(true) => start(cx),
        Some(false) => stop(cx),
        None => {}
    }
}

fn start(cx: &mut App) {
    let (tx, mut clicks) = futures::channel::mpsc::unbounded::<(u32, i32, i32)>();
    // (called from a window procedure: it only passes the news on)
    rf_win::dock::gaps::on_right_click(move |mon, x, y| {
        let _ = tx.unbounded_send((mon, x, y));
    });
    let heard = cx.spawn(async move |cx| {
        while let Some((mon, x, y)) = clicks.next().await {
            cx.update(|cx| host::open_backdrop_menu(MonId(mon), x, y, cx));
        }
    });
    let buttons = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(BUTTONS_EVERY).await;
            rf_win::dock::gaps::follow_buttons();
        }
    });
    ON.store(true, Ordering::Relaxed);
    cx.set_global(Watch { _clicks: heard, _buttons: buttons });
    refresh(cx);
}

/// Makes the gap windows what the docks want now. Safe before the start and after [`stop`], and cheap while the setting is off.
pub(super) fn refresh(cx: &mut App) {
    if !cx.has_global::<Watch>() {
        return;
    }
    let want = host::gaps(cx);
    // (window work from the message loop, not from inside this update)
    host::on_message_loop(cx, move || {
        if ON.load(Ordering::Relaxed) {
            rf_win::dock::gaps::sync(&want);
        }
    });
}

pub(super) fn stop(cx: &mut App) {
    ON.store(false, Ordering::Relaxed);
    if !cx.has_global::<Watch>() {
        return;
    }
    drop(cx.remove_global::<Watch>());
    rf_win::dock::gaps::clear_right_click();
    rf_win::dock::gaps::clear();
}

#[cfg(test)]
mod tests {
    use super::step;

    #[test]
    fn the_gaps_start_and_stop_with_the_setting_and_are_left_alone_otherwise() {
        assert_eq!(step(true, false), Some(true));
        assert_eq!(step(false, true), Some(false));
        assert_eq!(step(true, true), None);
        assert_eq!(step(false, false), None);
    }
}
