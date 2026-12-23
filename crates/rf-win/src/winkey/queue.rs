//! What the hook callback tells the interface thread, and the queue it goes through. The callback must not block, allocate or take a
//! lock, so the queue is a ring of atomics with one writer (the hook thread) and one reader (the dispatcher thread): a post is a few
//! atomic stores, and when the ring is full the post is dropped and a flag says so (the reader then tells the interface that the
//! layer lost track, which closes the switcher).

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use super::machine::Combo;
use crate::shellhost::input_panel::View;
use crate::switcher::chord::{Dir, Effect, Scope};

/// What the callback posts. Plain `Copy` data that fits in one atomic slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Posted {
    /// A clean tap of the Windows key ended: toggle the Start panel.
    StartTap,
    /// An effect of the Alt+Tab chord. `seq` numbers the openings: an `Open` carries the number of the opening it starts, the other
    /// effects the number of the opening they belong to.
    Chord { effect: Effect, seq: u16 },
    /// The layer lost track of the chord (it stood down or was switched off in the middle of one, the hook was installed again, or
    /// the queue overflowed): the switcher, if one is open, is to be closed.
    Lost,
    /// A chord of ours (Win+E, Win+D, Win+R, Win+I, Win+Shift+S) was pressed and its key was taken.
    WinCombo(Combo),
    /// A key of the clipboard panel's list was pressed while it is open and was taken.
    ClipKey(ClipKey),
    /// Delivery from an earlier opening must never choose an emoji in a new one.
    EmojiKey { key: EmojiKey, session: u16 },
    /// Ctrl+Shift+Esc was pressed while the interface wants it (`Shared::task_manager_on`) and its Esc was taken: open the task manager.
    TaskManager,
}

/// Only an open Emoji session takes text. Layout lookup and decoding belong to its worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmojiKey {
    Nav(ClipKey),
    BackTab,
    Backspace,
    Text { vk: u8, scan: u16, extended: bool, shift: bool, altgr: bool, caps: bool, num: bool },
}

/// Shared navigation keys. Left, Right and Tab are for Emoji, Delete is for Clipboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipKey {
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Enter,
    Esc,
    Delete,
    Left,
    Right,
    Tab,
}

impl ClipKey {
    pub const ALL: [ClipKey; 12] = [
        ClipKey::Up,
        ClipKey::Down,
        ClipKey::Home,
        ClipKey::End,
        ClipKey::PageUp,
        ClipKey::PageDown,
        ClipKey::Enter,
        ClipKey::Esc,
        ClipKey::Delete,
        ClipKey::Left,
        ClipKey::Right,
        ClipKey::Tab,
    ];

    /// The key's place in [`ClipKey::ALL`].
    pub const fn index(self) -> usize {
        self as usize
    }

    /// The virtual-key code of the key.
    pub const fn vk(self) -> u32 {
        match self {
            ClipKey::Up => 0x26,
            ClipKey::Down => 0x28,
            ClipKey::Home => 0x24,
            ClipKey::End => 0x23,
            ClipKey::PageUp => 0x21,
            ClipKey::PageDown => 0x22,
            ClipKey::Enter => 0x0D,
            ClipKey::Esc => 0x1B,
            ClipKey::Delete => 0x2E,
            ClipKey::Left => 0x25,
            ClipKey::Right => 0x27,
            ClipKey::Tab => 0x09,
        }
    }

    pub fn from_vk(vk: u32) -> Option<ClipKey> {
        ClipKey::ALL.into_iter().find(|k| k.vk() == vk)
    }

    /// Holding the key repeats the move (a list is walked that way), but never Enter, Esc or Delete.
    pub const fn repeats(self) -> bool {
        !matches!(self, ClipKey::Enter | ClipKey::Esc | ClipKey::Delete | ClipKey::Tab)
    }
}

const CODE_START: u32 = 1;
const CODE_LOST: u32 = 2;
const CODE_COMBO_EXPLORER: u32 = 3;
const CODE_COMBO_DESKTOP: u32 = 4;
const CODE_COMBO_SNIP: u32 = 5;
/// Win+1 .. Win+9: this and the eight after it.
const CODE_COMBO_APP: u32 = 6;
const CODE_COMBO_EMOJI: u32 = 15;
const CODE_COMBO_CLIPBOARD: u32 = 16;
/// Win+R: Windows' Run dialog (issue 1075).
const CODE_COMBO_RUN: u32 = 17;
const CODE_COMBO_LAYOUT: u32 = 18;
/// Win+I: Windows Settings (issue 2279).
const CODE_COMBO_SETTINGS: u32 = 19;
/// Win+X: the system tools menu.
const CODE_COMBO_SYSTEM_MENU: u32 = 20;
const CODE_CHORD: u32 = 0x20;
/// Navigation key codes start above the switcher chords. The high half carries the emoji session.
const CODE_CLIP: u32 = 0x40;
const CODE_EMOJI_KEY: u32 = 0x50;
/// Win+S or Win+Q: the dock's search.
const CODE_COMBO_SEARCH: u32 = 21;
// (Win+0, the tenth app: the digits' own codes 6..=14 are full; issue 2701)
const CODE_COMBO_APP_TEN: u32 = 22;
// (Win+Tab with no Explorer, issue 2731)
const CODE_COMBO_TASK_VIEW: u32 = 23;
/// Win+A and Win+N: the dock's control centre and notification panel.
const CODE_COMBO_CONTROL_CENTRE: u32 = 24;
const CODE_COMBO_NOTIFICATIONS: u32 = 25;
/// Ctrl+Shift+Esc: the task manager (below the chord codes, which start at 0x20).
const CODE_TASK_MANAGER: u32 = 26;

fn effect_code(e: Effect) -> u32 {
    match e {
        Effect::Open { scope, backwards } => u32::from(scope == Scope::ThisApp) | (u32::from(backwards) << 1),
        Effect::Step { backwards } => 4 + u32::from(backwards),
        Effect::Move(Dir::Left) => 6,
        Effect::Move(Dir::Right) => 7,
        Effect::Move(Dir::Up) => 8,
        Effect::Move(Dir::Down) => 9,
        Effect::Choose => 10,
        Effect::Cancel => 11,
        Effect::Close => 12,
    }
}

fn effect_of(code: u32) -> Option<Effect> {
    Some(match code {
        0..=3 => Effect::Open { scope: if code & 1 == 0 { Scope::AllWindows } else { Scope::ThisApp }, backwards: code & 2 != 0 },
        4 => Effect::Step { backwards: false },
        5 => Effect::Step { backwards: true },
        6 => Effect::Move(Dir::Left),
        7 => Effect::Move(Dir::Right),
        8 => Effect::Move(Dir::Up),
        9 => Effect::Move(Dir::Down),
        10 => Effect::Choose,
        11 => Effect::Cancel,
        12 => Effect::Close,
        _ => return None,
    })
}

impl Posted {
    pub fn encode(self) -> u64 {
        let code = match self {
            Posted::StartTap => CODE_START,
            Posted::Lost => CODE_LOST,
            Posted::WinCombo(Combo::Explorer) => CODE_COMBO_EXPLORER,
            Posted::WinCombo(Combo::Desktop) => CODE_COMBO_DESKTOP,
            Posted::WinCombo(Combo::Run) => CODE_COMBO_RUN,
            Posted::WinCombo(Combo::Snip) => CODE_COMBO_SNIP,
            Posted::WinCombo(Combo::InputPanel(View::Emoji)) => CODE_COMBO_EMOJI,
            Posted::WinCombo(Combo::InputPanel(View::Clipboard)) => CODE_COMBO_CLIPBOARD,
            Posted::WinCombo(Combo::App(n)) if n >= 9 => CODE_COMBO_APP_TEN,
            Posted::WinCombo(Combo::App(n)) => CODE_COMBO_APP + u32::from(n),
            Posted::WinCombo(Combo::NextLayout) => CODE_COMBO_LAYOUT,
            Posted::WinCombo(Combo::Settings) => CODE_COMBO_SETTINGS,
            Posted::WinCombo(Combo::SystemMenu) => CODE_COMBO_SYSTEM_MENU,
            Posted::WinCombo(Combo::Search) => CODE_COMBO_SEARCH,
            Posted::WinCombo(Combo::TaskView) => CODE_COMBO_TASK_VIEW,
            Posted::WinCombo(Combo::ControlCentre) => CODE_COMBO_CONTROL_CENTRE,
            Posted::WinCombo(Combo::Notifications) => CODE_COMBO_NOTIFICATIONS,
            Posted::ClipKey(k) => CODE_CLIP + k.index() as u32,
            Posted::EmojiKey { key, session } => {
                let tag = u64::from(session) << 16;
                return tag | match key {
                    EmojiKey::Nav(k) => u64::from(CODE_EMOJI_KEY) + k.index() as u64,
                    EmojiKey::BackTab => 0x60,
                    EmojiKey::Backspace => 0x61,
                    EmojiKey::Text { vk, scan, extended, shift, altgr, caps, num } => {
                        0x62 | (u64::from(vk) << 32) | (u64::from(scan) << 40)
                            | ((extended as u64) << 56) | ((shift as u64) << 57) | ((altgr as u64) << 58)
                            | ((caps as u64) << 59) | ((num as u64) << 60)
                    }
                };
            }
            Posted::TaskManager => CODE_TASK_MANAGER,
            Posted::Chord { effect, seq } => (u32::from(seq) << 16) | (CODE_CHORD + effect_code(effect)),
        };
        u64::from(code)
    }

    pub fn decode(bits: u64) -> Option<Posted> {
        let v = bits as u32;
        let emoji = |key| Some(Posted::EmojiKey { key, session: (v >> 16) as u16 });
        match v & 0xFFFF {
            CODE_START => Some(Posted::StartTap),
            CODE_LOST => Some(Posted::Lost),
            CODE_COMBO_EXPLORER => Some(Posted::WinCombo(Combo::Explorer)),
            CODE_COMBO_DESKTOP => Some(Posted::WinCombo(Combo::Desktop)),
            CODE_COMBO_RUN => Some(Posted::WinCombo(Combo::Run)),
            CODE_COMBO_LAYOUT => Some(Posted::WinCombo(Combo::NextLayout)),
            CODE_COMBO_SETTINGS => Some(Posted::WinCombo(Combo::Settings)),
            CODE_COMBO_SYSTEM_MENU => Some(Posted::WinCombo(Combo::SystemMenu)),
            CODE_COMBO_SNIP => Some(Posted::WinCombo(Combo::Snip)),
            CODE_COMBO_EMOJI => Some(Posted::WinCombo(Combo::InputPanel(View::Emoji))),
            CODE_COMBO_CLIPBOARD => Some(Posted::WinCombo(Combo::InputPanel(View::Clipboard))),
            CODE_COMBO_SEARCH => Some(Posted::WinCombo(Combo::Search)),
            CODE_COMBO_APP_TEN => Some(Posted::WinCombo(Combo::App(9))),
            CODE_COMBO_TASK_VIEW => Some(Posted::WinCombo(Combo::TaskView)),
            CODE_COMBO_CONTROL_CENTRE => Some(Posted::WinCombo(Combo::ControlCentre)),
            CODE_COMBO_NOTIFICATIONS => Some(Posted::WinCombo(Combo::Notifications)),
            CODE_TASK_MANAGER => Some(Posted::TaskManager),
            c @ CODE_COMBO_APP..=14 => Some(Posted::WinCombo(Combo::App((c - CODE_COMBO_APP) as u8))),
            c @ CODE_EMOJI_KEY..=0x5B => emoji(EmojiKey::Nav(ClipKey::ALL[(c - CODE_EMOJI_KEY) as usize])),
            0x60 => emoji(EmojiKey::BackTab),
            0x61 => emoji(EmojiKey::Backspace),
            0x62 => emoji(EmojiKey::Text {
                vk: (bits >> 32) as u8, scan: (bits >> 40) as u16, extended: bits & (1 << 56) != 0,
                shift: bits & (1 << 57) != 0, altgr: bits & (1 << 58) != 0,
                caps: bits & (1 << 59) != 0, num: bits & (1 << 60) != 0,
            }),
            c @ CODE_CLIP..=0x4B => Some(Posted::ClipKey(ClipKey::ALL[(c - CODE_CLIP) as usize])),
            c if c >= CODE_CHORD => effect_of(c - CODE_CHORD).map(|effect| Posted::Chord { effect, seq: (v >> 16) as u16 }),
            _ => None,
        }
    }
}

/// The ring's size. A chord and a few taps never come near it; it exists so that a reader that is stuck cannot make the writer wait.
pub const CAPACITY: usize = 64;

// Bit 63 travels with a panel press so a rejected post can never send a Start mask.
const MASK_START: u64 = 1 << 63;

pub struct Queue {
    slots: [AtomicU64; CAPACITY],
    /// Written by the hook thread only.
    head: AtomicUsize,
    /// Written by the dispatcher thread only.
    tail: AtomicUsize,
    /// A post was dropped because the ring was full.
    lost: AtomicBool,
}

impl Queue {
    pub fn new() -> Queue {
        Queue { slots: std::array::from_fn(|_| AtomicU64::new(0)), head: AtomicUsize::new(0), tail: AtomicUsize::new(0), lost: AtomicBool::new(false) }
    }

    /// The writer's side. Never blocks and never allocates: a full ring drops the post and raises the `lost` flag.
    pub fn push(&self, p: Posted) -> bool {
        self.push_with_mask(p, false)
    }

    pub(super) fn push_with_mask(&self, p: Posted, mask: bool) -> bool {
        let head = self.head.load(Ordering::Relaxed);
        if head.wrapping_sub(self.tail.load(Ordering::Acquire)) >= CAPACITY {
            self.lost.store(true, Ordering::Release);
            return false;
        }
        self.slots[head % CAPACITY].store(p.encode() | if mask { MASK_START } else { 0 }, Ordering::Relaxed);
        self.head.store(head.wrapping_add(1), Ordering::Release);
        true
    }

    /// The reader's side: the oldest post, if any.
    pub fn pop(&self) -> Option<Posted> {
        self.pop_with_mask().map(|(post, _)| post)
    }

    pub(super) fn pop_with_mask(&self) -> Option<(Posted, bool)> {
        let tail = self.tail.load(Ordering::Relaxed);
        if tail == self.head.load(Ordering::Acquire) {
            return None;
        }
        // Once delivered, a text snapshot should not linger until the next trip around the ring.
        let v = self.slots[tail % CAPACITY].swap(0, Ordering::Relaxed);
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
        Posted::decode(v & !MASK_START).map(|post| (post, v & MASK_START != 0))
    }

    /// Whether a post was dropped since the last call (and forgets it).
    pub fn take_lost(&self) -> bool {
        self.lost.swap(false, Ordering::AcqRel)
    }
}

impl Default for Queue {
    fn default() -> Self {
        Queue::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_and_navigation_share_one_ordered_ring() {
        let queue = Queue::new();
        let keys = [EmojiKey::Text { vk: 0xe2, scan: 0x1234, extended: true, shift: false, altgr: true, caps: true, num: false },
            EmojiKey::BackTab, EmojiKey::Backspace, EmojiKey::Nav(ClipKey::Enter)];
        for key in keys {
            assert!(queue.push(Posted::EmojiKey { key, session: 65535 }));
        }
        for key in keys {
            assert_eq!(queue.pop(), Some(Posted::EmojiKey { key, session: 65535 }));
        }
    }

    #[test]
    fn win_and_a_digit_goes_through_the_queue_as_that_digit() {
        for n in 0..10u8 {
            let p = Posted::WinCombo(Combo::App(n));
            assert_eq!(Posted::decode(p.encode()), Some(p));
        }
        assert!(Posted::WinCombo(Combo::App(8)).encode() < u64::from(CODE_CHORD), "the digits stay below the chords' codes");
    }

    #[test]
    fn every_clip_key_survives_the_trip_and_stays_clear_of_the_chord_codes() {
        for k in ClipKey::ALL {
            let p = Posted::ClipKey(k);
            assert_eq!(Posted::decode(p.encode()), Some(p));
            assert_eq!(ClipKey::from_vk(k.vk()), Some(k));
            let panel = Posted::EmojiKey { key: EmojiKey::Nav(k), session: 65535 };
            assert_eq!(Posted::decode(panel.encode()), Some(panel));
        }
        assert_eq!(ClipKey::from_vk(0x41), None);
    }

    #[test]
    fn the_task_manager_post_survives_the_trip_and_stays_clear_of_the_chord_codes() {
        assert_eq!(Posted::decode(Posted::TaskManager.encode()), Some(Posted::TaskManager));
        assert!(Posted::TaskManager.encode() < u64::from(CODE_CHORD));
    }

    fn every_effect() -> Vec<Effect> {
        let mut v = vec![Effect::Choose, Effect::Cancel, Effect::Close];
        for scope in [Scope::AllWindows, Scope::ThisApp] {
            for backwards in [false, true] {
                v.push(Effect::Open { scope, backwards });
            }
        }
        for backwards in [false, true] {
            v.push(Effect::Step { backwards });
        }
        for d in [Dir::Left, Dir::Right, Dir::Up, Dir::Down] {
            v.push(Effect::Move(d));
        }
        v
    }

    #[test]
    fn every_post_survives_the_trip_through_one_u32() {
        assert_eq!(Posted::decode(Posted::StartTap.encode()), Some(Posted::StartTap));
        assert_eq!(Posted::decode(Posted::Lost.encode()), Some(Posted::Lost));
        assert_eq!(Posted::decode(Posted::WinCombo(Combo::Explorer).encode()), Some(Posted::WinCombo(Combo::Explorer)));
        assert_eq!(Posted::decode(Posted::WinCombo(Combo::Desktop).encode()), Some(Posted::WinCombo(Combo::Desktop)));
        assert_eq!(Posted::decode(Posted::WinCombo(Combo::Run).encode()), Some(Posted::WinCombo(Combo::Run)));
        assert!(Posted::WinCombo(Combo::Run).encode() < u64::from(CODE_CHORD), "Run stays below the chords' codes");
        assert_eq!(Posted::decode(Posted::WinCombo(Combo::Snip).encode()), Some(Posted::WinCombo(Combo::Snip)));
        assert_eq!(Posted::decode(Posted::WinCombo(Combo::NextLayout).encode()), Some(Posted::WinCombo(Combo::NextLayout)));
        assert!(Posted::WinCombo(Combo::NextLayout).encode() < u64::from(CODE_CHORD), "the layout key stays below the chords' codes");
        assert_eq!(Posted::decode(Posted::WinCombo(Combo::Settings).encode()), Some(Posted::WinCombo(Combo::Settings)));
        assert!(Posted::WinCombo(Combo::Settings).encode() < u64::from(CODE_CHORD), "Win+I stays below the chords' codes");
        for view in [View::Emoji, View::Clipboard] {
            let p = Posted::WinCombo(Combo::InputPanel(view));
            assert_eq!(Posted::decode(p.encode()), Some(p));
        }
        for effect in every_effect() {
            for seq in [0u16, 1, 2, 40_000, u16::MAX] {
                let p = Posted::Chord { effect, seq };
                assert_eq!(Posted::decode(p.encode()), Some(p), "{p:?}");
            }
        }
        assert_eq!(Posted::decode(0), None);
        assert_eq!(Posted::decode(0x3F), None, "a code nothing posts");
    }

    #[test]
    fn posts_come_out_in_the_order_they_went_in_and_the_ring_wraps() {
        let q = Queue::new();
        assert_eq!(q.pop(), None);
        for round in 0..5u16 {
            for i in 0..40u16 {
                q.push(Posted::Chord { effect: Effect::Step { backwards: false }, seq: round * 100 + i });
            }
            for i in 0..40u16 {
                assert_eq!(q.pop(), Some(Posted::Chord { effect: Effect::Step { backwards: false }, seq: round * 100 + i }));
            }
            assert_eq!(q.pop(), None);
        }
        assert!(!q.take_lost());
    }

    #[test]
    fn a_full_ring_drops_the_post_raises_the_flag_and_never_blocks() {
        let q = Queue::new();
        for _ in 0..CAPACITY {
            q.push(Posted::StartTap);
        }
        assert!(!q.take_lost());
        q.push(Posted::StartTap); // the 65th: dropped
        assert!(q.take_lost());
        assert!(!q.take_lost(), "the flag is read once");
        let mut n = 0;
        while q.pop().is_some() {
            n += 1;
        }
        assert_eq!(n, CAPACITY);
        // room again
        q.push(Posted::Lost);
        assert_eq!(q.pop(), Some(Posted::Lost));
    }

    #[test]
    fn one_writer_thread_and_one_reader_thread_lose_nothing() {
        use std::sync::Arc;
        let q = Arc::new(Queue::new());
        let w = q.clone();
        let total = 5_000u16;
        let writer = std::thread::spawn(move || {
            let mut sent = 0u16;
            while sent < total {
                // (the writer never waits for the reader; it retries only because this test wants every post delivered)
                w.push(Posted::Chord { effect: Effect::Choose, seq: sent });
                if w.take_lost() {
                    std::thread::yield_now();
                    continue;
                }
                sent += 1;
            }
        });
        let mut next = 0u16;
        while next < total {
            match q.pop() {
                Some(Posted::Chord { seq, .. }) => {
                    assert_eq!(seq, next, "in order, none twice");
                    next += 1;
                }
                Some(_) => unreachable!(),
                None => std::thread::yield_now(),
            }
        }
        writer.join().unwrap();
    }
}
