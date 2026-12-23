//! Direct input for a non-activating panel. Only called on workers.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::Ime::ImmIsIME;
use windows::Win32::UI::Input::KeyboardAndMouse::{HKL, ToUnicodeEx};

use crate::winkey::{ClipKey, EmojiKey};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    focus: isize,
    hkl: isize,
    pub ime: bool,
}

fn direct(ime: bool, open: Option<usize>) -> bool {
    !ime || open == Some(0)
}

/// We cannot inspect a foreign composition safely. Even an open IME in Latin mode
/// can own a composition, so only take keys when it confirms it is closed.
pub fn layout(target: isize) -> Option<Layout> {
    let (focus, hkl) = super::of_foreground()?;
    let ime = super::is_ime_language(hkl) || unsafe { ImmIsIME(HKL(hkl as *mut _)).as_bool() };
    let open = if ime { super::ime_ask(HWND(focus as *mut _), super::IMC_GETOPENSTATUS, 0) } else { None };
    (direct(ime, open) && crate::window::foreground() == target).then_some(Layout { focus, hkl, ime })
}

#[derive(Debug, PartialEq)]
pub enum Stroke {
    Nav(ClipKey),
    BackTab,
    Backspace,
    Dead(char),
    Text(String),
    Ignore,
}

fn decode(n: i32, units: &[u16]) -> Stroke {
    if n < 0 {
        return units.first().and_then(|&u| char::from_u32(u.into())).filter(|c| !c.is_control())
            .map_or(Stroke::Ignore, Stroke::Dead);
    }
    match units.get(..n as usize).and_then(|u| String::from_utf16(u).ok()) {
        Some(s) if !s.is_empty() && !s.chars().any(char::is_control) => Stroke::Text(s),
        _ => Stroke::Ignore,
    }
}

pub fn translate(target: isize, key: EmojiKey) -> Option<(Layout, Stroke)> {
    let layout = layout(target)?;
    let stroke = match key {
        EmojiKey::Nav(key) => Stroke::Nav(key),
        EmojiKey::BackTab => Stroke::BackTab,
        EmojiKey::Backspace => Stroke::Backspace,
        EmojiKey::Text { vk, scan, extended, shift, altgr, caps, num } => {
            let mut state = [0u8; 256];
            state[vk as usize] = 0x80;
            state[0x14] = caps as u8;
            state[0x90] = num as u8;
            if shift {
                state[0x10] = 0x80;
                state[0xa0] = 0x80;
            }
            if altgr {
                for i in [0x11, 0xa2, 0x12, 0xa5] {
                    state[i] = 0x80;
                }
            }
            let mut units = [0; 16];
            // Bit 2 leaves the keyboard's dead-key state untouched. Bit 15 of
            // the scan means key-up, so keep only the make code and extended flag.
            let scan = u32::from(scan & 0xff) | ((extended as u32) << 8);
            let n = unsafe { ToUnicodeEx(vk.into(), scan, &state, &mut units, 4, Some(HKL(layout.hkl as *mut _))) };
            decode(n, &units)
        }
    };
    Some((layout, stroke))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_input_needs_a_known_closed_ime() {
        assert!(direct(false, None));
        assert!(direct(true, Some(0)));
        assert!(!direct(true, None));
        assert!(!direct(true, Some(1)));
    }

    #[test]
    fn only_returned_valid_printable_units_are_text() {
        assert_eq!(decode(-1, &[0xb4]), Stroke::Dead('´'));
        assert_eq!(decode(2, &[0xd83d, 0xde00, 0]), Stroke::Text("😀".into()));
        for (n, unit) in [(0, 65), (1, 13), (1, 0xd800), (2, 65)] {
            assert_eq!(decode(n, &[unit]), Stroke::Ignore);
        }
    }
}
