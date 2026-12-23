//! Shortcut editor (Settings → Keyboard shortcuts): click a command, press the new keys.
//!
//! Capturing uses a keystroke interceptor, so the pressed keys never reach their current action
//! (pressing Ctrl+N while recording does not open a window). Escape cancels. The new binding is
//! stored in `settings.toml` → `[keybindings]`, and every shortcut is bound anew at once (`actions::rebind`): the new keys
//! replace the command's built-in ones, and after a reset the built-in ones are back and the custom ones gone, with no restart.

use gpui::*;

/// The command (short action name, e.g. "NewFolder") waiting for keys and when recording started (a forgotten capture expires).
#[derive(Default)]
pub struct KeyCapture(pub Option<(String, std::time::Instant)>);
impl Global for KeyCapture {}

const MODIFIER_KEYS: [&str; 6] = ["control", "shift", "alt", "platform", "function", ""];

/// GPUI keystroke string (`ctrl-shift-k`) from a keystroke, or `None` for a modifier-only press.
fn keys_of(k: &Keystroke) -> Option<String> {
    if MODIFIER_KEYS.contains(&k.key.as_str()) {
        return None;
    }
    let m = &k.modifiers;
    let mut s = String::new();
    if m.control {
        s.push_str("ctrl-");
    }
    if m.alt {
        s.push_str("alt-");
    }
    if m.shift {
        s.push_str("shift-");
    }
    if m.platform {
        s.push_str("win-");
    }
    s.push_str(&k.key);
    Some(s)
}

/// "ctrl-shift-k" → "Ctrl+Shift+K" (as shown in the UI).
/// A command whose shortcut was taken away (Delete or Backspace while recording; issue 1300: "they cannot be cleared to a blank
/// hotkey"): an entry of its own in `[keybindings]` under this key. Any entry for a command drops its built-in keys
/// (`actions::bind_defaults`), and this one binds no key (`actions::bind_user` skips it); ↺ brings the built-in keys back.
const CLEARED: &str = "none:";

pub(crate) fn cleared_key(action: &str) -> String {
    format!("{CLEARED}{action}")
}

pub(crate) fn is_cleared(keys: &str) -> bool {
    keys.starts_with(CLEARED)
}

pub fn pretty(keys: &str) -> String {
    if is_cleared(keys) {
        return "—".into();
    }
    // "ctrl--" means Ctrl + minus: keep the trailing '-' as the key
    if let Some(mods) = keys.strip_suffix("--") {
        let head = pretty(mods);
        return if head.is_empty() { "-".into() } else { format!("{head}+-") };
    }
    keys.split('-')
        .map(|p| match p {
            "ctrl" => "Ctrl".to_string(),
            "alt" => "Alt".to_string(),
            "shift" => "Shift".to_string(),
            "win" => "Win".to_string(),
            k if k.chars().count() == 1 => k.to_uppercase(),
            k => {
                let mut c = k.chars();
                c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

/// Installs the interceptor once at startup.
pub fn init(cx: &mut App) {
    cx.set_global(KeyCapture::default());
    cx.intercept_keystrokes(|ev, window, cx| {
        let Some((action, started)) = cx.global::<KeyCapture>().0.clone() else { return };
        let quick_search = action == crate::quick_search::CAPTURE_ACTION;
        let usb_stop = action == crate::usb_hotkey::CAPTURE_ACTION;
        if started.elapsed() > std::time::Duration::from_secs(15) {
            // left Settings without pressing anything: give the keyboard back
            cx.global_mut::<KeyCapture>().0 = None;
            if quick_search {
                crate::quick_search::resync(cx);
            }
            if usb_stop {
                crate::usb_hotkey::resync(cx);
            }
            return;
        }
        cx.stop_propagation();
        if ev.keystroke.key == "escape" && !ev.keystroke.modifiers.modified() {
            cx.global_mut::<KeyCapture>().0 = None;
            if quick_search {
                crate::quick_search::resync(cx);
            }
            if usb_stop {
                crate::usb_hotkey::resync(cx);
            }
            window.refresh();
            return;
        }
        // Delete or Backspace alone: the command keeps no shortcut at all (not for a global hotkey's)
        let clear = !quick_search && !usb_stop && matches!(ev.keystroke.key.as_str(), "delete" | "backspace") && !ev.keystroke.modifiers.modified();
        let Some(keys) = (if clear { Some(cleared_key(&action)) } else { keys_of(&ev.keystroke) }) else { return };
        cx.global_mut::<KeyCapture>().0 = None;
        if quick_search {
            // the quick search's global shortcut: a setting, not an action binding
            crate::settings::update(cx, |s| s.quick_search_keys = keys.clone());
            crate::quick_search::resync(cx);
            window.refresh();
            return;
        }
        if usb_stop {
            // the USB stop global shortcut: a setting too, like the quick search's
            crate::settings::update(cx, |s| s.usb_stop_hotkey_keys = keys.clone());
            crate::usb_hotkey::resync(cx);
            window.refresh();
            return;
        }
        crate::settings::update(cx, |s| {
            // one custom shortcut per command: replace an earlier one
            s.keybindings.retain(|_, a| *a != action);
            s.keybindings.insert(keys.clone(), action.clone());
        });
        crate::actions::rebind(cx);
        window.refresh();
    })
    .detach();
}

pub fn start(action: String, cx: &mut App) {
    let quick_search = action == crate::quick_search::CAPTURE_ACTION;
    let usb_stop = action == crate::usb_hotkey::CAPTURE_ACTION;
    // recording a global shortcut was given up for another command: it comes back
    if !quick_search && capturing(cx).as_deref() == Some(crate::quick_search::CAPTURE_ACTION) {
        crate::quick_search::resync(cx);
    }
    if !usb_stop && capturing(cx).as_deref() == Some(crate::usb_hotkey::CAPTURE_ACTION) {
        crate::usb_hotkey::resync(cx);
    }
    let started = std::time::Instant::now();
    if quick_search || usb_stop {
        // the current global shortcut would swallow the keys being recorded
        if quick_search {
            crate::quick_search::release_for_capture();
        } else {
            crate::usb_hotkey::release_for_capture();
        }
        // left without pressing anything (the window closed, another app came up): the
        // shortcut comes back by itself, it would otherwise stay off until a key reaches us
        let wanted = action.clone();
        cx.spawn(async move |cx| {
            cx.background_executor().timer(std::time::Duration::from_secs(16)).await;
            cx.update(|cx| {
                let still = cx.global::<KeyCapture>().0.as_ref().is_some_and(|(a, t)| *a == wanted && *t == started);
                if still {
                    cx.global_mut::<KeyCapture>().0 = None;
                    if quick_search {
                        crate::quick_search::resync(cx);
                    } else {
                        crate::usb_hotkey::resync(cx);
                    }
                    cx.refresh_windows();
                }
            });
        })
        .detach();
    }
    cx.global_mut::<KeyCapture>().0 = Some((action, started));
}

pub fn capturing(cx: &App) -> Option<String> {
    cx.try_global::<KeyCapture>().and_then(|c| c.0.as_ref().map(|(a, _)| a.clone()))
}

/// User override for a command, if any (keys in GPUI syntax).
pub fn custom_keys(action: &str, cx: &App) -> Option<String> {
    cx.global::<crate::settings::Settings>()
        .keybindings
        .iter()
        .find(|(_, a)| a.as_str() == action || a.strip_prefix("rustyfiles::") == Some(action))
        .map(|(k, _)| k.clone())
}

/// The commands menus list with their built-in keys written out: those keys, and the command's action name.
const MENU_KEYS: &[(&str, &str)] = &[
    ("Enter", "OpenSelected"),
    ("Ctrl+V", "PasteItems"),
    ("Ctrl+Shift+C", "CopyPath"),
    ("Ctrl+Alt+D", "DuplicateItems"),
    ("Shift+Del", "DeletePermanently"),
    ("Ctrl+Shift+S", "AddToShelf"),
    ("F2", "RenameItem"),
    ("Shift+F5", "CopyToOtherPane"),
    ("Ctrl+Shift+`", "OpenTerminal"),
    ("Alt+Enter", "Properties"),
    ("Ctrl+R", "Refresh"),
    ("Ctrl+Z", "Undo"),
    ("Ctrl+Y", "Redo"),
    ("Ctrl+H", "ToggleHidden"),
    ("Ctrl+A", "SelectAll"),
    ("Ctrl+,", "GoSettings"),
    ("Ctrl+Shift+1", "ViewDetails"),
    ("Ctrl+Shift+2", "ViewGrid"),
    ("Ctrl+Shift+3", "ViewColumns"),
    ("Ctrl+Shift+4", "ViewCards"),
    ("Ctrl+Shift+5", "ViewList"),
    ("Ctrl+Shift+6", "ViewPhotos"),
];

/// The keys a menu shows beside a command it lists with its built-in keys `built_in` ("Ctrl+Shift+C"): the user's own when Settings ›
/// Keyboard shortcuts gave the command some (they replace the built-in ones, `actions::bind_defaults`), else `built_in`.
pub fn menu_keys(built_in: &'static str, cx: &App) -> SharedString {
    MENU_KEYS
        .iter()
        .find(|(k, _)| *k == built_in)
        .and_then(|(_, action)| custom_keys(action, cx))
        .map(|keys| pretty(&keys).into())
        .unwrap_or_else(|| built_in.into())
}

/// A shortcut as compared between commands: "Ctrl+Shift+K" and "ctrl-shift-k" are the same,
/// as are the arrows and Del of the built-in list and the names GPUI gives those keys.
pub fn canon(shown: &str) -> String {
    shown
        .to_lowercase()
        .split('+')
        .map(|k| match k.trim() {
            "←" => "left",
            "→" => "right",
            "↑" => "up",
            "↓" => "down",
            "del" => "delete",
            k => k,
        })
        .collect::<Vec<_>>()
        .join("+")
}

/// Commands whose keys another command has too: action name → the other command's label.
/// `entries` is (label, built-in keys as shown, action name); a custom shortcut replaces the
/// built-in one in the comparison.
pub fn conflicts(entries: &[(&'static str, &'static str, String)], custom: &dyn Fn(&str) -> Option<String>) -> std::collections::HashMap<String, &'static str> {
    conflicts_on(entries, custom, &|digit| rf_win::keys::shifted_char(0x30 + digit as u16))
}

/// A shortcut with Shift and a digit, in the form the keyboard gives it: "ctrl+shift+2" is "ctrl+@" on a US layout (GPUI reports
/// Shift+digit as the character the layout makes of it, without Shift), and that is how a recorded shortcut is written. So the
/// built-in "Ctrl+Shift+2" and a custom "ctrl-@" are the same keys there. `shifted` gives the layout's character for a digit; the
/// forms `actions::bind_layout_shifted` does not bind (a letter or digit, or a sign of the zoom keys) are left as they are.
fn typed_form(canon: &str, shifted: &dyn Fn(u8) -> Option<String>) -> String {
    let parts: Vec<&str> = canon.split('+').collect();
    let (Some(last), true) = (parts.last(), parts.contains(&"shift")) else { return canon.to_string() };
    let Some(digit) = (last.len() == 1).then(|| last.as_bytes()[0]).filter(u8::is_ascii_digit) else { return canon.to_string() };
    match shifted(digit - b'0') {
        Some(ch) if !ch.chars().any(|c| c.is_alphanumeric()) && !matches!(ch.as_str(), "+" | "-" | "=") => {
            let mods: Vec<&str> = parts[..parts.len() - 1].iter().copied().filter(|p| *p != "shift").collect();
            if mods.is_empty() { ch } else { format!("{}+{ch}", mods.join("+")) }
        }
        _ => canon.to_string(),
    }
}

fn conflicts_on(entries: &[(&'static str, &'static str, String)], custom: &dyn Fn(&str) -> Option<String>, shifted: &dyn Fn(u8) -> Option<String>) -> std::collections::HashMap<String, &'static str> {
    let keys: Vec<Option<String>> = entries
        .iter()
        .map(|(_, built_in, action)| match custom(action) {
            Some(k) => Some(typed_form(&canon(&pretty(&k)), shifted)),
            None if built_in.is_empty() => None,
            None => Some(typed_form(&canon(built_in), shifted)),
        })
        .collect();
    let mut out = std::collections::HashMap::new();
    for (i, k) in keys.iter().enumerate() {
        let Some(k) = k else { continue };
        // only shortcuts the user set are reported: the built-in list may share a key between
        // commands that apply in different places
        if let Some(j) = (0..keys.len()).find(|&j| j != i && keys[j].as_ref() == Some(k) && (custom(&entries[i].2).is_some() || custom(&entries[j].2).is_some())) {
            out.insert(entries[i].2.clone(), entries[j].0);
        }
    }
    out
}

pub fn reset(action: &str, cx: &mut App) {
    let action = action.to_string();
    crate::settings::update(cx, |s| {
        s.keybindings.retain(|_, a| *a != action && a.strip_prefix("rustyfiles::") != Some(action.as_str()))
    });
    crate::actions::rebind(cx);
}

#[cfg(test)]
mod tests {
    use super::pretty;

    /// Issue 1300: a command's shortcut can be taken away (Delete while recording): shown as a dash, and never bound to a key.
    #[test]
    fn a_cleared_shortcut_shows_as_a_dash_and_binds_nothing() {
        let keys = super::cleared_key("EditFiles");
        assert_eq!(pretty(&keys), "—");
        assert!(super::is_cleared(&keys));
        assert!(!super::is_cleared("f4"));
    }

    #[test]
    fn the_commands_whose_keys_menus_show_are_commands_settings_lists() {
        // (the action names a renamed command would no longer match; "Open" and "Redo" are not in Settings' list: they keep their keys)
        let entries = crate::command_palette::shortcut_entries();
        for (_, action) in super::MENU_KEYS {
            assert!(entries.iter().any(|(_, _, a)| a == action) || ["OpenSelected", "Redo"].contains(action), "{action}");
        }
    }

    #[test]
    fn a_custom_shortcut_on_another_commands_keys_is_reported() {
        let entries = [("Yeni sekme", "Ctrl+T", "NewTab".to_string()), ("Geri", "Alt+←", "GoBack".to_string()), ("Rafı göster/gizle", "", "ToggleShelf".to_string())];
        let none = |_: &str| None;
        assert!(super::conflicts(&entries, &none).is_empty());
        // the shelf gets Ctrl+T: both commands are marked, each naming the other
        let shelf = |a: &str| (a == "ToggleShelf").then(|| "ctrl-t".to_string());
        let c = super::conflicts(&entries, &shelf);
        assert_eq!(c.get("ToggleShelf"), Some(&"Yeni sekme"));
        assert_eq!(c.get("NewTab"), Some(&"Rafı göster/gizle"));
        assert_eq!(c.len(), 2);
        // an arrow key, written the way GPUI names it
        let back = |a: &str| (a == "ToggleShelf").then(|| "alt-left".to_string());
        assert_eq!(super::conflicts(&entries, &back).get("GoBack"), Some(&"Rafı göster/gizle"));
        // moving a command away from its built-in keys frees them
        let moved = |a: &str| match a {
            "NewTab" => Some("ctrl-alt-n".to_string()),
            "ToggleShelf" => Some("ctrl-t".to_string()),
            _ => None,
        };
        assert!(super::conflicts(&entries, &moved).is_empty());
    }

    /// (a Discord report, 2026-12-04: Ctrl+Shift+2 recorded for another command was written "Ctrl+@" and nothing said that the
    /// cards layout already had those keys)
    #[test]
    fn a_recorded_shift_digit_is_the_same_keys_as_the_built_in_shortcut_written_with_shift() {
        let us = |d: u8| [")", "!", "@", "#", "$", "%", "^", "&", "*", "("].get(d as usize).map(|s| s.to_string());
        assert_eq!(super::typed_form("ctrl+shift+2", &us), "ctrl+@");
        assert_eq!(super::typed_form("ctrl+@", &us), "ctrl+@");
        assert_eq!(super::typed_form("ctrl+2", &us), "ctrl+2", "no Shift: the digit itself");
        assert_eq!(super::typed_form("ctrl+shift+k", &us), "ctrl+shift+k");
        // (Turkish Q: Shift+4 is "+", the zoom key: left as written, as it is left unbound)
        let tr = |d: u8| (d == 4).then(|| "+".to_string());
        assert_eq!(super::typed_form("ctrl+shift+4", &tr), "ctrl+shift+4");
        let entries = [("Kart görünümü", "Ctrl+Shift+2", "ViewGrid".to_string()), ("Oturumu kaydet", "", "SaveSession".to_string())];
        let recorded = |a: &str| (a == "SaveSession").then(|| "ctrl-@".to_string());
        let c = super::conflicts_on(&entries, &recorded, &us);
        assert_eq!(c.get("SaveSession"), Some(&"Kart görünümü"));
        assert_eq!(c.get("ViewGrid"), Some(&"Oturumu kaydet"));
    }

    #[test]
    fn pretty_keys() {
        assert_eq!(pretty("ctrl-shift-k"), "Ctrl+Shift+K");
        assert_eq!(pretty("alt-f4"), "Alt+F4");
        assert_eq!(pretty("ctrl-pageup"), "Ctrl+Pageup");
        assert_eq!(pretty("ctrl--"), "Ctrl+-");
    }
}
