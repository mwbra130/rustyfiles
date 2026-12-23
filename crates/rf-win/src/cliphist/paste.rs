//! Pasting an entry of the history into the program in front: write it to the clipboard, check that the target is still in front and
//! can be typed into, wait for the Windows key, Alt and Shift to come up, then send one Ctrl+V. The steps are written against a small
//! trait so that the order and the refusals are tested without touching any real input. Runs on a background thread, never in the
//! keyboard hook.

use rf_core::cliphist::Kept;

use super::listener::Listener;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteResult {
    /// Ctrl+V was sent.
    Sent,
    /// The window that was in front when the panel opened is not any more: the entry stays on the clipboard.
    NotForeground,
    /// Win, Alt or Shift stayed down for half a second: nothing was sent.
    KeysHeld,
    /// The target runs with more rights than we do: Windows would drop our keys without a word. The entry stays on the clipboard.
    TargetElevated,
    /// The clipboard or the input could not be written.
    Failed,
}

/// What the paste needs from the system.
pub trait Env {
    fn foreground(&self) -> isize;
    fn target_is_higher(&self, hwnd: isize) -> bool;
    /// Puts the entry on the clipboard (marked as ours and as not to be recorded). False when it could not be written.
    fn write(&self, kept: &Kept) -> bool;
    /// A Windows key, Alt or Shift is down.
    fn modifiers_down(&self) -> bool;
    fn sleep_ms(&self, ms: u64);
    /// Ctrl+V as one call of four events. False when the system took fewer.
    fn send_ctrl_v(&self) -> bool;
}

const WAIT_STEP_MS: u64 = 10;
const WAIT_MAX_MS: u64 = 500;

/// Steps 2 to 5 of the paste. The order matters: the entry is on the clipboard before anything can refuse, so a refusal leaves the
/// user one Ctrl+V away.
pub fn paste_steps(env: &dyn Env, kept: &Kept, target: isize) -> PasteResult {
    paste_steps_with(env, kept, target, || {})
}

fn paste_steps_with(env: &dyn Env, kept: &Kept, target: isize, written: impl FnOnce()) -> PasteResult {
    if !env.write(kept) {
        return PasteResult::Failed;
    }
    written();
    if env.foreground() != target {
        return PasteResult::NotForeground;
    }
    // decided BEFORE sending: a blocked SendInput reports nothing
    if env.target_is_higher(target) {
        return PasteResult::TargetElevated;
    }
    let mut waited = 0;
    while env.modifiers_down() {
        if waited >= WAIT_MAX_MS {
            return PasteResult::KeysHeld;
        }
        env.sleep_ms(WAIT_STEP_MS);
        waited += WAIT_STEP_MS;
    }
    // (the user may have clicked away while we waited)
    if env.foreground() != target {
        return PasteResult::NotForeground;
    }
    if env.send_ctrl_v() { PasteResult::Sent } else { PasteResult::Failed }
}

/// The real thing, with the listener's window as the clipboard owner.
pub fn paste(kept: &Kept, target: isize, listener: &Listener) -> PasteResult {
    paste_steps(&SystemEnv { listener: Some(listener), owner: listener.owner() }, kept, target)
}

/// The hidden panel can own an excluded text write without starting clipboard history.
pub fn paste_text(text: String, target: isize, owner: isize, listener: Option<&Listener>) -> PasteResult {
    paste_text_with(text, target, owner, listener, || {})
}

/// The emoji panel can remember the choice before waiting for modifiers. A failed
/// SendInput and a failed clipboard write otherwise have the same result.
pub fn paste_text_with(text: String, target: isize, owner: isize, listener: Option<&Listener>, written: impl FnOnce()) -> PasteResult {
    let owner = listener.map_or(windows::Win32::Foundation::HWND(owner as *mut _), Listener::owner);
    if owner.0.is_null() {
        return PasteResult::Failed;
    }
    paste_steps_with(&SystemEnv { listener, owner }, &Kept::Text(text), target, written)
}

struct SystemEnv<'a> {
    listener: Option<&'a Listener>,
    owner: windows::Win32::Foundation::HWND,
}

impl Env for SystemEnv<'_> {
    fn foreground(&self) -> isize {
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() }.0 as isize
    }

    fn target_is_higher(&self, hwnd: isize) -> bool {
        target_is_higher_integrity(hwnd)
    }

    fn write(&self, kept: &Kept) -> bool {
        // (the mark comes off on every way out, a panic in a decoder included: left on, every later copy would count as ours and
        // the history would stop recording without a word)
        struct Mark<'a>(&'a Listener);
        impl Drop for Mark<'_> {
            fn drop(&mut self) {
                self.0.end_own_write();
            }
        }
        let _mark = self.listener.map(|listener| {
            listener.begin_own_write();
            Mark(listener)
        });
        write_clipboard(self.owner, kept).is_ok()
    }

    fn modifiers_down(&self) -> bool {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_RMENU, VK_RSHIFT, VK_RWIN};
        [VK_LWIN, VK_RWIN, VK_LMENU, VK_RMENU, VK_LSHIFT, VK_RSHIFT].into_iter().any(|k| unsafe { GetAsyncKeyState(i32::from(k.0)) } as u16 & 0x8000 != 0)
    }

    fn sleep_ms(&self, ms: u64) {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }

    fn send_ctrl_v(&self) -> bool {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_CONTROL,
        };
        let key = |vk: VIRTUAL_KEY, up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, time: 0, dwExtraInfo: 0 },
            },
        };
        let v = VIRTUAL_KEY(0x56);
        let inputs = [key(VK_CONTROL, false), key(v, false), key(v, true), key(VK_CONTROL, true)];
        unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) == inputs.len() as u32 }
    }
}

/// The most pixels a pasted picture may have (the same bound `clipboard::dib_to_rgba` puts on a bitmap).
const MAX_PIXELS: u64 = 1 << 28;

/// The width and height a PNG claims in its header; `None` for anything that does not start like a PNG.
pub fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || bytes[..8] != [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] || &bytes[12..16] != b"IHDR" {
        return None;
    }
    Some((u32::from_be_bytes(bytes[16..20].try_into().ok()?), u32::from_be_bytes(bytes[20..24].try_into().ok()?)))
}

/// Adds the format that keeps Windows' own history, and our listener, from recording what we wrote.
fn add_exclude_format() -> anyhow::Result<()> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::DataExchange::{RegisterClipboardFormatW, SetClipboardData};
    let name = crate::wide::wide(rf_core::cliphist::privacy::FORMAT_EXCLUDE);
    unsafe {
        let fmt = RegisterClipboardFormatW(windows::core::PCWSTR(name.as_ptr()));
        SetClipboardData(fmt, Some(HANDLE(crate::clipboard::alloc(&0u32.to_le_bytes())?.0)))?;
    }
    Ok(())
}

/// Puts `kept` on the clipboard, marked as not to be recorded.
fn write_clipboard(owner: windows::Win32::Foundation::HWND, kept: &Kept) -> anyhow::Result<()> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::DataExchange::{EmptyClipboard, SetClipboardData};
    use windows::Win32::System::Ole::CF_UNICODETEXT;

    match kept {
        Kept::Text(s) => {
            let units: Vec<u8> = s.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect();
            let _g = crate::clipboard::open(owner)?;
            unsafe {
                EmptyClipboard()?;
                SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(crate::clipboard::alloc(&units)?.0)))?;
            }
            add_exclude_format()
        }
        Kept::Files { paths, move_ } => {
            crate::clipboard::set_files(owner, paths, if *move_ { crate::fileops::Transfer::Move } else { crate::fileops::Transfer::Copy })?;
            let _g = crate::clipboard::open(owner)?;
            add_exclude_format()
        }
        Kept::Image { png_or_dib, is_png } => {
            let (w, h, rgba, png) = if *is_png {
                // (the size the file claims is read before anything is decoded: a small file may claim a huge picture)
                if !png_size(png_or_dib).is_some_and(|(w, h)| w > 0 && h > 0 && u64::from(w) * u64::from(h) <= MAX_PIXELS) {
                    anyhow::bail!("a picture too large to paste");
                }
                let img = image::load_from_memory_with_format(png_or_dib, image::ImageFormat::Png)?.to_rgba8();
                (img.width(), img.height(), img.into_raw(), png_or_dib.clone())
            } else {
                let (w, h, rgba) = crate::clipboard::dib_to_rgba(png_or_dib).ok_or_else(|| anyhow::anyhow!("a bitmap this program cannot read"))?;
                let mut png = Vec::new();
                image::RgbaImage::from_raw(w, h, rgba.clone())
                    .ok_or_else(|| anyhow::anyhow!("picture size"))?
                    .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)?;
                (w, h, rgba, png)
            };
            crate::clipboard::set_image(owner, w, h, &rgba, &png)?;
            let _g = crate::clipboard::open(owner)?;
            add_exclude_format()
        }
    }
}

/// Whether the window's program runs at a higher integrity level than we do (an administrator window while we are not): Windows'
/// UIPI drops our Ctrl+V for it and tells nobody. When the answer cannot be found out the target is taken as higher: the entry then
/// stays on the clipboard and the panel says so, which is the harmless way to be wrong.
pub fn target_is_higher_integrity(hwnd: isize) -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

    unsafe fn level_of_token(token: HANDLE) -> Option<u32> {
        unsafe {
            let mut need = 0u32;
            let _ = GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut need);
            if need == 0 {
                return None;
            }
            let mut buf = vec![0u8; need as usize];
            GetTokenInformation(token, TokenIntegrityLevel, Some(buf.as_mut_ptr() as *mut _), need, &mut need).ok()?;
            let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
            let sid = label.Label.Sid;
            let count = *GetSidSubAuthorityCount(sid);
            if count == 0 {
                return None;
            }
            Some(*GetSidSubAuthority(sid, u32::from(count) - 1))
        }
    }

    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(windows::Win32::Foundation::HWND(hwnd as *mut _), Some(&mut pid));
        if pid == 0 {
            return true;
        }
        let mut mine = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut mine).is_err() {
            return true;
        }
        let my_level = level_of_token(mine);
        let _ = CloseHandle(mine);
        let Ok(proc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return true };
        let mut theirs = HANDLE::default();
        let their_level = if OpenProcessToken(proc, TOKEN_QUERY, &mut theirs).is_ok() {
            let l = level_of_token(theirs);
            let _ = CloseHandle(theirs);
            l
        } else {
            None
        };
        let _ = CloseHandle(proc);
        match (my_level, their_level) {
            (Some(m), Some(t)) => t > m,
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn a_pngs_claimed_size_is_read_from_its_header_without_decoding() {
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R'];
        png.extend_from_slice(&60_000u32.to_be_bytes());
        png.extend_from_slice(&60_000u32.to_be_bytes());
        assert_eq!(png_size(&png), Some((60_000, 60_000)));
        // (that is 3.6 thousand million pixels in a file of 24 bytes: it must not be decoded)
        assert!(u64::from(60_000u32) * u64::from(60_000u32) > MAX_PIXELS);
        assert_eq!(png_size(&png[..20]), None, "cut short");
        assert_eq!(png_size(b"GIF89a..................."), None);
        let mut other = png.clone();
        other[12..16].copy_from_slice(b"tEXt");
        assert_eq!(png_size(&other), None, "the first chunk is not the header");
    }

    struct Fake {
        fg: Cell<isize>,
        higher: bool,
        mods_down_for: Cell<u64>,
        slept: Cell<u64>,
        written: Cell<u32>,
        sent: Cell<u32>,
        fail_write: bool,
    }

    impl Fake {
        fn new(fg: isize) -> Fake {
            Fake { fg: Cell::new(fg), higher: false, mods_down_for: Cell::new(0), slept: Cell::new(0), written: Cell::new(0), sent: Cell::new(0), fail_write: false }
        }
    }

    impl Env for Fake {
        fn foreground(&self) -> isize {
            self.fg.get()
        }
        fn target_is_higher(&self, _: isize) -> bool {
            self.higher
        }
        fn write(&self, _: &Kept) -> bool {
            self.written.set(self.written.get() + 1);
            !self.fail_write
        }
        fn modifiers_down(&self) -> bool {
            self.slept.get() < self.mods_down_for.get()
        }
        fn sleep_ms(&self, ms: u64) {
            self.slept.set(self.slept.get() + ms);
        }
        fn send_ctrl_v(&self) -> bool {
            self.sent.set(self.sent.get() + 1);
            true
        }
    }

    fn text() -> Kept {
        Kept::Text("hello".into())
    }

    #[test]
    fn paste_sends_one_ctrl_v_when_all_is_well() {
        let f = Fake::new(7);
        assert_eq!(paste_steps(&f, &text(), 7), PasteResult::Sent);
        assert_eq!((f.written.get(), f.sent.get()), (1, 1));
    }

    #[test]
    fn paste_waits_for_keys_that_come_up_in_time() {
        let f = Fake::new(7);
        f.mods_down_for.set(200);
        assert_eq!(paste_steps(&f, &text(), 7), PasteResult::Sent);
        assert_eq!(f.slept.get(), 200);
    }

    #[test]
    fn paste_refuses_when_keys_are_held() {
        let f = Fake::new(7);
        f.mods_down_for.set(u64::MAX);
        assert_eq!(paste_steps(&f, &text(), 7), PasteResult::KeysHeld);
        assert_eq!(f.sent.get(), 0, "nothing was sent");
        assert_eq!(f.written.get(), 1, "the entry stays on the clipboard");
        assert_eq!(f.slept.get(), 500);
    }

    #[test]
    fn paste_refuses_a_target_that_changed() {
        let f = Fake::new(8);
        assert_eq!(paste_steps(&f, &text(), 7), PasteResult::NotForeground);
        assert_eq!((f.written.get(), f.sent.get()), (1, 0));
    }

    #[test]
    fn paste_refuses_a_target_that_changed_while_it_waited() {
        struct Moves(Fake);
        impl Env for Moves {
            fn foreground(&self) -> isize {
                self.0.fg.get()
            }
            fn target_is_higher(&self, h: isize) -> bool {
                self.0.target_is_higher(h)
            }
            fn write(&self, k: &Kept) -> bool {
                self.0.write(k)
            }
            fn modifiers_down(&self) -> bool {
                self.0.modifiers_down()
            }
            fn sleep_ms(&self, ms: u64) {
                self.0.fg.set(99);
                self.0.sleep_ms(ms)
            }
            fn send_ctrl_v(&self) -> bool {
                self.0.send_ctrl_v()
            }
        }
        let m = Moves(Fake::new(7));
        m.0.mods_down_for.set(30);
        assert_eq!(paste_steps(&m, &text(), 7), PasteResult::NotForeground);
        assert_eq!(m.0.sent.get(), 0);
    }

    #[test]
    fn paste_does_not_send_into_a_higher_integrity_target() {
        let mut f = Fake::new(7);
        f.higher = true;
        assert_eq!(paste_steps(&f, &text(), 7), PasteResult::TargetElevated);
        assert_eq!((f.written.get(), f.sent.get()), (1, 0));
    }

    #[test]
    fn a_choice_counts_once_only_if_the_clipboard_was_written() {
        let mut f = Fake::new(8);
        let count = Cell::new(0);
        let written = || count.set(count.get() + 1);
        assert_eq!(paste_steps_with(&f, &text(), 7, written), PasteResult::NotForeground);
        f.fail_write = true;
        assert_eq!(paste_steps_with(&f, &text(), 7, written), PasteResult::Failed);
        assert_eq!(count.get(), 1);
    }

    #[test]
    fn a_failed_write_sends_nothing() {
        let mut f = Fake::new(7);
        f.fail_write = true;
        assert_eq!(paste_steps(&f, &text(), 7), PasteResult::Failed);
        assert_eq!(f.sent.get(), 0);
    }
}
