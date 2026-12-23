//! What the hook thread and the interface thread share: a handful of atomics. The hook callback reads and writes ONLY these (and its
//! own fields): no lock, no allocation, nothing that can wait. Everything the interface thread wants the hook to know goes in here
//! (the settings, the heartbeat, "a full-screen program is in front", "the switcher closed"); everything the hook wants the
//! interface to know goes out through the queue (`queue.rs`) or is read back from here (`believed`, `mask_failures`).
//!
//! FAIL OPEN. The interface thread stamps the heartbeat every [`HEARTBEAT_EVERY_MS`]. When the stamp is older than
//! [`STALE_AFTER_MS`] (four missed beats: the interface is stuck, busy or gone) - or has never been made - the layer passes EVERY
//! key and swallows nothing, so a stuck rustyfiles can never take Alt+Tab or the Windows key away. The same happens while a
//! full-screen program is in front (the dock's own full-screen test, stamped with the heartbeat): our panels do not open above one,
//! so a swallowed key would do nothing at all.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::Thread;
use std::time::Instant;

use super::queue::{Posted, Queue};

/// How often the interface thread stamps the heartbeat.
pub const HEARTBEAT_EVERY_MS: u64 = 250;
/// A heartbeat older than this means the interface is not there: the layer fails open.
pub const STALE_AFTER_MS: u64 = 1_000;
/// How long the clipboard panel's keys stay ours after the last beat or opening: a few beats, so that a stalled interface lets go of
/// the arrows and Enter by itself.
pub const CLIP_LEASE_MS: u64 = 1_000;

/// The shortcut permission and the visible tab are independent. History alone
/// can open a panel where the user explicitly selects Emoji.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelMode {
    Search,
    Browse,
    Clipboard,
}

const DEADLINE: u64 = (1 << 46) - 1;

/// Milliseconds since the layer's clock started. Real, or set by hand in tests.
pub struct Clock {
    epoch: Instant,
    manual: Option<AtomicU64>,
}

impl Clock {
    pub fn real() -> Clock {
        Clock { epoch: Instant::now(), manual: None }
    }

    /// A clock that only moves when [`Clock::set`] says so (for tests).
    pub fn manual() -> Clock {
        Clock { epoch: Instant::now(), manual: Some(AtomicU64::new(0)) }
    }

    pub fn now_ms(&self) -> u64 {
        match &self.manual {
            Some(m) => m.load(Ordering::Relaxed),
            None => self.epoch.elapsed().as_millis() as u64,
        }
    }

    /// Sets a manual clock (does nothing to a real one).
    pub fn set(&self, ms: u64) {
        if let Some(m) = &self.manual {
            m.store(ms, Ordering::Relaxed);
        }
    }
}

/// The keys whose state the layer keeps a belief about, and which the heartbeat compares with the keyboard's own state: a
/// disagreement that lasts means the hook is no longer being called (see `service.rs`). Tab is NOT among them: a Tab the hook
/// swallows may or may not show in the keyboard's state (not run here), and a comparison that fails during Alt+Tab would reinstall the
/// hook in the middle of a chord. Alt and the Windows keys are never swallowed, so their state is the same either way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tracked {
    /// Either Windows key.
    pub win: bool,
    /// Either Alt key.
    pub alt: bool,
}

impl Tracked {
    pub const fn bits(self) -> u8 {
        (self.win as u8) | ((self.alt as u8) << 1)
    }

    pub const fn from_bits(b: u8) -> Tracked {
        Tracked { win: b & 1 != 0, alt: b & 2 != 0 }
    }
}

/// "The switcher is gone" (the interface to the hook): which opening it was, and whether the chord should give up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reset {
    pub seq: u16,
    /// The switcher could not be opened: stop swallowing Alt+Tab until Alt is released.
    pub give_up: bool,
}

pub struct Shared {
    clock: Arc<Clock>,
    win_on: AtomicBool,
    alt_on: AtomicBool,
    /// Win+E and Win+D are ours (set by the interface: only while no Explorer is the shell).
    combos_on: AtomicBool,
    /// Win+E alone is ours, beside Explorer too: rustyfiles is the default file manager, and Windows' newer Win+E starts Explorer
    /// directly without asking the registry (issue 44). The Windows key itself is left to Windows.
    win_e_on: AtomicBool,
    emoji_on: AtomicBool,
    history_on: AtomicBool,
    panel_failures: AtomicU8,
    delivery_failed: AtomicBool,
    /// Win+1 .. Win+9 are ours: the dock runs and stands in for Windows' taskbar, beside Explorer too (issue 91).
    digits_on: AtomicBool,
    /// Win+S and Win+Q are ours: they open the dock's search instead of Windows' (a setting, off unless asked for).
    search_on: AtomicBool,
    /// Win+A (bit 0) and Win+N (bit 1) are ours: they open the dock's control centre and notifications instead of Windows' Quick
    /// Settings and notification panel, which Explorer answers beside the dock.
    panels_on: AtomicU8,
    /// The low 48 bits hold the panel deadline in ms (zero when closed). The high 16 bits
    /// distinguish an emoji session from the clipboard list, whose lease the heartbeat renews.
    clip_until: AtomicU64,
    /// Ctrl+Shift+Esc is ours: it opens the HyperTask add-on instead of Windows' Task Manager (a setting, off unless asked for).
    task_manager_on: AtomicBool,
    /// Alt+` (the key above Tab) is left to the program in front: it does not open the switcher (a setting, off unless asked for;
    /// issue 4712). An open switcher still steps with it.
    grave_left: AtomicBool,
    log_only: AtomicBool,
    fullscreen: AtomicBool,
    /// A remote-desktop client is in front (issue 4182): Alt+Tab and the Windows key are the remote computer's.
    remote: AtomicBool,
    /// The clock's reading at the last heartbeat, plus one (0: never stamped).
    heartbeat: AtomicU64,
    /// A [`Reset`] from the interface, packed: `seq << 1 | give_up`; 0: none.
    chord_reset: AtomicU32,
    /// Counts the openings of the switcher, across hook installations.
    open_seq: AtomicU32,
    /// What the hook last saw of the tracked keys that reached the system.
    believed: AtomicU8,
    /// Set when the interface closes a held chord after seeing Alt up on the keyboard: the callback clears its held Alt flags on its next event.
    forget_alt: AtomicBool,
    /// The chord is open as a HELD one (the layer believes Alt is down and a switcher is up): written by the callback after each
    /// event, read at the beats, which compare it with the keyboard's own state of Alt.
    chord_held: AtomicBool,
    /// Masks the system refused (the key could not be sent).
    mask_failed: AtomicU32,
    /// How many events the layer's own hook has been called for, across the layer's lifetime: counted by the callback, read against
    /// the canary's count at the beats (a count that only grows; see `service.rs`'s fourth check).
    hook_events: AtomicU64,
    queue: Queue,
    /// The thread that reads the queue; woken by every post.
    waker: OnceLock<Thread>,
}

impl Shared {
    pub fn new(clock: Arc<Clock>, log_only: bool) -> Shared {
        Shared {
            clock,
            win_on: AtomicBool::new(false),
            alt_on: AtomicBool::new(false),
            combos_on: AtomicBool::new(false),
            win_e_on: AtomicBool::new(false),
            emoji_on: AtomicBool::new(false),
            history_on: AtomicBool::new(false),
            panel_failures: AtomicU8::new(0),
            delivery_failed: AtomicBool::new(false),
            digits_on: AtomicBool::new(false),
            search_on: AtomicBool::new(false),
            panels_on: AtomicU8::new(0),
            task_manager_on: AtomicBool::new(false),
            grave_left: AtomicBool::new(false),
            clip_until: AtomicU64::new(0),
            log_only: AtomicBool::new(log_only),
            fullscreen: AtomicBool::new(false),
            remote: AtomicBool::new(false),
            heartbeat: AtomicU64::new(0),
            chord_reset: AtomicU32::new(0),
            open_seq: AtomicU32::new(0),
            believed: AtomicU8::new(0),
            forget_alt: AtomicBool::new(false),
            chord_held: AtomicBool::new(false),
            mask_failed: AtomicU32::new(0),
            hook_events: AtomicU64::new(0),
            queue: Queue::new(),
            waker: OnceLock::new(),
        }
    }

    pub fn clock(&self) -> &Arc<Clock> {
        &self.clock
    }

    // ---- the interface thread's side

    pub fn set_wanted(&self, win_key: bool, own_switcher: bool) {
        self.win_on.store(win_key, Ordering::Relaxed);
        self.alt_on.store(own_switcher, Ordering::Relaxed);
    }

    /// Win+E and Win+D are to be taken (they need `win_on` as well).
    pub fn set_combos(&self, on: bool) {
        self.combos_on.store(on, Ordering::Relaxed);
    }

    /// Win+E alone is to be taken ([`Shared::win_e_on`]); it needs no other switch.
    pub fn set_win_e(&self, on: bool) {
        self.win_e_on.store(on, Ordering::Relaxed);
    }

    pub fn set_waker(&self, t: Thread) {
        let _ = self.waker.set(t);
    }

    /// The interface thread is alive: stamps the heartbeat and tells the layer whether a full-screen program is in front.
    pub fn beat(&self, fullscreen: bool) {
        self.fullscreen.store(fullscreen, Ordering::Relaxed);
        self.heartbeat.store(self.clock.now_ms().saturating_add(1), Ordering::Release);
        // (the panel's keys are leased from beat to beat: written by the interface thread only, like the open and the close)
        // Emoji renews only from its visible window guard. An expired session stays expired.
        let route = self.clip_until.load(Ordering::Relaxed);
        if route != 0 && route >> 48 == 0 {
            self.set_clip_open(true, self.clock.now_ms().saturating_add(CLIP_LEASE_MS));
        }
    }

    /// The switcher closed by itself (a card was chosen, Escape, a click, the foreground was lost): the chord of that opening is over.
    pub fn chord_closed(&self, seq: u16) {
        self.chord_reset.store(u32::from(seq) << 1, Ordering::Release);
    }

    /// The switcher could not be opened: the chord of that opening is given up at once, and Alt+Tab goes to Windows until Alt is
    /// released.
    pub fn give_up(&self, seq: u16) {
        self.chord_reset.store((u32::from(seq) << 1) | 1, Ordering::Release);
    }

    /// Ends the chord of the latest opening from the interface side, without waiting for a key event or for the switcher to say so
    /// (the layer notices at its next event). Used when the keyboard shows Alt up while the chord believes it is held.
    pub fn close_current_chord(&self) {
        let n = self.open_seq.load(Ordering::Relaxed);
        self.chord_held.store(false, Ordering::Relaxed);
        self.believed.fetch_and(!2, Ordering::Relaxed);
        self.forget_alt.store(true, Ordering::Release);
        self.chord_closed(((n & 0xFFFF) as u16).max(1));
    }

    /// Whether the chord is open as a held one, as the callback last left it.
    pub fn chord_held(&self) -> bool {
        self.chord_held.load(Ordering::Relaxed)
    }

    pub fn believed(&self) -> Tracked {
        Tracked::from_bits(self.believed.load(Ordering::Relaxed))
    }

    pub fn mask_failures(&self) -> u32 {
        self.mask_failed.load(Ordering::Relaxed)
    }

    pub fn log_only(&self) -> bool {
        self.log_only.load(Ordering::Relaxed)
    }

    /// The dispatcher's side of the queue.
    pub fn pop(&self) -> Option<Posted> {
        self.queue.pop()
    }

    /// A slow third-party hook can stall SendInput. For panel chords the
    /// dispatcher sends the mask at key-down, before forwarding the opening.
    pub(super) fn dispatch(&self, sender: &dyn super::mask::MaskSender) -> Option<Posted> {
        let (post, mask) = self.queue.pop_with_mask()?;
        if mask && !sender.send() {
            self.note_mask_failed();
        }
        Some(post)
    }

    pub fn take_lost(&self) -> bool {
        self.queue.take_lost()
    }

    // ---- the hook callback's side (atomics only)

    pub fn win_on(&self) -> bool {
        self.win_on.load(Ordering::Relaxed)
    }

    pub fn alt_on(&self) -> bool {
        self.alt_on.load(Ordering::Relaxed)
    }

    pub fn combos_on(&self) -> bool {
        self.combos_on.load(Ordering::Relaxed)
    }

    pub fn win_e_on(&self) -> bool {
        self.win_e_on.load(Ordering::Relaxed)
    }

    pub fn digits_on(&self) -> bool {
        self.digits_on.load(Ordering::Relaxed)
    }

    /// Win+1 .. Win+9 are to be taken ([`Shared::digits_on`]).
    pub fn set_digits(&self, on: bool) {
        self.digits_on.store(on, Ordering::Relaxed);
    }

    pub fn search_on(&self) -> bool {
        self.search_on.load(Ordering::Relaxed)
    }

    /// Win+S and Win+Q are to be taken ([`Shared::search_on`]).
    pub fn set_search(&self, on: bool) {
        self.search_on.store(on, Ordering::Relaxed);
    }

    /// Whether the chord `c` of the dock's panels (Win+A, Win+N) is to be taken.
    pub fn panel_on(&self, c: super::machine::Combo) -> bool {
        let bit = match c {
            super::machine::Combo::ControlCentre => 1,
            super::machine::Combo::Notifications => 2,
            _ => return false,
        };
        self.panels_on.load(Ordering::Relaxed) & bit != 0
    }

    pub fn task_manager_on(&self) -> bool {
        self.task_manager_on.load(Ordering::Relaxed)
    }

    /// Ctrl+Shift+Esc is to be taken ([`Shared::task_manager_on`]).
    pub fn set_task_manager(&self, on: bool) {
        self.task_manager_on.store(on, Ordering::Relaxed);
    }

    pub fn grave_left(&self) -> bool {
        self.grave_left.load(Ordering::Relaxed)
    }

    /// Alt+` is to be left to the program in front ([`Shared::grave_left`]).
    pub fn set_grave_left(&self, on: bool) {
        self.grave_left.store(on, Ordering::Relaxed);
    }

    /// Win+A and Win+N are to be taken ([`Shared::panel_on`]).
    pub fn set_panels(&self, control_centre: bool, notifications: bool) {
        self.panels_on.store(u8::from(control_centre) | (u8::from(notifications) << 1), Ordering::Relaxed);
    }

    /// The clipboard panel is open ([`Shared::clip_open`]); its keys are ours until `until_ms` on the layer's clock. `false` closes it.
    pub fn set_clip_open(&self, on: bool, until_ms: u64) {
        self.clip_until.store(if on { until_ms.saturating_add(1) } else { 0 }, Ordering::Release);
    }

    /// Whether the clipboard panel's keys are ours now: it is open and its deadline has not passed.
    pub fn clip_open(&self) -> bool {
        let until = self.clip_until.load(Ordering::Acquire);
        until != 0 && until >> 48 == 0 && self.clock.now_ms().saturating_add(1) < until
    }

    pub fn set_emoji(&self, on: bool) {
        self.emoji_on.store(on, Ordering::Release);
    }

    pub fn emoji_on(&self) -> bool {
        self.emoji_on.load(Ordering::Acquire) && !self.delivery_failed.load(Ordering::Relaxed)
    }

    pub fn set_history(&self, ready: bool) {
        self.history_on.store(ready, Ordering::Release);
    }

    pub fn history_on(&self) -> bool {
        self.history_on.load(Ordering::Acquire) && !self.delivery_failed.load(Ordering::Relaxed)
    }

    pub fn delivery_available(&self) -> bool {
        !self.delivery_failed.load(Ordering::Acquire)
    }

    /// If even Windows' fallback failed, leave this shortcut to Explorer for the rest of this hook.
    pub fn panel_failed(&self, view: crate::shellhost::input_panel::View) {
        self.panel_failures.fetch_or(1 << view as u8, Ordering::Release);
    }

    pub fn panel_available(&self, view: crate::shellhost::input_panel::View) -> bool {
        self.panel_failures.load(Ordering::Acquire) & (1 << view as u8) == 0
    }

    pub(super) fn delivery_failed(&self) {
        self.delivery_failed.store(true, Ordering::Release);
    }

    pub fn set_emoji_session(&self, session: u16) {
        self.set_panel_session(session, PanelMode::Search);
    }

    pub fn set_panel_session(&self, session: u16, mode: PanelMode) {
        let tag = (u64::from(session) << 48) | ((mode as u64) << 46);
        let until = self.clock.now_ms().saturating_add(CLIP_LEASE_MS);
        self.clip_until.store(if session == 0 { 0 } else { tag | until }, Ordering::Release);
    }

    pub fn renew_emoji(&self, session: u16) -> bool {
        self.change_route(session, session, None)
    }

    /// A dropped post or IME mode key can revoke capture even during a tab click.
    pub fn switch_panel(&self, session: u16, next: u16, mode: PanelMode) -> bool {
        self.change_route(session, next, Some(mode))
    }

    fn change_route(&self, session: u16, next: u16, mode: Option<PanelMode>) -> bool {
        let route = self.clip_until.load(Ordering::Acquire);
        let now = self.clock.now_ms();
        let tag = mode.map_or(route & !DEADLINE, |m| (u64::from(next) << 48) | ((m as u64) << 46));
        session != 0 && next != 0 && route >> 48 == u64::from(session) && now < (route & DEADLINE)
            && self.clip_until.compare_exchange(route, tag | now.saturating_add(CLIP_LEASE_MS), Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    pub(super) fn revoke_emoji(&self, session: u16) {
        let _ = self.clip_until.fetch_update(Ordering::AcqRel, Ordering::Acquire, |route| {
            (session != 0 && route >> 48 == u64::from(session)).then_some(0)
        });
    }

    pub fn emoji_session(&self) -> u16 {
        self.panel_route().0
    }

    pub(super) fn panel_route(&self) -> (u16, PanelMode) {
        let route = self.clip_until.load(Ordering::Acquire);
        let session = (route >> 48) as u16;
        if session == 0 || self.delivery_failed.load(Ordering::Relaxed) || self.clock.now_ms() >= (route & DEADLINE) {
            return (0, PanelMode::Browse);
        }
        let mode = match (route >> 46) & 3 {
            0 => PanelMode::Search,
            2 => PanelMode::Clipboard,
            _ => PanelMode::Browse,
        };
        (session, mode)
    }

    /// True when the whole layer must pass every key: the heartbeat is stale or was never made (the interface's thread is not
    /// answering, so nothing it would be asked to open could open).
    pub fn stale(&self) -> bool {
        let beat = self.heartbeat.load(Ordering::Acquire);
        beat == 0 || self.clock.now_ms().saturating_add(1).saturating_sub(beat) > STALE_AFTER_MS
    }

    /// True when the SWITCHER's part must pass every key: [`stale`](Self::stale), or an exclusive full-screen program is in front.
    /// The host now reports only exclusive full-screen, where nothing can be drawn over the program, so Windows keeps Alt+Tab there
    /// (it knows how to take the program out of full screen, and the host reports it only while Explorer is there to run that Alt+Tab,
    /// because as the shell Alt+Tab would otherwise show nothing at all). Over a borderless full-screen window our switcher opens.
    /// The Windows key does NOT stand down for a full-screen program: the user who chose our Start means it in a game too, and the
    /// dock brings its Start panel up over the program (`dock::host::peek_over_fullscreen`).
    pub fn standing_down(&self) -> bool {
        self.fullscreen.load(Ordering::Relaxed) || self.remote_in_front() || self.stale()
    }

    /// The interface thread says whether a remote-desktop client is in front (every beat, `winkey::remote`).
    pub fn set_remote(&self, on: bool) {
        self.remote.store(on, Ordering::Relaxed);
    }

    /// A remote-desktop client is in front: the switcher AND the Windows key pass, because the remote session is meant to get them
    /// (issue 4182).
    pub fn remote_in_front(&self) -> bool {
        self.remote.load(Ordering::Relaxed)
    }

    /// Posts to the interface and wakes the dispatcher. Never blocks, never allocates.
    pub fn post(&self, p: Posted) {
        self.try_post(p);
    }

    pub fn try_post(&self, p: Posted) -> bool {
        self.try_post_with_mask(p, false)
    }

    pub(super) fn try_post_with_mask(&self, p: Posted, mask: bool) -> bool {
        if self.delivery_failed.load(Ordering::Acquire) {
            return false;
        }
        let queued = self.queue.push_with_mask(p, mask && !self.log_only());
        if !queued && let Posted::EmojiKey { session, .. } = p {
            self.revoke_emoji(session);
        }
        if let Some(t) = self.waker.get() {
            t.unpark();
        }
        queued
    }

    /// The next opening's number (never 0).
    pub fn next_seq(&self) -> u16 {
        let n = self.open_seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        ((n & 0xFFFF) as u16).max(1)
    }

    pub fn take_reset(&self) -> Option<Reset> {
        // one atomic step: a reset the interface thread writes between a load and a store of zero would be wiped
        let v = self.chord_reset.swap(0, Ordering::AcqRel);
        if v == 0 {
            return None;
        }
        Some(Reset { seq: (v >> 1) as u16, give_up: v & 1 != 0 })
    }

    pub fn take_forget_alt(&self) -> bool {
        self.forget_alt.swap(false, Ordering::AcqRel)
    }

    pub fn set_chord_held(&self, held: bool) {
        self.chord_held.store(held, Ordering::Relaxed);
    }

    pub fn set_believed(&self, t: Tracked) {
        self.believed.store(t.bits(), Ordering::Relaxed);
    }

    pub fn note_mask_failed(&self) {
        self.mask_failed.fetch_add(1, Ordering::Relaxed);
    }

    /// The hook callback was called: one more event it saw. Called on the hook thread, once per event.
    pub fn note_hook_called(&self) {
        self.hook_events.fetch_add(1, Ordering::Relaxed);
    }

    /// How many events the layer's own hook has been called for, across the layer's lifetime.
    pub fn hook_events(&self) -> u64 {
        self.hook_events.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared() -> (Arc<Clock>, Shared) {
        let clock = Arc::new(Clock::manual());
        (clock.clone(), Shared::new(clock, false))
    }

    #[test]
    fn a_layer_whose_interface_never_stamped_the_heartbeat_stands_down() {
        let (_, s) = shared();
        assert!(s.standing_down(), "no heartbeat yet: every key passes");
    }

    #[test]
    fn the_heartbeat_keeps_it_up_and_going_stale_stands_it_down_and_a_new_beat_brings_it_back() {
        let (clock, s) = shared();
        clock.set(5_000);
        s.beat(false);
        assert!(!s.standing_down());
        clock.set(5_000 + STALE_AFTER_MS);
        assert!(!s.standing_down(), "exactly at the limit is still alive");
        clock.set(5_000 + STALE_AFTER_MS + 1);
        assert!(s.standing_down(), "one millisecond past the limit");
        clock.set(9_000);
        s.beat(false);
        assert!(!s.standing_down());
    }

    #[test]
    fn a_beat_at_time_zero_counts_as_a_beat() {
        let (_, s) = shared();
        s.beat(false); // the clock reads 0: stored as 1, not as "never"
        assert!(!s.standing_down());
    }

    #[test]
    fn a_full_screen_program_in_front_stands_the_switcher_down_and_leaving_it_brings_it_back() {
        let (clock, s) = shared();
        clock.set(100);
        s.beat(true);
        assert!(s.standing_down());
        assert!(!s.stale(), "the interface is alive: the Windows key is still ours");
        s.beat(false);
        assert!(!s.standing_down());
        // a stale beat stands everything down, full screen or not
        clock.set(100 + STALE_AFTER_MS + 1);
        assert!(s.stale() && s.standing_down());
    }

    #[test]
    fn a_reset_is_read_once_and_carries_its_opening_and_whether_to_give_up() {
        let (_, s) = shared();
        assert_eq!(s.take_reset(), None);
        s.chord_closed(7);
        assert_eq!(s.take_reset(), Some(Reset { seq: 7, give_up: false }));
        assert_eq!(s.take_reset(), None);
        s.give_up(65_535);
        assert_eq!(s.take_reset(), Some(Reset { seq: 65_535, give_up: true }));
    }

    #[test]
    fn a_reset_written_while_another_is_being_taken_is_never_lost() {
        // The interface thread writes a reset at any moment, also at the instant the hook thread takes the previous one. Taking must be
        // one atomic step: with a load and then a store of zero, a write landing between the two was wiped, and the chord stayed open
        // for a switcher that was gone (Tab, the arrows, Enter and Escape swallowed everywhere). Probabilistic against the old code
        // (the window is a few instructions wide); deterministic against the new one.
        use std::sync::atomic::AtomicBool;
        let (_, s) = shared();
        let s = Arc::new(s);
        let done = Arc::new(AtomicBool::new(false));
        let last_seen = Arc::new(AtomicU32::new(0));
        let reader = {
            let (s, done, last_seen) = (s.clone(), done.clone(), last_seen.clone());
            std::thread::spawn(move || {
                while !done.load(Ordering::Acquire) {
                    if let Some(r) = s.take_reset() {
                        last_seen.store(u32::from(r.seq), Ordering::Release);
                    }
                }
                if let Some(r) = s.take_reset() {
                    last_seen.store(u32::from(r.seq), Ordering::Release);
                }
            })
        };
        let mut lost = 0;
        for i in 1..=200_000u32 {
            let seq = (i % 60_000 + 1) as u16;
            s.chord_closed(seq.wrapping_sub(1).max(1));
            s.chord_closed(seq);
            // the newest write must reach the reader, whatever the reader was in the middle of
            let mut spins = 0u32;
            while last_seen.load(Ordering::Acquire) != u32::from(seq) {
                spins += 1;
                if spins > 5_000_000 {
                    lost += 1;
                    break;
                }
                std::hint::spin_loop();
            }
            if lost > 0 {
                break;
            }
        }
        done.store(true, Ordering::Release);
        reader.join().unwrap();
        assert_eq!(lost, 0, "a reset was overwritten by the take that was reading the one before");
    }

    #[test]
    fn opening_numbers_start_at_one_and_never_come_out_zero() {
        let (_, s) = shared();
        assert_eq!(s.next_seq(), 1);
        assert_eq!(s.next_seq(), 2);
        let s2 = Shared::new(Arc::new(Clock::manual()), false);
        s2.open_seq.store(65_535, Ordering::Relaxed);
        assert_eq!(s2.next_seq(), 1, "wrapped past 0");
    }

    #[test]
    fn tracked_keys_pack_into_bits_and_back() {
        for b in 0..4u8 {
            assert_eq!(Tracked::from_bits(b).bits(), b);
        }
        assert_eq!(Tracked { win: true, alt: false }.bits(), 1);
    }

    #[test]
    fn the_wanted_flags_and_the_log_only_flag_are_read_back() {
        let (_, s) = shared();
        assert!(!s.win_on() && !s.alt_on() && !s.log_only());
        s.set_wanted(true, false);
        assert!(s.win_on() && !s.alt_on());
        assert!(Shared::new(Arc::new(Clock::manual()), true).log_only());
    }

    #[test]
    fn closing_the_current_chord_clears_chord_held_at_once() {
        let (_, s) = shared();
        let seq = s.next_seq();
        s.set_chord_held(true);
        s.close_current_chord();
        assert!(!s.chord_held());
        assert_eq!(s.take_reset(), Some(Reset { seq, give_up: false }));
    }
}
