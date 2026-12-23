//! The USB stop hotkey (#3065, off by default): one global shortcut whose press toggles the first removable USB drive —
//! force-stops it (the drive leaves the active list and stays greyed in the sidebar), or, while a stopped drive is held,
//! reconnects that drive instead. The press works whichever app is in front (`rf_win::hotkey`'s second hotkey), and the
//! wiring mirrors the quick search's (`quick_search.rs`): a channel from the hotkey thread to GPUI, `sync` on settings
//! apply, `problem` for the Settings hint.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::*;

use crate::settings::Settings;
use crate::t;

/// The shortcut editor records into the USB stop hotkey under this name (keymap_editor).
pub const CAPTURE_ACTION: &str = "@usb-stop";

/// The shortcut held now (None: none) and whether registering it failed.
static HELD: Mutex<Option<(Option<String>, Option<rf_win::hotkey::HotkeyError>)>> = Mutex::new(None);

/// A stop or a reconnect started by this hotkey is still running: a second press meanwhile does nothing (the drives are
/// read in the background first, so the gap before `busy` is set needs a guard of its own).
static WORKING: AtomicBool = AtomicBool::new(false);

/// Settings applied: holds the configured hotkey (or none). Registering waits for the hotkey
/// thread, a few microseconds.
pub fn sync(s: &Settings) {
    if !crate::quick_search::hotkey_owner() {
        return;
    }
    let want = s.usb_stop_hotkey.then(|| s.usb_stop_hotkey_keys.clone()).filter(|k| !k.trim().is_empty());
    let mut held = HELD.lock().unwrap();
    // (a shortcut another app held is tried again: that app may have let it go)
    if held.as_ref().is_some_and(|(k, e)| *k == want && e.is_none()) {
        return;
    }
    let r = rf_win::hotkey::set_second(want.as_deref());
    if let Err(e) = &r {
        log::warn!("usb stop hotkey {want:?}: {e:?}");
    }
    *held = Some((want, r.err()));
}

/// Lets the next `sync` register again (after the shortcut editor let go of the keys).
pub fn resync(cx: &App) {
    *HELD.lock().unwrap() = None;
    sync(cx.global::<Settings>());
}

/// The shortcut editor is recording a new hotkey: the old one must not swallow the keys.
pub fn release_for_capture() {
    if !crate::quick_search::hotkey_owner() {
        return;
    }
    let _ = rf_win::hotkey::set_second(None);
    *HELD.lock().unwrap() = Some((None, None));
}

/// Why the configured hotkey does not work, if it doesn't.
pub fn problem() -> Option<rf_win::hotkey::HotkeyError> {
    HELD.lock().unwrap().as_ref().and_then(|(_, e)| e.clone())
}

/// Routes hotkey presses to the app (call once at startup).
pub fn init(cx: &mut App) {
    if !crate::quick_search::hotkey_owner() {
        return;
    }
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
    rf_win::hotkey::set_second_handler(move || {
        let _ = tx.unbounded_send(());
    });
    cx.spawn(async move |cx| {
        use futures::StreamExt;
        while rx.next().await.is_some() {
            log::info!("usb stop hotkey: the hotkey was pressed");
            cx.update(toggle);
        }
    })
    .detach();
}

/// What one press does to a drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// Bring the stopped drive of this letter back.
    Resume(char),
    /// Force-stop the removable drive of this letter.
    Stop(char),
}

/// The press's target: a stopped drive is reconnected first (bringing back beats stopping another), else the first
/// removable drive is stopped, else — with the demo hook on (`RUSTYFILES_EJECT_FAKE=1`, the switch
/// [`crate::admin_helper::eject_fake`]) — the made-up `Z:` drive is stopped, since the real drive read never lists it.
pub fn toggle_target(stopped: &[char], removable: &[char], fake: bool) -> Option<Target> {
    if let Some(&letter) = stopped.first() {
        return Some(Target::Resume(letter.to_ascii_uppercase()));
    }
    if let Some(&letter) = removable.first() {
        return Some(Target::Stop(letter.to_ascii_uppercase()));
    }
    if fake {
        return Some(Target::Stop('Z'));
    }
    None
}

/// One press: read the removable drives off the interface's thread (the read blocks briefly), then act on the answer.
pub fn toggle(cx: &mut App) {
    if WORKING.swap(true, Ordering::Relaxed) {
        return;
    }
    // (a drive being reconnected from the sidebar, or stopped from here, already has the floor)
    if crate::stopped_drives::busy(cx).is_some() {
        WORKING.store(false, Ordering::Relaxed);
        return;
    }
    let work = cx.background_spawn(async move { rf_win::volume::removable_drives() });
    cx.spawn(async move |cx| {
        let removable = work.await;
        cx.update(|cx| act(cx, removable));
    })
    .detach();
}

fn act(cx: &mut App, removable: Vec<(char, String)>) {
    // (a reconnect from the sidebar may have started while the drives were read: that press loses)
    if crate::stopped_drives::busy(cx).is_some() {
        WORKING.store(false, Ordering::Relaxed);
        return;
    }
    let stopped = crate::stopped_drives::list(cx);
    let stopped_letters: Vec<char> = stopped.iter().map(|d| d.letter).collect();
    let removable_letters: Vec<char> = removable.iter().map(|(letter, _)| *letter).collect();
    let Some(target) = toggle_target(&stopped_letters, &removable_letters, crate::admin_helper::eject_fake()) else {
        log::info!("usb stop hotkey: no removable drive to stop and no stopped drive to reconnect");
        WORKING.store(false, Ordering::Relaxed);
        return;
    };
    match target {
        Target::Resume(letter) => {
            let Some(drive) = stopped.iter().find(|d| d.letter.eq_ignore_ascii_case(&letter)) else {
                WORKING.store(false, Ordering::Relaxed);
                return;
            };
            let device_id = drive.device_id.clone();
            crate::stopped_drives::set_busy(Some(letter), cx);
            let work = cx.background_spawn(async move { crate::admin_helper::usb_resume(&device_id) });
            cx.spawn(async move |cx| {
                let done = work.await;
                cx.update(|cx| {
                    WORKING.store(false, Ordering::Relaxed);
                    crate::stopped_drives::set_busy(None, cx);
                    match done {
                        Ok(()) => {
                            log::info!("usb stop hotkey: {letter}: reconnected the USB device");
                            crate::stopped_drives::remove(letter, cx);
                            crate::workspace::refresh_places_everywhere(cx);
                        }
                        Err(e) => {
                            log::warn!("usb stop hotkey: {letter}: reconnect failed: {e}");
                            if !e.is_empty() {
                                notice(t!("Bağlantı kesildi"), e, cx);
                            }
                        }
                    }
                });
            })
            .detach();
        }
        Target::Stop(letter) => {
            // (the label the drive has now, for its greyed row once it leaves the active list; the same fallbacks the
            // sidebar's force-stop uses: the demo drive is "DENEME", any other unnamed drive a plain "USB Drive")
            let label = removable
                .iter()
                .find(|(l, _)| l.eq_ignore_ascii_case(&letter))
                .map(|(_, label)| label.trim().to_string())
                .filter(|l| !l.is_empty())
                .unwrap_or_else(|| {
                    if crate::admin_helper::eject_fake() {
                        "DENEME".to_string()
                    } else {
                        crate::i18n::t("USB Sürücü").to_string()
                    }
                });
            crate::stopped_drives::set_busy(Some(letter), cx);
            let work = cx.background_spawn(async move { crate::admin_helper::usb_stop(letter) });
            cx.spawn(async move |cx| {
                let done = work.await;
                cx.update(|cx| {
                    WORKING.store(false, Ordering::Relaxed);
                    crate::stopped_drives::set_busy(None, cx);
                    match done {
                        Ok(device_id) => {
                            log::info!("usb stop hotkey: {letter}: force-stopped USB device ({device_id})");
                            crate::stopped_drives::add(crate::stopped_drives::StoppedDrive { letter, label, device_id }, cx);
                            crate::workspace::refresh_places_everywhere(cx);
                        }
                        Err(e) => {
                            log::warn!("usb stop hotkey: {letter}: force stop failed: {e}");
                            if !e.is_empty() {
                                notice(t!("Güvenle çıkar"), e, cx);
                            }
                        }
                    }
                });
            })
            .detach();
        }
    }
}

/// Shows the answer in the first open main window, as the sidebar's eject does; with no window open (the app running in
/// the background) there is nothing to draw it in, so the log keeps it.
fn notice(title: &'static str, message: String, cx: &mut App) {
    if let Some((handle, _)) = crate::workspace::open_workspaces(cx).into_iter().next() {
        let _ = handle.update(cx, |_, window, cx| crate::prompt::notice(title, message, window, cx));
    } else {
        log::warn!("usb stop hotkey: no window to show the notice in: {message}");
    }
}

#[cfg(test)]
mod tests {
    // (not `super::*`: gpui's own `test` attribute would come with it)
    use super::{Target, toggle_target};

    #[test]
    fn a_stopped_drive_is_reconnected_before_another_is_stopped() {
        assert_eq!(toggle_target(&['E', 'F'], &['G'], false), Some(Target::Resume('E')));
        // (even with the demo drive around: bringing a drive back beats stopping one)
        assert_eq!(toggle_target(&['E'], &[], true), Some(Target::Resume('E')));
        assert_eq!(toggle_target(&['e'], &['g'], false), Some(Target::Resume('E')));
    }

    #[test]
    fn the_first_removable_drive_is_stopped() {
        assert_eq!(toggle_target(&[], &['G', 'H'], false), Some(Target::Stop('G')));
        // (a real removable drive wins over the made-up one)
        assert_eq!(toggle_target(&[], &['G'], true), Some(Target::Stop('G')));
    }

    #[test]
    fn the_demo_drive_is_the_fallback() {
        assert_eq!(toggle_target(&[], &[], true), Some(Target::Stop('Z')));
    }

    #[test]
    fn nothing_to_stop_or_resume() {
        assert_eq!(toggle_target(&[], &[], false), None);
    }
}
