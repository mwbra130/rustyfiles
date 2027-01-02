//! The arithmetic and the decisions of a dock panel (the Start panel, and any other window that opens above an island): where it
//! goes, whether a click on a button opens, closes or switches it, when it closes by itself, who gets the keyboard back, and how its
//! opening and closing is eased. All of it pure and tested; the few Win32 calls at the end only read the pointer and move a window.
//!
//! A panel is an ordinary (activatable) pop-up window of the dock process. The islands are never activated (see `island.rs`), a panel
//! is: it takes the keyboard while it is open and gives it back to the window that had it when it closes.

use super::layout::{DockEdge, Rect, px};

/// The gap between an island's visible glass and the panel above it, logical px.
pub const GAP: f32 = 8.0;

/// Opening and closing take this long (eased).
pub const ANIM_MS: u32 = 120;
/// The panel rises this far (logical px) while it opens and sinks the same while it closes.
pub const RISE_PX: f32 = 6.0;

/// A panel that has just been opened is not closed for losing the foreground before this many ms, unless it has been in front once
/// (Windows needs a moment to hand the foreground over, and the window in front meanwhile is still the old one).
pub const FOREGROUND_GRACE_MS: u64 = 1_200;

/// Which edge of its island a panel lines up with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// The panel's left edge is the island's left edge (the left island).
    Left,
    /// The panel's right edge is the island's right edge (the right island).
    Right,
}

/// A panel's name. Only one panel is open at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PanelId(pub &'static str);

impl PanelId {
    /// The Start panel (and the search that shares it).
    pub const START: PanelId = PanelId("start");
    /// The control centre above the right island (volume, network, media, brightness).
    pub const CONTROL_CENTRE: PanelId = PanelId("control-centre");
}

/// The rectangle (device px, screen coordinates) of a panel of `size` logical px that sits above the island whose VISIBLE glass is
/// `glass`, `GAP` above its top edge, lined up with its `side` edge, and kept inside the monitor's `work` area. A panel wider than
/// the work area is narrowed to it; one taller than the room above the island is shortened to that room (a panel never covers the
/// island, whatever the screen).
pub fn place(glass: Rect, size: (f32, f32), scale: f32, side: Side, work: Rect) -> Rect {
    let w = px(size.0, scale).clamp(1, work.width().max(1));
    let room = (glass.top - px(GAP, scale) - work.top).max(1);
    let h = px(size.1, scale).clamp(1, room);
    let bottom = glass.top - px(GAP, scale);
    let top = (bottom - h).max(work.top);
    let wanted = match side {
        Side::Left => glass.left,
        Side::Right => glass.right - w,
    };
    let left = wanted.clamp(work.left, (work.right - w).max(work.left));
    Rect::from_xywh(left, top, w, h)
}

/// Places a panel inward from the active dock edge, keeping the panel upright.
/// In a side dock the first and last islands align the panel to their top
/// and bottom respectively, just as they align left and right on the bottom dock; on the top edge the panel hangs below its island,
/// aligned left and right as on the bottom.
pub fn place_on_edge(glass: Rect, size: (f32, f32), scale: f32, side: Side, work: Rect, edge: DockEdge) -> Rect {
    match edge {
        DockEdge::Bottom => place(glass, size, scale, side, work),
        DockEdge::Top => {
            let w = px(size.0, scale).clamp(1, work.width().max(1));
            let room = (work.bottom - glass.bottom - px(GAP, scale)).max(1);
            let h = px(size.1, scale).clamp(1, room);
            let top = glass.bottom + px(GAP, scale);
            let wanted = match side {
                Side::Left => glass.left,
                Side::Right => glass.right - w,
            };
            let left = wanted.clamp(work.left, (work.right - w).max(work.left));
            Rect::from_xywh(left, top, w, h)
        }
        DockEdge::Right => {
            let right = (glass.left - px(GAP, scale)).min(work.right).max(work.left + 1);
            let w = px(size.0, scale).clamp(1, right - work.left);
            let h = px(size.1, scale).clamp(1, work.height().max(1));
            let wanted = match side {
                Side::Left => glass.top,
                Side::Right => glass.bottom - h,
            };
            let top = wanted.clamp(work.top, (work.bottom - h).max(work.top));
            Rect::from_xywh(right - w, top, w, h)
        }
        DockEdge::Left => {
            let left = (glass.right + px(GAP, scale)).max(work.left).min(work.right - 1);
            let room = (work.right - left).max(1);
            let w = px(size.0, scale).clamp(1, room);
            let h = px(size.1, scale).clamp(1, work.height().max(1));
            let wanted = match side {
                Side::Left => glass.top,
                Side::Right => glass.bottom - h,
            };
            let top = wanted.clamp(work.top, (work.bottom - h).max(work.top));
            Rect::from_xywh(left, top, w, h)
        }
    }
}

/// The panel `rect` moved sideways to the middle of `work`, kept inside it. The Start panel on a bottom dock with "Start and search in
/// the middle": Windows 11's Start opens in the middle of the screen, while the panel lined up with its island's left edge stood
/// off to the left as soon as there were many apps beside Start (Discord, 2026-12-15).
pub fn centred_in(rect: Rect, work: Rect) -> Rect {
    let w = rect.width();
    let left = (work.left + (work.width() - w) / 2).clamp(work.left, (work.right - w).max(work.left));
    Rect::from_xywh(left, rect.top, w, rect.height())
}

/// A panel placed by [`place_on_edge`] moved inward until it also stands clear of the other islands in `others`. The side islands
/// are shorter than the middle one and their bottoms are on one line. A wide panel lined up with a side island therefore reaches
/// over the middle island while its foot is still below the middle island top. The two then overlap on screen (issue 2492). A panel
/// that reaches no other island is left where it was. One pushed against the far side of `work` gives up size instead of leaving it.
pub fn clear_of_islands(panel: Rect, others: &[Rect], scale: f32, work: Rect, edge: DockEdge) -> Rect {
    let gap = px(GAP, scale);
    match edge {
        DockEdge::Bottom => {
            let bottom = others
                .iter()
                .filter(|o| o.width() > 0 && o.height() > 0 && o.left < panel.right && o.right > panel.left)
                .map(|o| o.top - gap)
                .fold(panel.bottom, i32::min)
                .max(work.top + 1);
            let top = (bottom - panel.height()).max(work.top);
            Rect::from_xywh(panel.left, top, panel.width(), (bottom - top).max(1))
        }
        DockEdge::Top => {
            let top = others
                .iter()
                .filter(|o| o.width() > 0 && o.height() > 0 && o.left < panel.right && o.right > panel.left)
                .map(|o| o.bottom + gap)
                .fold(panel.top, i32::max)
                .min(work.bottom - 1);
            let bottom = (top + panel.height()).min(work.bottom);
            Rect::from_xywh(panel.left, top, panel.width(), (bottom - top).max(1))
        }
        DockEdge::Right => {
            let right = others
                .iter()
                .filter(|o| o.width() > 0 && o.height() > 0 && o.top < panel.bottom && o.bottom > panel.top)
                .map(|o| o.left - gap)
                .fold(panel.right, i32::min)
                .max(work.left + 1);
            let left = (right - panel.width()).max(work.left);
            Rect::from_xywh(left, panel.top, (right - left).max(1), panel.height())
        }
        DockEdge::Left => {
            let left = others
                .iter()
                .filter(|o| o.width() > 0 && o.height() > 0 && o.top < panel.bottom && o.bottom > panel.top)
                .map(|o| o.right + gap)
                .fold(panel.left, i32::max)
                .min(work.right - 1);
            let right = (left + panel.width()).min(work.right);
            Rect::from_xywh(left, panel.top, (right - left).max(1), panel.height())
        }
    }
}

/// What a click on a panel's button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toggle {
    /// Nothing is open: open it.
    Open,
    /// It is the open one: close it (the button is a toggle).
    Close,
    /// Another panel is open: close that one, open this one.
    Switch,
}

pub fn toggle(open: Option<PanelId>, asked: PanelId) -> Toggle {
    match open {
        None => Toggle::Open,
        Some(o) if o == asked => Toggle::Close,
        Some(_) => Toggle::Switch,
    }
}

/// Why a panel closes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseCause {
    Escape,
    /// A mouse button went down outside the panel (and outside its own island's button).
    ClickOutside,
    /// Another window took the foreground.
    ForegroundLost,
    /// The dock hid for a full-screen application.
    FullScreen,
    /// Its button was clicked again, or another panel opened.
    Button,
    /// The user chose something in it (an app was started, a power action taken): what was started takes the foreground itself.
    Chosen,
    /// The monitor, its scale or its work area changed under the open panel: the islands moved and the panel would be left behind.
    LayoutChanged,
    /// The window was asked to close (Alt+F4): the panel is put away and its window kept for the next opening.
    WindowClose,
}

impl CloseCause {
    /// Whether the window that was in front when the panel opened gets the keyboard back. Only when the user simply put the panel
    /// away: after a click elsewhere, a foreground taken by another window or a thing started from the panel, the foreground is
    /// somebody else's already (or is about to be), and taking it back would be a theft.
    pub fn restores_foreground(self) -> bool {
        matches!(self, CloseCause::Escape | CloseCause::Button | CloseCause::WindowClose)
    }
}

/// Whether the panel closes because the window in front is not the panel any more. `foreground` is the root window in front now
/// (0: none, for the moment between two windows), `been_front` whether the panel has been in front since it opened.
pub fn lost_foreground(panel: isize, foreground: isize, been_front: bool, since_open_ms: u64) -> bool {
    if foreground == 0 || foreground == panel {
        return false;
    }
    // the old window is still in front while Windows hands the foreground over
    been_front || since_open_ms >= FOREGROUND_GRACE_MS
}

/// How long a pop-up menu of ours may be open without being the window in front before that counts ([`menu_orphaned`]): the time
/// Windows may take to hand it the foreground.
pub const MENU_FRONT_GRACE_MS: u64 = 700;

/// Whether a pop-up menu of ours has to be put away by its watch, because the usual way will never come.
///
/// A menu closes when its window stops being the active one. That only happens to a window that WAS active. A menu whose window
/// never got the foreground (another window took it at that very moment) is never deactivated: it stayed on the screen, over
/// everything, until the program was closed. So an open menu is also watched from outside: it goes when a mouse button goes down outside
/// its windows (`outside`: [`outside_click`] against every window of the menu), or when a window of ANOTHER program has been in
/// front since it opened or for longer than the grace. `front_is_ours`: the window in front belongs to this process (the menu,
/// its own window or another of ours: the usual way handles those).
pub fn menu_orphaned(outside: bool, front_is_ours: bool, open_ms: u64) -> bool {
    outside || (!front_is_ours && open_ms >= MENU_FRONT_GRACE_MS)
}

/// How long a panel waits for a program to put its own menu up after that menu was asked for from the panel.
pub const MENU_WAIT_MS: u64 = 1_500;

/// Where a panel stands while a program's own menu, asked for from the panel, may be up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldStep {
    /// The program has not taken the foreground yet: the panel stays.
    Waiting,
    /// The program's menu has the foreground (this window): the panel stays.
    Held(isize),
    /// The menu was up and is gone (something was chosen, or it was put away): the panel closes with it, as Windows' own does.
    MenuDone,
    /// The hold is over (no menu came, or another window has the foreground now): the panel's usual rules apply again.
    Over,
}

/// The panel's hold for a program's own menu, one look at a time.
///
/// WHY: a right click on an icon in the panel of hidden
/// tray icons asks the program for its menu. The program takes the foreground to show it (a menu needs that), and a panel closes when
/// it loses the foreground; before that the panel even put itself away at once, like after any click. Either way the tray vanished
/// under the pointer the moment the menu was asked for. Windows' own panel stays while the menu is up and goes with it.
///
/// `foreground` is the root window in front (0: none for the moment), `held` the window that took the foreground for the menu (0:
/// nobody yet), `waited_ms` how long ago the menu was asked for, `in_menu` whether that window's thread is showing a classic menu
/// now, `seen_menu` whether it ever was since the hold began. A program that draws a menu of its own never is "in a menu": its hold
/// ends when another window takes the foreground.
///
/// `moved_to_menu`: the foreground has gone from the held window to ANOTHER window, and that window is one a program shows a menu
/// of its own in ([`is_menu_like`]). WHY (with 0.8.1, where more icons answer a right click, the tray closed for some icons and not for others). A program takes the foreground with its hidden window and then shows its
/// menu. A classic menu leaves the foreground where it is, and the panel stayed. A menu the program draws in a window of its own
/// (not owned by the hidden one, or shown by another process of the program) takes the foreground itself: the held window had
/// lost it, the hold ended and the panel closed under the menu. The hold now follows such a window; when that window goes, the
/// foreground moves on to a window that is no menu, the hold ends and the panel closes with the menu, as for a classic one.
pub fn menu_hold(panel: isize, foreground: isize, held: isize, waited_ms: u64, seen_menu: bool, in_menu: bool, moved_to_menu: bool) -> HoldStep {
    if held == 0 {
        if foreground == 0 || foreground == panel {
            return if waited_ms < MENU_WAIT_MS { HoldStep::Waiting } else { HoldStep::Over };
        }
        return HoldStep::Held(foreground);
    }
    if foreground == 0 {
        return HoldStep::Held(held);
    }
    if foreground != held {
        return if moved_to_menu && foreground != panel { HoldStep::Held(foreground) } else { HoldStep::Over };
    }
    if seen_menu && !in_menu { HoldStep::MenuDone } else { HoldStep::Held(held) }
}

/// Whether window styles are those of a window a program shows a menu or a flyout of its own in: a popup or a tool window with no
/// title bar, and not one that asks for a taskbar button. (A program's main window has a title bar or the taskbar button.)
pub fn menu_like_styles(style: u32, ex_style: u32) -> bool {
    const WS_POPUP: u32 = 0x8000_0000;
    const WS_CAPTION: u32 = 0x00C0_0000;
    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    const WS_EX_APPWINDOW: u32 = 0x0004_0000;
    style & WS_CAPTION != WS_CAPTION && (style & WS_POPUP != 0 || ex_style & WS_EX_TOOLWINDOW != 0) && ex_style & WS_EX_APPWINDOW == 0
}

/// Whether `hwnd` is a visible window of the kind a program shows a menu of its own in (see [`menu_like_styles`]).
pub fn is_menu_like(hwnd: isize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GWL_STYLE, GetWindowLongPtrW, IsWindowVisible};
    if hwnd == 0 {
        return false;
    }
    let h = windows::Win32::Foundation::HWND(hwnd as *mut _);
    // SAFETY: plain reads of a window's state; a handle that is gone gives "not visible".
    unsafe { IsWindowVisible(h).as_bool() && menu_like_styles(GetWindowLongPtrW(h, GWL_STYLE) as u32, GetWindowLongPtrW(h, GWL_EXSTYLE) as u32) }
}

/// Whether `hwnd` may be a menu a program opened for a LEFT click on its tray icon: a window with a menu's styles
/// ([`menu_like_styles`]), or one with no title text that asks for no taskbar button, VISIBLE OR NOT YET.
///
/// WHY (the user's PC, 2026-12-11, the panel's log): Steam's tray menu is a window of steamwebhelper's with the class `SDL_app`, no
/// title and the caption bits in its style, so the style test alone took it for a program's window (a program's main window has a
/// title; Steam's is "Steam"). And a menu takes the foreground BEFORE it is shown: Steam's and another program's (a JUCE popup with
/// a menu's very styles) were both still hidden when the panel looked, so a test that asked for a visible window saw no menu.
pub fn is_left_click_menu(hwnd: isize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GWL_STYLE, GetWindowLongPtrW, GetWindowTextLengthW, IsWindow};
    const WS_EX_APPWINDOW: u32 = 0x0004_0000;
    if hwnd == 0 {
        return false;
    }
    let h = windows::Win32::Foundation::HWND(hwnd as *mut _);
    // SAFETY: plain reads of a window's state; a handle that is gone is no window.
    unsafe {
        if !IsWindow(Some(h)).as_bool() {
            return false;
        }
        let (style, ex) = (GetWindowLongPtrW(h, GWL_STYLE) as u32, GetWindowLongPtrW(h, GWL_EXSTYLE) as u32);
        menu_like_styles(style, ex) || (GetWindowTextLengthW(h) == 0 && ex & WS_EX_APPWINDOW == 0)
    }
}

/// Whether a window of this size (device px on a screen of `scale`) is a program's small window, such as OneDrive's or a mail
/// program's: wider and taller than a tray menu is.
pub fn flyout_size(width: i32, height: i32, scale: f32) -> bool {
    const MIN: (f32, f32) = (340., 400.);
    width as f32 >= MIN.0 * scale && height as f32 >= MIN.1 * scale
}

/// Whether `hwnd` is on the screen in the size of a flyout ([`flyout_size`]). By its styles such a window looks like a menu a
/// program draws itself, so the panel of hidden icons stayed open over OneDrive's window (issue 9369).
pub fn is_flyout(hwnd: isize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindowVisible};
    let h = windows::Win32::Foundation::HWND(hwnd as *mut _);
    let mut r = windows::Win32::Foundation::RECT::default();
    // SAFETY: plain reads of a window's state; a handle that is gone gives "not visible".
    unsafe {
        if hwnd == 0 || !IsWindowVisible(h).as_bool() || GetWindowRect(h, &mut r).is_err() {
            return false;
        }
        let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(h);
        flyout_size(r.right - r.left, r.bottom - r.top, if dpi == 0 { 1. } else { dpi as f32 / 96. })
    }
}

/// Whether the thread that owns `hwnd` is showing a classic menu now (what most tray icons open on a right click).
pub fn in_menu_mode(hwnd: isize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GUI_INMENUMODE, GUI_POPUPMENUMODE, GUI_SYSTEMMENUMODE, GUITHREADINFO, GetGUIThreadInfo, GetWindowThreadProcessId};
    if hwnd == 0 {
        return false;
    }
    // SAFETY: plain reads; the struct's size is set as the call asks.
    unsafe {
        let thread = GetWindowThreadProcessId(windows::Win32::Foundation::HWND(hwnd as *mut _), None);
        if thread == 0 {
            return false;
        }
        let mut info = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        GetGUIThreadInfo(thread, &mut info).is_ok() && (info.flags & (GUI_INMENUMODE | GUI_POPUPMENUMODE | GUI_SYSTEMMENUMODE)).0 != 0
    }
}

/// A click outside: a mouse button went down just now (it was up at the last look), at a point that is neither on the panel nor on
/// `keep` (the panel's own island: its button toggles the panel itself, closing it here as well would reopen it at once).
pub fn outside_click(was_down: bool, down: bool, cursor: (i32, i32), panel: Rect, keep: Rect) -> bool {
    down && !was_down && !panel.contains(cursor.0, cursor.1) && !keep.contains(cursor.0, cursor.1)
}

/// Whether the panel's window has been minimized (only another program can do it: the panel's own is not minimizable, and the
/// user has no button for it).
pub fn is_minimized(panel: isize) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::IsIconic;
    unsafe { IsIconic(HWND(panel as *mut _)) }.as_bool()
}

/// The window that gets the foreground back when a panel closes: the one that had it when the panel opened, if it is still there
/// and nobody else has taken the foreground since (a click on another window is the user's choice and is left alone).
pub fn restore_to(previous: isize, foreground_now: isize, panel: isize, previous_exists: bool) -> Option<isize> {
    if previous == 0 || previous == panel || !previous_exists {
        return None;
    }
    (foreground_now == panel || foreground_now == 0).then_some(previous)
}

/// Whose window is in front at the moment a panel opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrontIs {
    /// Somebody else's: the user's program. That is the window to give the keyboard back to.
    Other,
    /// A panel's own window (another panel easing out): the window it remembered is still the one to go back to.
    PanelSlot,
    /// One of the dock's islands. They are never activated, except while the keyboard is in the tray strip; the island is no window to go
    /// back to, so remembering it would hand the keyboard to a window that ignores keys.
    Island,
}

/// How long a handed-over window ([`previous_on_open`]'s `hint`) may wait for the panel to open (the window of a panel is made on its
/// first opening, which takes a moment).
pub const PREVIOUS_HINT_MS: u64 = 2_000;

/// The window to remember as the one that had the keyboard when a panel opens: `Some(window)` replaces what was remembered (0: nothing
/// to go back to), `None` leaves it. `hint` is a window that the opener handed over (with its age in ms) because it knows better than the
/// foreground does: the tray strip, when the keyboard walk in it opens the overflow panel, hands over the program the keyboard was taken
/// from, because the foreground is the island by then.
pub fn previous_on_open(front: isize, whose: FrontIs, hint: Option<(isize, u64)>) -> Option<isize> {
    if let Some((window, age_ms)) = hint
        && age_ms <= PREVIOUS_HINT_MS
    {
        return Some(window);
    }
    match whose {
        FrontIs::Other => Some(front),
        FrontIs::PanelSlot => None,
        FrontIs::Island => Some(0),
    }
}

/// One frame of the opening or closing: `opacity` 0..=1 and the extra distance (logical px) the panel is lower than its place.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub opacity: f32,
    pub drop_px: f32,
    pub done: bool,
}

/// The frame `elapsed_ms` after an opening (`opening`) or a closing started. With animations off it is over at once.
pub fn frame(elapsed_ms: u32, opening: bool, animate: bool) -> Frame {
    if !animate || elapsed_ms >= ANIM_MS {
        return Frame { opacity: if opening { 1.0 } else { 0.0 }, drop_px: if opening { 0.0 } else { RISE_PX }, done: true };
    }
    // (the dock's spring over the time: it was a cubic ease-out, as quick, but leaving at full speed)
    let e = super::spring::curve(elapsed_ms as f32 / ANIM_MS as f32);
    if opening { Frame { opacity: e, drop_px: RISE_PX * (1.0 - e), done: false } } else { Frame { opacity: 1.0 - e, drop_px: RISE_PX * e, done: false } }
}

// ---------------------------------------------------------------- the few calls into Windows

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMNCRP_DISABLED, DWMWA_EXCLUDED_FROM_PEEK, DWMWA_NCRENDERING_POLICY, DwmSetWindowAttribute};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, DefWindowProcW, GCL_STYLE, GWLP_WNDPROC, GetClassLongPtrW, GetCursorPos, HWND_TOPMOST, IsWindow,
    SET_WINDOW_POS_FLAGS, SW_HIDE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SetClassLongPtrW, SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_NCCALCSIZE, WM_NCDESTROY, WNDPROC,
};

/// Whether any mouse button is down right now.
pub fn any_button_down() -> bool {
    unsafe { [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].into_iter().any(|k| (GetAsyncKeyState(k.0 as i32) as u16 & 0x8000) != 0) }
}

/// The pointer, device px, screen coordinates.
pub fn cursor() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p).ok()? };
    Some((p.x, p.y))
}

/// Whether the window still exists.
pub fn exists(hwnd: isize) -> bool {
    hwnd != 0 && unsafe { IsWindow(Some(HWND(hwnd as *mut _))).as_bool() }
}

/// Distances from a window's outer rectangle to its client area (left, top, right, bottom), from where the client area starts and how
/// big it is. Never negative: a client area that sticks out of its window is a reading gone wrong, not a frame.
pub fn insets_from(window: Rect, client_origin: (i32, i32), client_size: (i32, i32)) -> [i32; 4] {
    [
        (client_origin.0 - window.left).max(0),
        (client_origin.1 - window.top).max(0),
        (window.right - (client_origin.0 + client_size.0)).max(0),
        (window.bottom - (client_origin.1 + client_size.1)).max(0),
    ]
}

/// The outer rectangle that gives a window a client area of exactly `client`.
pub fn outer_for_client(client: Rect, insets: [i32; 4]) -> Rect {
    Rect::new(client.left - insets[0], client.top - insets[1], client.right + insets[2], client.bottom + insets[3])
}

/// How far the window's outer rectangle reaches beyond its client area now, device px (all zero for a window that has no frame, and
/// when the window cannot be asked). The dock's pop-up windows can keep the system's invisible resize frame (the islands' do: 8 px at
/// 100 % left, right and below), and what a panel draws and what its glass covers is the client area, not the window.
pub fn frame_insets(hwnd: isize) -> [i32; 4] {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetWindowRect};
    let h = HWND(hwnd as *mut _);
    let (mut window, mut client, mut origin) = (RECT::default(), RECT::default(), POINT::default());
    unsafe {
        if GetWindowRect(h, &mut window).is_err() || GetClientRect(h, &mut client).is_err() || !ClientToScreen(h, &mut origin).as_bool() {
            return [0; 4];
        }
    }
    let size = (client.right - client.left, client.bottom - client.top);
    if size.0 <= 0 || size.1 <= 0 {
        return [0; 4];
    }
    insets_from(Rect::new(window.left, window.top, window.right, window.bottom), (origin.x, origin.y), size)
}

/// Where the client area starts inside the window's own rectangle (left, top; device px): the first two of [`frame_insets`]. What a
/// DWM thumbnail's destination is measured from (see `rf_win::switcher::thumbs::ThumbSet::with_origin`).
pub fn client_origin_in_window(hwnd: isize) -> (i32, i32) {
    let i = frame_insets(hwnd);
    (i[0], i[1])
}

/// Where the window's client area starts on the screen, device px. `None` for a window that is gone.
pub fn client_origin(hwnd: isize) -> Option<(i32, i32)> {
    let mut origin = POINT::default();
    unsafe { windows::Win32::Graphics::Gdi::ClientToScreen(HWND(hwnd as *mut _), &mut origin) }.as_bool().then_some((origin.x, origin.y))
}

/// Moves and sizes the panel and shows it on top without activating it; the caller then brings it to the front
/// (`crate::window::bring_to_front`) so it gets the keyboard. `r` (device px, screen coordinates) is where the panel's CLIENT area
/// goes, which is what `place` worked out and what is seen: a window rectangle that is `r` itself would put the visible panel
/// inside the invisible frame, 8 px in on three sides, if the window has one.
///
/// A move onto a display of another scale changes the logical size the toolkit lays the panel out in, and the toolkit takes the
/// rectangle Windows suggests for the move: the window's old size times the ratio of the two scales (issue 1842, the 2061 menus).
/// The dock's menus are not islands, so `island_proc` does not put them back; this does, for every window shown through here,
/// and asks the toolkit to read its bounds once more afterwards: a panel that was already open on one display and is moved to
/// another (the clock's, pressed on the other island without closing) kept the logical size of the suggested rectangle and
/// came out 0.8 of its width, its columns squeezed together though its window was the size asked for (issue 1842 again, on
/// 1.2.2; the close-then-open path was fixed by #1850). The re-place is not left to whether `GetDpiForWindow` reports a
/// change: that answers for the window, and the toolkit's own scale is the one the layout follows.
pub fn show_at(hwnd: isize, r: Rect) -> bool {
    place_at(hwnd, r, Some(HWND_TOPMOST), SWP_NOACTIVATE | SWP_SHOWWINDOW)
}

/// Moves and sizes an existing panel without revealing or raising it.
pub fn reposition(hwnd: isize, r: Rect) -> bool {
    place_at(hwnd, r, None, SWP_NOACTIVATE | SWP_NOZORDER)
}

fn place_at(hwnd: isize, r: Rect, after: Option<HWND>, flags: SET_WINDOW_POS_FLAGS) -> bool {
    super::island::remember(hwnd, r);
    let h = HWND(hwnd as *mut _);
    let set = |outer: Rect| unsafe { SetWindowPos(h, after, outer.left, outer.top, outer.width().max(1), outer.height().max(1), flags).is_ok() };
    let placed = set(outer_for_client(r, frame_insets(hwnd)));
    if !placed {
        return false;
    }
    // Placed again, now at the new scale, the window gets the rectangle asked for (its frame measured again at that scale), and
    // the toolkit is asked to read its bounds once more, so the size it lays out in is the one the window now has.
    set(outer_for_client(r, frame_insets(hwnd)));
    // `WM_USER + 11` is the toolkit's own "read your bounds again" (its `WM_GPUI_REPLAY_BOUNDS`, events.rs): it re-reads the
    // client rectangle and tells the app the size again at the scale the window is at now. A plain post, like the toolkit's own
    // replay at the end of a task; a window that is not the toolkit's ignores it.
    const WM_GPUI_REPLAY_BOUNDS: u32 = 0x0400 + 11;
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(Some(h), WM_GPUI_REPLAY_BOUNDS, windows::Win32::Foundation::WPARAM(0), windows::Win32::Foundation::LPARAM(0));
    }
    placed
}

const CS_DROPSHADOW: usize = 0x0002_0000;

static PREVIOUS_PROCS: std::sync::Mutex<Vec<(isize, isize)>> = std::sync::Mutex::new(Vec::new());

fn previous_proc(hwnd: isize) -> Option<isize> {
    PREVIOUS_PROCS.lock().unwrap_or_else(|p| p.into_inner()).iter().find(|(h, _)| *h == hwnd).map(|(_, p)| *p)
}

unsafe extern "system" fn panel_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // Strip GPUI's 8 px invisible resize frame (matching `island::make_popup`) while keeping mouse/keyboard activation.
    if msg == WM_NCCALCSIZE {
        return LRESULT(0);
    }
    let key = hwnd.0 as isize;
    let Some(prev) = previous_proc(key) else {
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    };
    if msg == WM_NCDESTROY {
        PREVIOUS_PROCS.lock().unwrap_or_else(|p| p.into_inner()).retain(|(h, _)| *h != key);
    }
    // SAFETY: `prev` is the procedure `SetWindowLongPtrW(GWLP_WNDPROC)` returned for this window.
    unsafe { CallWindowProcW(std::mem::transmute::<isize, WNDPROC>(prev), hwnd, msg, wp, lp) }
}

/// Aligns a dock panel window with `island::make_popup` (frameless client rect, no class drop shadow, excluded from peek,
/// and DWM non-client rendering disabled on Windows 10) while keeping normal activation enabled. Idempotent.
pub fn prepare_panel_window(hwnd: isize) {
    if hwnd == 0 || !exists(hwnd) {
        return;
    }
    let h = HWND(hwnd as *mut _);
    unsafe {
        let class_style = GetClassLongPtrW(h, GCL_STYLE);
        if class_style & CS_DROPSHADOW != 0 {
            SetClassLongPtrW(h, GCL_STYLE, (class_style & !CS_DROPSHADOW) as isize);
        }
        let first = previous_proc(hwnd).is_none();
        if first {
            let old = SetWindowLongPtrW(h, GWLP_WNDPROC, panel_proc as *const () as usize as isize);
            if old != 0 {
                PREVIOUS_PROCS.lock().unwrap_or_else(|p| p.into_inner()).push((hwnd, old));
            } else {
                log::warn!("dock: cannot install frameless panel procedure on {hwnd:#x}");
            }
        }
        let peek: u32 = 1;
        let _ = DwmSetWindowAttribute(h, DWMWA_EXCLUDED_FROM_PEEK, &peek as *const u32 as *const _, size_of::<u32>() as u32);
        if !crate::osver::system_backdrops() {
            let policy = DWMNCRP_DISABLED.0 as u32;
            let _ = DwmSetWindowAttribute(h, DWMWA_NCRENDERING_POLICY, &policy as *const u32 as *const _, size_of::<u32>() as u32);
        }
        if first {
            let _ = SetWindowPos(h, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
}

/// Gives the foreground to `hwnd` (the window that had it before the panel): this process had it a moment ago, so Windows allows it.
pub fn give_back(hwnd: isize) {
    use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
    if exists(hwnd) {
        unsafe {
            let _ = SetForegroundWindow(HWND(hwnd as *mut _));
        }
    }
}

/// Hides the panel.
pub fn hide(hwnd: isize) {
    unsafe {
        let _ = ShowWindow(HWND(hwnd as *mut _), SW_HIDE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1920x1080 monitor at 100 % with the 48 px Windows taskbar: the left island's glass is 330x48 at (12, 974).
    fn left_glass() -> Rect {
        Rect::from_xywh(12, 1032 - 10 - 48, 330, 48)
    }

    #[test]
    fn a_centred_panel_stands_in_the_middle_of_the_work_area_and_never_leaves_it() {
        let work = Rect::from_xywh(0, 0, 1920, 1040);
        let at_the_left = Rect::from_xywh(200, 300, 642, 600);
        let c = centred_in(at_the_left, work);
        assert_eq!((c.left, c.top, c.width(), c.height()), ((1920 - 642) / 2, 300, 642, 600));
        // a work area that does not start at 0 (a second monitor)
        let second = Rect::from_xywh(1920, 0, 1280, 1000);
        assert_eq!(centred_in(Rect::from_xywh(1930, 100, 642, 500), second).left, 1920 + (1280 - 642) / 2);
        // wider than the room: it keeps its left edge on the work area
        assert_eq!(centred_in(Rect::from_xywh(5, 0, 700, 100), Rect::from_xywh(0, 0, 600, 500)).left, 0);
    }

    #[test]
    fn a_menu_that_never_got_the_foreground_is_put_away_by_its_watch() {
        // the usual case: the menu is in front, nothing is pressed outside
        assert!(!menu_orphaned(false, true, 0));
        assert!(!menu_orphaned(false, true, 60_000), "a menu the user is reading stays as long as they like");
        // a button went down outside its windows: it goes, whoever is in front
        assert!(menu_orphaned(true, true, 100));
        assert!(menu_orphaned(true, false, 100));
        // another program is in front: for a moment that is Windows handing the foreground over
        assert!(!menu_orphaned(false, false, 0));
        assert!(!menu_orphaned(false, false, MENU_FRONT_GRACE_MS - 1));
        // and after it, the menu never got the foreground (or lost it without being told): it goes
        assert!(menu_orphaned(false, false, MENU_FRONT_GRACE_MS));
        assert!(menu_orphaned(false, false, 3_600_000));
    }

    #[test]
    fn a_panel_holds_for_a_programs_menu_and_goes_with_it() {
        let (panel, menu, other) = (10, 20, 30);
        // just asked for: the panel still has the foreground, or nothing has it for a moment
        assert_eq!(menu_hold(panel, panel, 0, 0, false, false, false), HoldStep::Waiting);
        assert_eq!(menu_hold(panel, 0, 0, 400, false, false, false), HoldStep::Waiting);
        assert_eq!(menu_hold(panel, panel, 0, MENU_WAIT_MS - 1, false, false, false), HoldStep::Waiting);
        // no menu came: back to the usual rules (the panel is in front, so it stays open)
        assert_eq!(menu_hold(panel, panel, 0, MENU_WAIT_MS, false, false, false), HoldStep::Over);
        // the program took the foreground for its menu: the panel stays, whatever the time
        assert_eq!(menu_hold(panel, menu, 0, 80, false, false, false), HoldStep::Held(menu));
        assert_eq!(menu_hold(panel, menu, menu, 9_000, false, true, false), HoldStep::Held(menu));
        assert_eq!(menu_hold(panel, menu, menu, 9_000, true, true, false), HoldStep::Held(menu));
        assert_eq!(menu_hold(panel, 0, menu, 200, true, true, false), HoldStep::Held(menu), "between two windows nothing is decided");
        // the menu was up and is gone: the panel goes with it
        assert_eq!(menu_hold(panel, menu, menu, 3_000, true, false, false), HoldStep::MenuDone);
        // a program whose menu is a window of its own is never 'in a menu': it is held until the foreground moves
        assert_eq!(menu_hold(panel, menu, menu, 3_000, false, false, false), HoldStep::Held(menu));
        // the foreground moved on: to the panel again (the user came back), or to another window
        assert_eq!(menu_hold(panel, panel, menu, 3_000, true, false, false), HoldStep::Over);
        assert_eq!(menu_hold(panel, other, menu, 3_000, false, false, false), HoldStep::Over);
        // a program that draws its menu in a window of its own: that window takes the foreground from the hidden one, and the
        // hold follows it; when it goes and a window that is no menu is in front, the hold is over and the panel closes
        let own_menu = 0x77;
        assert_eq!(menu_hold(panel, own_menu, menu, 300, false, false, true), HoldStep::Held(own_menu));
        assert_eq!(menu_hold(panel, own_menu, own_menu, 2_000, false, false, false), HoldStep::Held(own_menu));
        assert_eq!(menu_hold(panel, other, own_menu, 2_500, false, false, false), HoldStep::Over);
        assert_eq!(menu_hold(panel, panel, menu, 300, false, false, true), HoldStep::Over, "the panel itself is no menu of a program");
        // which windows are a menu's: a popup or a tool window without a title bar, never one with a taskbar button
        let (popup, caption, tool, app) = (0x8000_0000u32, 0x00C0_0000u32, 0x80u32, 0x0004_0000u32);
        assert!(menu_like_styles(popup, 0) && menu_like_styles(popup, tool) && menu_like_styles(0, tool));
        assert!(!menu_like_styles(popup | caption, 0), "a title bar: a window, not a menu");
        assert!(!menu_like_styles(0, 0), "an ordinary overlapped window");
        assert!(!menu_like_styles(popup, app), "it asks for a taskbar button");
        assert!(flyout_size(360, 640, 1.) && flyout_size(540, 960, 1.5), "OneDrive's window");
        assert!(!flyout_size(260, 700, 1.) && !flyout_size(420, 320, 1.) && !flyout_size(400, 700, 1.5), "a long or a wide menu");
        // a window that is no window shows no menu
        assert!(!in_menu_mode(0) && !in_menu_mode(0x7FFF_FFF1));
    }

    #[test]
    fn a_panel_sits_eight_pixels_above_the_glass_lined_up_with_its_left_edge() {
        let work = Rect::new(0, 0, 1920, 1032);
        let r = place(left_glass(), (620.0, 680.0), 1.0, Side::Left, work);
        assert_eq!((r.width(), r.height()), (620, 680));
        assert_eq!(r.left, 12, "the island's left edge");
        assert_eq!(r.bottom, left_glass().top - 8, "8 px above the glass");
        assert!(work.covers(&r));
    }

    #[test]
    fn a_panel_of_the_right_island_lines_up_with_its_right_edge() {
        let work = Rect::new(0, 0, 1920, 1032);
        let glass = Rect::from_xywh(1920 - 12 - 280, 974, 280, 48);
        let r = place(glass, (400.0, 500.0), 1.0, Side::Right, work);
        assert_eq!(r.right, glass.right);
        assert_eq!(r.bottom, glass.top - 8);
        assert!(work.covers(&r));
    }

    #[test]
    fn right_edge_panels_open_inward_and_stay_upright() {
        let work = Rect::new(-1920, 0, -80, 1080);
        let top = Rect::new(-70, 12, -12, 180);
        let bottom = Rect::new(-70, 890, -12, 1068);
        let start = place_on_edge(top, (620.0, 680.0), 1.25, Side::Left, work, DockEdge::Right);
        let status = place_on_edge(bottom, (360.0, 400.0), 1.25, Side::Right, work, DockEdge::Right);
        assert_eq!(start, Rect::new(-855, 12, -80, 862));
        assert_eq!(status, Rect::new(-530, 568, -80, 1068));
        assert!(work.covers(&start));
        assert!(work.covers(&status));
    }

    #[test]
    fn a_wide_panel_stands_clear_of_the_taller_middle_island() {
        // issue 2492: the side island is 48 high and the middle one 72 with their bottoms on one line. The Start panel is wide
        // enough to reach over the middle island. Placed from the side island alone its foot sat below the middle island top.
        let work = Rect::new(0, 0, 1920, 1032);
        let left = Rect::from_xywh(12, 974, 330, 48);
        let middle = Rect::from_xywh(620, 950, 680, 72);
        let placed = place(left, (642.0, 720.0), 1.0, Side::Left, work);
        assert!(placed.right > middle.left && placed.bottom > middle.top, "the overlap the issue shows");
        let clear = clear_of_islands(placed, &[middle], 1.0, work, DockEdge::Bottom);
        assert_eq!(clear.bottom, middle.top - 8, "the same gap above the middle island");
        assert_eq!(clear.height(), placed.height(), "it moves up whole");
        assert!(work.covers(&clear));
        // a panel that reaches no other island stays where it was
        let narrow = place(left, (400.0, 500.0), 1.0, Side::Left, work);
        assert_eq!(clear_of_islands(narrow, &[middle], 1.0, work, DockEdge::Bottom), narrow);
        // pushed against the top of the work area it gives up height instead of leaving it
        let tall = place(left, (642.0, 1000.0), 1.0, Side::Left, work);
        let clear = clear_of_islands(tall, &[middle], 1.0, work, DockEdge::Bottom);
        assert_eq!((clear.top, clear.bottom), (work.top, middle.top - 8));
        // the right edge dock is the same picture turned: the middle column reaches further left than the side one
        let work = Rect::new(0, 0, 1840, 1080);
        let top = Rect::from_xywh(1780, 12, 48, 180);
        let middle = Rect::from_xywh(1756, 300, 72, 480);
        let placed = place_on_edge(top, (642.0, 720.0), 1.0, Side::Left, work, DockEdge::Right);
        assert!(placed.bottom > middle.top && placed.right > middle.left, "the overlap turned");
        let clear = clear_of_islands(placed, &[middle], 1.0, work, DockEdge::Right);
        assert_eq!(clear.right, middle.left - 8);
        assert_eq!(clear.width(), placed.width(), "it moves in whole");
        assert!(work.covers(&clear));
    }

    #[test]
    fn at_150_percent_the_numbers_scale_and_round_once_each() {
        // 2880x1620 at 150 %, taskbar 72 px: the glass is 495x72 at (18, 1548 - 15 - 72)
        let work = Rect::new(0, 0, 2880, 1548);
        let glass = Rect::from_xywh(18, 1548 - 15 - 72, 495, 72);
        let r = place(glass, (620.0, 680.0), 1.5, Side::Left, work);
        assert_eq!((r.width(), r.height()), (930, 1020));
        assert_eq!(r.left, 18);
        assert_eq!(r.bottom, glass.top - 12, "8 px * 1.5");
        assert!(work.covers(&r));
    }

    #[test]
    fn on_a_monitor_with_a_negative_origin_the_panel_stays_on_that_monitor() {
        // a primary monitor that is to the left of another: its coordinates are negative
        let work = Rect::new(-2560, -200, 0, 1240);
        let glass = Rect::from_xywh(-2560 + 12, 1240 - 10 - 48, 330, 48);
        let r = place(glass, (620.0, 680.0), 1.0, Side::Left, work);
        assert_eq!(r.left, -2560 + 12);
        assert_eq!(r.bottom, glass.top - 8);
        assert!(work.covers(&r), "{r:?}");
        let right = Rect::from_xywh(-12 - 280, 1240 - 10 - 48, 280, 48);
        let r = place(right, (400.0, 500.0), 1.0, Side::Right, work);
        assert_eq!(r.right, right.right);
        assert!(work.covers(&r), "{r:?}");
    }

    #[test]
    fn a_panel_never_leaves_the_work_area_nor_covers_the_island() {
        let work = Rect::new(0, 0, 800, 600);
        // wider than the screen: narrowed
        let r = place(Rect::from_xywh(12, 520, 300, 48), (1000.0, 300.0), 1.0, Side::Left, work);
        assert_eq!((r.left, r.width()), (0, 800));
        // an island near the right edge with a panel lined up on its left edge would stick out: it is moved in
        let r = place(Rect::from_xywh(600, 520, 190, 48), (400.0, 300.0), 1.0, Side::Left, work);
        assert_eq!(r.right, 800);
        // taller than the room above the island: shortened to it, the gap kept
        let r = place(Rect::from_xywh(12, 520, 300, 48), (400.0, 900.0), 1.0, Side::Left, work);
        assert_eq!(r.top, 0);
        assert_eq!(r.bottom, 512);
        // an island at the very top of the work area leaves no room: a sliver, not a negative size
        let r = place(Rect::from_xywh(12, 2, 300, 48), (400.0, 300.0), 1.0, Side::Left, work);
        assert!(r.width() >= 1 && r.height() >= 1);
    }

    #[test]
    fn the_button_is_a_toggle_and_only_one_panel_is_open() {
        let other = PanelId::CONTROL_CENTRE;
        assert_eq!(toggle(None, PanelId::START), Toggle::Open);
        assert_eq!(toggle(Some(PanelId::START), PanelId::START), Toggle::Close);
        assert_eq!(toggle(Some(other), PanelId::START), Toggle::Switch);
        assert_eq!(toggle(Some(PanelId::START), other), Toggle::Switch);
    }

    #[test]
    fn a_panel_closes_when_another_window_takes_the_foreground_but_not_while_it_is_getting_it() {
        let (panel, other) = (0x100, 0x200);
        // still the old window in front just after opening: not a loss
        assert!(!lost_foreground(panel, other, false, 100));
        // the grace is over and the panel never got the foreground (it was refused): closing it would be a loop of opening and closing
        // nothing; it closes, the next click opens it again
        assert!(lost_foreground(panel, other, false, FOREGROUND_GRACE_MS));
        // it was in front and now another window is: closed at once
        assert!(lost_foreground(panel, other, true, 10));
        // the panel itself, or nobody (between two windows): stays
        assert!(!lost_foreground(panel, panel, true, 5_000));
        assert!(!lost_foreground(panel, 0, true, 5_000));
    }

    #[test]
    fn a_click_outside_is_a_button_going_down_away_from_the_panel_and_its_own_island() {
        let panel = Rect::new(0, 100, 600, 700);
        let island = Rect::new(0, 800, 330, 848);
        let outside = (900, 400);
        assert!(outside_click(false, true, outside, panel, island));
        // held since before (a drag that began elsewhere): not a new press
        assert!(!outside_click(true, true, outside, panel, island));
        assert!(!outside_click(false, false, outside, panel, island));
        // on the panel, or on the island's own button (that click toggles the panel)
        assert!(!outside_click(false, true, (300, 400), panel, island));
        assert!(!outside_click(false, true, (100, 820), panel, island));
        // on another island: outside
        assert!(outside_click(false, true, (1000, 820), panel, island));
    }

    #[test]
    fn the_keyboard_goes_back_only_after_the_user_simply_put_the_panel_away() {
        assert!(CloseCause::Escape.restores_foreground());
        assert!(CloseCause::Button.restores_foreground());
        assert!(CloseCause::WindowClose.restores_foreground());
        for c in [CloseCause::ClickOutside, CloseCause::ForegroundLost, CloseCause::FullScreen, CloseCause::Chosen, CloseCause::LayoutChanged] {
            assert!(!c.restores_foreground(), "{c:?}");
        }
    }

    #[test]
    fn an_island_in_front_is_never_the_window_to_go_back_to() {
        let (prog, island) = (0x10, 0x30);
        assert_eq!(previous_on_open(prog, FrontIs::Other, None), Some(prog), "the user's program is remembered");
        assert_eq!(previous_on_open(0x20, FrontIs::PanelSlot, None), None, "a panel easing out leaves what was remembered");
        // (before: the island was remembered, and Escape handed the keyboard to a window that ignores keys)
        assert_eq!(previous_on_open(island, FrontIs::Island, None), Some(0));
        assert_eq!(restore_to(0, island, 0x20, true), None, "nothing to go back to is nothing");
    }

    #[test]
    fn a_handed_over_window_wins_while_it_is_fresh() {
        let (prog, island) = (0x10, 0x30);
        assert_eq!(previous_on_open(island, FrontIs::Island, Some((prog, 5))), Some(prog));
        assert_eq!(previous_on_open(island, FrontIs::Island, Some((prog, PREVIOUS_HINT_MS))), Some(prog));
        assert_eq!(previous_on_open(island, FrontIs::Island, Some((prog, PREVIOUS_HINT_MS + 1))), Some(0), "a stale hint is ignored");
        assert_eq!(previous_on_open(prog, FrontIs::Other, Some((0, 1))), Some(0), "a hint of 'none' is also an answer");
    }

    #[test]
    fn the_keyboard_goes_back_only_when_nobody_else_took_it() {
        let (prev, panel) = (0x10, 0x20);
        assert_eq!(restore_to(prev, panel, panel, true), Some(prev), "the panel still has it: give it back");
        assert_eq!(restore_to(prev, 0, panel, true), Some(prev), "nobody has it");
        assert_eq!(restore_to(prev, 0x30, panel, true), None, "the user clicked another window");
        assert_eq!(restore_to(prev, panel, panel, false), None, "the old window is gone");
        assert_eq!(restore_to(0, panel, panel, true), None, "there was none");
        assert_eq!(restore_to(panel, panel, panel, true), None, "never to itself");
    }

    #[test]
    fn opening_and_closing_ease_over_120_ms_and_end_on_the_resting_state() {
        let start = frame(0, true, true);
        assert_eq!((start.opacity, start.drop_px, start.done), (0.0, RISE_PX, false));
        let mid = frame(60, true, true);
        assert!(mid.opacity > 0.5 && mid.opacity < 1.0, "ease-out is ahead of linear: {mid:?}");
        assert!(mid.drop_px < RISE_PX / 2.0);
        let end = frame(ANIM_MS, true, true);
        assert_eq!((end.opacity, end.drop_px, end.done), (1.0, 0.0, true));
        // closing is the way back
        let c0 = frame(0, false, true);
        assert_eq!((c0.opacity, c0.drop_px, c0.done), (1.0, 0.0, false));
        let c1 = frame(ANIM_MS + 50, false, true);
        assert_eq!((c1.opacity, c1.drop_px, c1.done), (0.0, RISE_PX, true));
        // monotone
        let mut last = 0.0;
        for t in 0..=ANIM_MS {
            let f = frame(t, true, true);
            assert!(f.opacity >= last);
            last = f.opacity;
        }
    }

    #[test]
    fn with_animations_off_it_is_over_at_once() {
        assert_eq!(frame(0, true, false), Frame { opacity: 1.0, drop_px: 0.0, done: true });
        assert_eq!(frame(0, false, false), Frame { opacity: 0.0, drop_px: RISE_PX, done: true });
    }

    #[test]
    fn a_frame_is_taken_off_the_window_and_put_back_around_the_client_area() {
        // a window at (100, 200) that is 640 x 700 with the system's invisible frame: 8 px left, right and below, none above
        let window = Rect::new(100, 200, 740, 900);
        let insets = insets_from(window, (108, 200), (624, 692));
        assert_eq!(insets, [8, 0, 8, 8]);
        // the client area the panel wants is the rectangle `place` gave: the window is that, grown by the frame
        let want = Rect::new(12, 286, 632, 966);
        let outer = outer_for_client(want, insets);
        assert_eq!(outer, Rect::new(4, 286, 640, 974));
        // and the client area of that window is exactly the wanted one
        assert_eq!(insets_from(outer, (want.left, want.top), (want.width(), want.height())), insets);
        // no frame: nothing changes
        assert_eq!(insets_from(window, (100, 200), (640, 700)), [0; 4]);
        assert_eq!(outer_for_client(want, [0; 4]), want);
        // a reading that puts the client area outside its window is no frame
        assert_eq!(insets_from(window, (90, 190), (700, 800)), [0; 4]);
    }

    /// A REAL WINDOW, never shown, whose own procedure takes the rectangle Windows suggests for a move onto a display of another scale
    /// (the old size times the ratio of the two scales, as the toolkit's does): `show_at` puts it where the dock worked out. A panel
    /// that was already open on a 125 % display and is moved to a 100 % one came out squeezed sideways anyway (issue 1842).
    #[test]
    fn a_panel_moved_to_a_display_of_another_scale_keeps_the_rectangle_it_was_asked_for() {
        use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_WNDPROC, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowLongPtrW, WINDOW_EX_STYLE, WM_DPICHANGED, WS_CAPTION,
            WS_CLIPCHILDREN,
        };
        use windows::core::w;

        /// What a window's own procedure does with `WM_DPICHANGED`: take the suggested rectangle.
        unsafe extern "system" fn takes_the_suggestion(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            if msg == WM_DPICHANGED {
                let suggested = unsafe { *(lp.0 as *const RECT) };
                unsafe { SetWindowPos(hwnd, None, suggested.left, suggested.top, suggested.right - suggested.left, suggested.bottom - suggested.top, SWP_NOZORDER | SWP_NOACTIVATE) }
                    .expect("taken");
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }

        let h = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WS_CAPTION | WS_CLIPCHILDREN, 300, 200, 425, 730, None, None, None, None) }.expect("a hidden window");
        let key = h.0 as isize;
        let before = unsafe { SetWindowLongPtrW(h, GWLP_WNDPROC, takes_the_suggestion as *const () as isize) };
        assert_ne!(before, 0, "the window had a procedure of its own to ask");
        // a panel's window has no frame (`island::make_popup` in the app): its client area is its whole window, so what
        // `show_at` asks for is what `rect` reads back
        crate::dock::island::make_popup(key).expect("the window exists");
        // the clock panel opened on a 125 % display: 340 logical px there is 425 device px across, 584 there is 730
        let on_primary = Rect::from_xywh(1800, 700, 425, 730);
        assert!(show_at(key, on_primary), "the window was shown where it was asked");
        assert_eq!(crate::dock::island::rect(key), Some(on_primary));
        // the same panel moved to a 100 % display while it stays open: the dock asks for 340 x 584 there, and the move makes Windows
        // suggest the old rectangle scaled by 96/120 (340 x 584, the first issue's numbers): the window keeps what it was asked for
        let on_secondary = Rect::from_xywh(3000, 400, 340, 584);
        assert!(show_at(key, on_secondary), "the window was shown where it was asked");
        assert_eq!(crate::dock::island::rect(key), Some(on_secondary), "the panel keeps the rectangle its columns were laid out for");
        unsafe { DestroyWindow(h) }.expect("destroyed");
    }

    #[test]
    fn a_window_that_is_not_there_is_left_alone() {
        assert_eq!(frame_insets(0), [0; 4]);
        assert!(!exists(0));
        assert!(!show_at(0, Rect::from_xywh(0, 0, 10, 10)));
        prepare_panel_window(0);
        hide(0);
        give_back(0);
    }
}
