//! The decision of the keyboard layer: for each key event the hook gives, swallow it or not, and what to tell the interface. This is
//! the CALLBACK of the one hook; it runs on the hook thread and obeys the hook's rules:
//!
//! * it never blocks, allocates, logs, takes a lock or touches COM: it reads and writes the atomics of [`Shared`], its own `Copy`
//!   fields, and posts to the queue. Panel presses carry the mask request to the dispatcher.
//! * it decides from the event alone and from state it keeps itself, so it cannot be held up by the interface thread;
//! * a test scans this file for allocation, locks and logging (`mod.rs`).
//!
//! THE RULES, each pinned by a test below with a name that says it:
//! 1. FAIL OPEN: when the interface's heartbeat is stale or was never made, or a full-screen program is in front, every key passes
//!    and nothing is posted for a new press.
//! 2. A key-up follows its key-down: a release is swallowed if and only if the press was (the chord's set of swallowed keys decides,
//!    and it is consulted for every release, also while the layer stands down, and by the key's own identity: Ctrl pressed in between
//!    does not change which key a release is).
//! 3. Alt, the Windows keys and the modifiers themselves are never swallowed, neither pressed nor released. Win+anything passes.
//! 4. Injected events pass except for Win+E and Win+Space when rustyfiles owns the shortcut. The dock's Start tap and the mask key still pass.
//! 5. When the switcher could not be opened the chord is given up at once: Alt+Tab goes to Windows until Alt is released.
//! 6. LOG ONLY (`RUSTYFILES_KEYS_LOG_ONLY=1`): the layer decides and posts, so that the interface can log, but swallows nothing and
//!    sends no mask key.
//! 7. Stood down (or switched off) in the middle of a chord: the chord is closed and the interface is told (`Lost`) so that it closes
//!    the switcher; the releases of what was swallowed are still swallowed.
//! 8. Win+E, Win+D, Win+R, Win+I, Win+., Win+V and Win+Shift+S (`Shared::combos_on`, only while no Explorer is the shell): the press of E, D, . or V, with a Windows key
//!    alone down before it (or of S, with Shift also down and nothing else), is swallowed and posted; its auto-repeats are swallowed; its release is swallowed because its press was (also after the
//!    layer stood down); ONE mask key is sent for the hold, so that Windows' own Start does not open when the Windows key comes up
//!    (the system never saw a key between the press and the release). The Windows key itself is still never swallowed.
//!    Beside Explorer only the enabled panel shortcuts use this route. Win+V waits for the listener.
//! 9. While the clipboard panel is open (`Shared::clip_open`, a lease the interface renews at each beat): Up, Down, Home, End, PageUp,
//!    PageDown, Enter, Esc and Delete, pressed with no Ctrl, Shift, Alt or Windows key held, are swallowed and posted as `ClipKey`
//!    (Enter, Esc and Delete once per press; the moves repeat). Every other key passes, so typing goes to the program in front;
//!    a key typed there with no Ctrl, Alt or Windows key held also closes the panel (it is posted as `ClipKey::Esc`): the user has
//!    moved on, and the next Enter must be a line break in what they write, not a paste.
//!    A release of a taken key is swallowed because its press was, also after the panel closed or the layer stood down; injected
//!    events and events told late pass.
//!    The tabbed panel tags every key with its session and adds Left, Right and Tab. Only Clipboard takes Delete. Its visible
//!    window renews the lease, so a heartbeat alone cannot revive a stalled or hidden grid.
//!    Only Emoji takes printable keys and Backspace. Its worker translates the fixed snapshots.
//! 10. Ctrl+Shift+Esc (`Shared::task_manager_on`, a setting; the interface only sets it while the HyperTask add-on is installed): the press
//!    of Esc with Ctrl and Shift both down and no Alt or Windows key is swallowed and posted as `TaskManager`; its auto-repeats are
//!    swallowed and not posted again; its release is swallowed because its press was (also after Ctrl or Shift came up, or the layer
//!    stood down). Ctrl and Shift themselves pass (rule 3). Not while the layer stands down (rule 1); injected and late events pass.

use std::sync::Arc;

use super::machine::{VK_D, VK_E, VK_I, VK_LWIN, VK_X, VK_OEM_PERIOD, VK_R, VK_RWIN, VK_S, VK_SPACE, VK_V, WinMachine, WinOutcome};
use super::mask::MaskSender;
use super::shared::PanelMode;
use super::queue::{ClipKey, EmojiKey, Posted};
use super::service::KeyProbe;
use super::shared::{Shared, Tracked};
use crate::switcher::chord::{Chord, Effect, Key};
use crate::switcher::hook::{LLKHF_ALTDOWN, RawKey, VK_LMENU, VK_MENU, VK_RMENU, translate};

/// The Esc key.
const VK_ESCAPE: u32 = 0x1B;

/// Which tracked keys reached the system, one flag each.
#[derive(Clone, Copy, Debug, Default)]
struct Held {
    lwin: bool,
    rwin: bool,
    lalt: bool,
    ralt: bool,
}

impl Held {
    fn tracked(&self) -> Tracked {
        Tracked { win: self.lwin || self.rwin, alt: self.lalt || self.ralt }
    }
}

pub struct KeyLayer {
    shared: Arc<Shared>,
    mask: Arc<dyn MaskSender>,
    win: WinMachine,
    chord: Chord,
    /// The number of the current opening of the switcher (0: none yet).
    seq: u16,
    /// The switcher could not be opened: Alt+Tab passes until Alt is released.
    given_up: bool,
    held: Held,
    // Mouse Without Borders injects both keys. Keep these separate from physical presses and Start taps.
    remote_win: [bool; 2],
    /// None while up, otherwise whether we took the first press. Repeats and release follow it.
    remote_keys: [Option<bool>; 2],
    /// The keys whose press was swallowed and whose release is still to come, indexed by `combo_slot`.
    combo_down: [bool; 23],
    /// The mask key was sent for the current Windows-key hold because a chord of ours took a key.
    combo_masked: bool,
    /// The clipboard panel's keys whose press was swallowed and whose release is still to come, indexed by `ClipKey::index`.
    clip_down: [Option<u16>; ClipKey::ALL.len()],
    text_down: [u16; 256],
    locks: [bool; 2],
    lock_down: [bool; 2],
    /// The Esc of Ctrl+Shift+Esc was swallowed and its release is still to come (rule 10).
    task_manager_down: bool,
    /// The keyboard's own state, asked once at the press of E or D (see `on_event`); `None` in the layer's unit tests that do not need it.
    probe: Option<Arc<dyn KeyProbe>>,
}

impl KeyLayer {
    /// A layer for a hook that has just come up; `win_left` and `win_right` say which Windows keys are down at this moment.
    pub fn new(shared: Arc<Shared>, mask: Arc<dyn MaskSender>, win_left: bool, win_right: bool) -> KeyLayer {
        KeyLayer {
            shared,
            mask,
            win: WinMachine::seeded(win_left, win_right),
            chord: Chord::new(),
            seq: 0,
            given_up: false,
            held: Held { lwin: win_left, rwin: win_right, ..Held::default() },
            remote_win: [false; 2],
            remote_keys: [None; 2],
            combo_down: [false; 23],
            combo_masked: false,
            clip_down: [None; ClipKey::ALL.len()],
            text_down: [0; 256],
            locks: [false; 2],
            lock_down: [false; 2],
            task_manager_down: false,
            probe: None,
        }
    }

    /// Seeds which Alt keys are already down when the hook starts, so their later release clears
    /// `shared.believed` instead of leaving Alt believed-down.
    pub fn with_alt_held(mut self, alt_left: bool, alt_right: bool) -> KeyLayer {
        self.held.lalt = alt_left;
        self.held.ralt = alt_right;
        self
    }

    /// The layer confirms a Windows key is really down (the keyboard's own state) before it takes E or D: a belief the hook's events
    /// left stale (a release it never saw: the secure desktop, a stalled hook) must not make it swallow a typed letter.
    pub fn with_probe(mut self, probe: Arc<dyn KeyProbe>) -> KeyLayer {
        self.probe = Some(probe);
        self
    }

    pub(super) fn seed_locks(&mut self, caps: bool, num: bool) {
        self.locks = [caps, num];
    }

    /// One key event. True: the key is swallowed.
    pub fn on_event(&mut self, k: &RawKey) -> bool {
        if matches!(k.vk, 0x14 | 0x90) {
            let i = usize::from(k.vk == 0x90);
            if k.down && !self.lock_down[i] {
                self.locks[i] = !self.locks[i];
            }
            self.lock_down[i] = k.down;
        }
        if self.shared.take_forget_alt() {
            self.held.lalt = false;
            self.held.ralt = false;
        }
        // the switcher closed by itself, or could not be opened: the chord of that opening is over
        if let Some(r) = self.shared.take_reset()
            && r.seq == self.seq
        {
            self.chord.closed_elsewhere();
            if r.give_up {
                self.given_up = true;
            }
        }
        // (the switcher stands down for a stale beat and for an exclusive full-screen program; the Windows key only for a stale beat)
        let stand_down = self.shared.standing_down();
        let stale = self.shared.stale();
        let log_only = self.shared.log_only();

        // A remote keyboard is indistinguishable from other software input. Do not accept
        // lower-integrity events or route injected keys through the general shortcut machine.
        const LLKHF_LOWER_IL_INJECTED: u32 = 0x02;
        if !k.injected() {
            // A physical Win hold cannot confirm a remote hold whose release was lost.
            match k.vk {
                VK_LWIN => self.remote_win[0] = false,
                VK_RWIN => self.remote_win[1] = false,
                _ => {}
            }
        } else if k.flags & LLKHF_LOWER_IL_INJECTED == 0 {
            match k.vk {
                VK_LWIN => self.remote_win[0] = k.down,
                VK_RWIN => self.remote_win[1] = k.down,
                VK_E | VK_SPACE => {
                    // An injected pulse still cancels a pending physical Win tap.
                    self.win.feed(k.vk, k.down, true, false);
                    let (slot, combo) = if k.vk == VK_E {
                        (0, super::machine::Combo::Explorer)
                    } else {
                        (1, super::machine::Combo::NextLayout)
                    };
                    if !k.down {
                        return self.remote_keys[slot].take().unwrap_or(false);
                    }
                    if let Some(taken) = self.remote_keys[slot] {
                        return taken;
                    }
                    self.remote_keys[slot] = Some(false);
                    if stale || !self.remote_win.contains(&true)
                        || k.mods.shift() || k.mods.ctrl() || k.flags & LLKHF_ALTDOWN != 0 {
                        return false;
                    }
                    let owns_combo = (self.shared.win_on() && self.shared.combos_on())
                        || (k.vk == VK_E && self.shared.win_e_on());
                    if !owns_combo {
                        return false;
                    }
                    // A lost remote Win release must not turn ordinary typing into shortcuts.
                    if let Some(probe) = &self.probe {
                        self.remote_win[0] = self.remote_win[0] && probe.down(VK_LWIN);
                        self.remote_win[1] = self.remote_win[1] && probe.down(VK_RWIN);
                    }
                    if self.remote_win.contains(&true) {
                        self.remote_keys[slot] = Some(!log_only);
                        self.send_mask(log_only);
                        self.shared.post(Posted::WinCombo(combo));
                        return !log_only;
                    }
                }
                _ => {}
            }
        }

        // ---- the keys of Win+E / Win+D that were taken: their repeats and their release follow their press, whatever state the layer is in
        if let Some(slot) = combo_slot(k.vk)
            && self.combo_down[slot]
        {
            // (an event a program sent is not the user's key: it is never ours to take, and it is not tracked here. A synthetic key-up
            // of E, sent by a remote-input tool or an IME while the real key is still held, must not end the tracking: the real key's
            // repeats and release would then reach the focused program after the press was swallowed)
            if !k.injected() {
                if !k.down {
                    self.combo_down[slot] = false;
                    // the machine has to see the release too, or the next press of the same key (Windows key still held) is taken for
                    // an auto-repeat of this one and passes to the focused program
                    self.win.feed(k.vk, false, false, false);
                }
                return !log_only;
            }
        }

        // ---- the Windows key
        let mut taken = false;
        // (with only Win+E wanted the Windows key is watched for that chord alone: its tap stays Windows')
        let win_key = self.shared.win_on();
        // A Windows key that came in while the callback sat in its own SendInput passed to the system long ago, with no mask between
        // its press and release. Acting on it now (a tap: a second Start toggle and a mask that comes too late) would open OUR Start
        // on top of the Windows one that has opened already (issue 3238): the layer only learns which Windows keys are held.
        if k.late {
            self.win.observe_unseen(k.vk, k.down, k.injected());
            if !self.win.any_down() {
                self.combo_masked = false;
            }
        } else if (win_key || self.shared.win_e_on() || self.shared.emoji_on() || self.shared.history_on()) && !stale && !self.shared.remote_in_front() {
            let shell_combos = win_key && self.shared.combos_on();
            // A permission for one key must never enable the other, Win+Tab or Win+Space.
            use crate::shellhost::input_panel::View;
            let own_panel = match k.vk {
                VK_OEM_PERIOD => self.shared.emoji_on() && (shell_combos || self.shared.panel_available(View::Emoji)),
                VK_V => self.shared.history_on() && (shell_combos || self.shared.panel_available(View::Clipboard)),
                _ => false,
            };
            let panel_key = if own_panel { !stand_down } else { shell_combos };
            // About to decide on a chord with a Windows key believed down: ask the keyboard once.
            // If neither Windows key is down, the belief is stale, so let the typing pass.
            if k.down && !k.injected() && combo_slot(k.vk).is_some() && (panel_key || !matches!(k.vk, VK_OEM_PERIOD | VK_V | VK_SPACE | super::machine::VK_TAB)) &&
                self.win.any_down() && let Some(p) = &self.probe && !p.down(VK_LWIN) && !p.down(VK_RWIN) {
                self.win.forget_held();
                self.held.lwin = false;
                self.held.rwin = false;
                self.shared.set_believed(self.held.tracked());
            }
            let alt = k.flags & LLKHF_ALTDOWN != 0;
            let modifier_held = k.mods.shift() || k.mods.ctrl() || alt;
            // (Win+Shift+S needs to know that Shift is the ONLY modifier held)
            let shift_only = k.mods.shift() && !k.mods.ctrl() && !alt;
            match self.win.feed_ex(k.vk, k.down, k.injected(), modifier_held, shift_only, panel_key) {
                WinOutcome::Tap if win_key => {
                    // the mask goes in BEFORE the release is let through; in log-only mode nothing is sent
                    self.send_mask(log_only);
                    self.shared.post(Posted::StartTap);
                }
                WinOutcome::Combo(c)
                    if own_panel || (shell_combos && !matches!(c, super::machine::Combo::Search | super::machine::Combo::ControlCentre | super::machine::Combo::Notifications))
                        || (c == super::machine::Combo::Explorer && self.shared.win_e_on())
                        || (matches!(c, super::machine::Combo::App(_)) && win_key && self.shared.digits_on())
                        || (c == super::machine::Combo::Search && win_key && self.shared.search_on())
                        || (win_key && self.shared.panel_on(c)) =>
                {
                    // A failed post must leave both halves of the shortcut to Windows.
                    let panel = matches!(c, super::machine::Combo::InputPanel(_));
                    if panel && !self.shared.try_post_with_mask(Posted::WinCombo(c), !self.combo_masked) {
                        self.shared.revoke_emoji(self.shared.emoji_session());
                        return false;
                    }
                    // one mask for the hold: the system will see the Windows key go down and up with nothing between
                    if !self.combo_masked {
                        self.combo_masked = true;
                        if !panel { self.send_mask(log_only); }
                    }
                    if let Some(slot) = combo_slot(k.vk) {
                        self.combo_down[slot] = true;
                    }
                    if !panel {
                        self.shared.post(Posted::WinCombo(c));
                    }
                    taken = true;
                }
                _ => {}
            }
            if !self.win.any_down() {
                self.combo_masked = false;
            }
        } else {
            // (not looking, but the held Windows keys are still tracked: see the method)
            self.win.observe_unseen(k.vk, k.down, k.injected());
            if !self.win.any_down() {
                self.combo_masked = false;
            }
        }
        if taken {
            // the press is swallowed (in log-only mode nothing is: the layer only says what it would do)
            return !log_only;
        }

        // A shortcut left to Explorer must not leave our search field taking its typing.
        if k.down && !k.late && !k.injected() && self.win.any_down() && matches!(k.vk, VK_OEM_PERIOD | VK_V) {
            let session = self.shared.emoji_session();
            if session != 0 {
                self.shared.revoke_emoji(session);
            }
        }

        // ---- the clipboard panel's keys
        if let Some(taken) = self.clip_step(k, stale, log_only) {
            return taken;
        }

        // ---- Ctrl+Shift+Esc
        if let Some(taken) = self.task_manager_step(k, stand_down, log_only) {
            return taken;
        }

        // ---- Alt+Tab
        let swallow = self.chord_step(k, stand_down, log_only);
        let swallow = swallow && !log_only;
        self.note(k, swallow);
        self.shared.set_chord_held(self.chord.is_open_held());
        swallow
    }

    /// The clipboard panel's keys (rule 9). `Some(swallow)` when the event is one of its keys and was decided here, `None` otherwise.
    fn clip_step(&mut self, k: &RawKey, stale: bool, log_only: bool) -> Option<bool> {
        if k.injected() {
            return None;
        }
        let key = ClipKey::from_vk(k.vk);
        let (session, mode) = self.shared.panel_route();
        if matches!(k.vk, 0x08 | 0x20 | 0x30..=0x39 | 0x41..=0x5a | 0x60..=0x6f | 0xba..=0xc2 | 0xdb..=0xdf | 0xe2) {
            let slot = &mut self.text_down[k.vk as usize];
            let held = *slot;
            if held != 0 && !k.down {
                *slot = 0;
                return Some(!log_only);
            }
            let altgr = self.held.ralt && !self.held.lalt && k.mods.ctrl();
            let plain = !k.mods.ctrl() && k.flags & LLKHF_ALTDOWN == 0 && !self.held.lalt && !self.held.ralt;
            if session != 0 && mode == PanelMode::Search && !log_only && !k.late && k.down && !self.shared.standing_down()
                && !self.win.any_down() && (plain || (altgr && k.vk != 0x08)) && (held == 0 || held == session) {
                let key = if k.vk == 0x08 {
                    EmojiKey::Backspace
                } else {
                    EmojiKey::Text { vk: k.vk as u8, scan: k.scan as u16, extended: k.flags & 1 != 0,
                        shift: k.mods.shift(), altgr, caps: self.locks[0], num: self.locks[1] }
                };
                if self.shared.try_post(Posted::EmojiKey { key, session }) {
                    *slot = session;
                    return Some(true);
                }
                return Some(held != 0);
            }
            if held != 0 {
                return Some(!log_only);
            }
        }
        if session != 0 && k.down && !k.late && matches!(k.vk, 0x15..=0x1a | 0x1c..=0x1f | 0xe5) {
            // Give IME mode changes and composition back to the document immediately.
            self.shared.revoke_emoji(session);
            return None;
        }
        let plain = !stale && !k.late && !k.mods.ctrl() && k.flags & LLKHF_ALTDOWN == 0 && !self.win.any_down();
        if let Some(key) = key && let Some(held) = self.clip_down[key.index()] {
            if !k.down {
                self.clip_down[key.index()] = None;
            } else if plain && held == session && key.repeats() {
                if session != 0 && !self.shared.standing_down() {
                    self.shared.post(Posted::EmojiKey { key: EmojiKey::Nav(key), session });
                } else if session == 0 && self.shared.clip_open() {
                    self.shared.post(Posted::ClipKey(key));
                }
            }
            return Some(!log_only);
        }
        if !plain || !k.down {
            return None;
        }
        let emoji = session != 0;
        if (emoji && self.shared.standing_down()) || (!emoji && !self.shared.clip_open()) {
            return None;
        }
        let post = |key| if emoji {
            let key = if key == ClipKey::Tab && k.mods.shift() { EmojiKey::BackTab } else { EmojiKey::Nav(key) };
            Posted::EmojiKey { key, session }
        } else { Posted::ClipKey(key) };
        let Some(key) = key.filter(|key| match key {
            ClipKey::Left | ClipKey::Right | ClipKey::Tab => emoji,
            ClipKey::Delete => !emoji || mode == PanelMode::Clipboard,
            _ => true,
        }) else {
            if !matches!(k.vk, 0x10..=0x12 | 0x14 | 0x5B | 0x5C | 0x90 | 0x91 | 0xA0..=0xA5) {
                if emoji {
                    self.shared.revoke_emoji(session);
                } else {
                    self.shared.post(post(ClipKey::Esc));
                }
            }
            return None;
        };
        if k.mods.shift() && key != ClipKey::Tab || !self.shared.try_post(post(key)) {
            return None;
        }
        self.clip_down[key.index()] = Some(session);
        Some(!log_only)
    }

    /// Ctrl+Shift+Esc (rule 10). `Some(swallow)` when the event is the Esc of that chord (or the follow-up of one taken) and was decided
    /// here, `None` otherwise.
    fn task_manager_step(&mut self, k: &RawKey, stand_down: bool, log_only: bool) -> Option<bool> {
        if k.vk != VK_ESCAPE {
            return None;
        }
        if !k.down {
            // a release follows its press, whatever state the layer is in
            if self.task_manager_down && !k.injected() {
                self.task_manager_down = false;
                return Some(!log_only);
            }
            return None;
        }
        if k.injected() || k.late {
            return None;
        }
        if self.task_manager_down {
            // an auto-repeat of the press we took: swallowed quietly, not posted again
            return Some(!log_only);
        }
        let alt = k.flags & LLKHF_ALTDOWN != 0;
        if stand_down || !self.shared.task_manager_on() || !k.mods.ctrl() || !k.mods.shift() || alt || self.win.any_down() {
            return None;
        }
        self.task_manager_down = true;
        self.shared.post(Posted::TaskManager);
        Some(!log_only)
    }

    fn chord_step(&mut self, k: &RawKey, stand_down: bool, log_only: bool) -> bool {
        let mut input = translate(k.vk, k.scan, k.flags, k.down, k.mods);
        // Alt+` left to the program in front (a setting, issue 4712): its press opens nothing and is not swallowed. Only the press of a
        // closed chord: a release still follows its press (rule 2), and an open switcher still steps with the key.
        if k.down && input.key == Key::Grave && !self.chord.is_open() && self.shared.grave_left() {
            input.key = Key::Other;
        }
        if !k.down {
            // A release always goes through the chord, whatever the layer's state: it is swallowed exactly when its press was.
            let r = self.chord.feed(input);
            if input.key == Key::Alt && !input.injected {
                self.given_up = false;
            }
            if r.mask_alt {
                self.send_mask(log_only);
            }
            if let Some(e) = r.effect {
                self.post_effect(e);
            }
            return r.swallow;
        }
        // If Alt is down (LLKHF_ALTDOWN) on a Tab press while no chord is open and the hook never saw Alt go down,
        // Alt+Tab started in a window our hook could not see (such as an elevated app under UIPI), so Windows' own
        // switcher is already open. Give the rest of this hold to Windows until Alt is released (issue 4128).
        if !self.chord.is_open()
            && !self.held.lalt
            && !self.held.ralt
            && input.key == Key::Tab
            && k.flags & LLKHF_ALTDOWN != 0
            && !input.injected
        {
            self.given_up = true;
            return false;
        }
        if self.shared.alt_on() && !stand_down && !self.given_up {
            let r = self.chord.feed(input);
            if let Some(e) = r.effect {
                if matches!(e, Effect::Open { .. }) {
                    self.seq = self.shared.next_seq();
                }
                self.post_effect(e);
            }
            return r.swallow;
        }
        // A Tab that went to Windows because the switcher stood down (a full-screen program in front) gives the whole chord to
        // Windows, until Alt is released. Without this the next Tab of the same hold was ours: by then Windows' own switcher is the
        // window in front, the stand-down is over, and our switcher opened behind Windows' and took the keys from it (reported on
        // Windows 10, 2026-12-18: "on the second press rustyfiles' Alt+Tab appears behind Windows'").
        // (not for a stale beat: the interface was stuck for a moment, no other switcher opened, and ours comes back with the beat)
        if stand_down && !self.shared.stale() && input.key == Key::Tab && k.flags & LLKHF_ALTDOWN != 0 && !input.injected {
            self.given_up = true;
        }
        // A press while the chord is not ours to run: it passes. If a chord was open, it ends here.
        if self.chord.is_open() {
            self.chord.closed_elsewhere();
            self.shared.post(Posted::Lost);
        }
        false
    }

    fn post_effect(&self, effect: Effect) {
        self.shared.post(Posted::Chord { effect, seq: self.seq });
    }

    fn send_mask(&self, log_only: bool) {
        if !log_only && !self.mask.send() {
            self.shared.note_mask_failed();
        }
    }

    /// Keeps what the layer believes about the tracked keys (the Windows keys and Alt, which are never swallowed). The keyboard's own
    /// state, which the heartbeat compares this with, follows every one of their events, injected ones too.
    fn note(&mut self, k: &RawKey, swallowed: bool) {
        if swallowed {
            return;
        }
        let slot = match k.vk {
            VK_LWIN => &mut self.held.lwin,
            VK_RWIN => &mut self.held.rwin,
            VK_LMENU | VK_MENU => &mut self.held.lalt,
            VK_RMENU => &mut self.held.ralt,
            _ => return,
        };
        if *slot != k.down {
            *slot = k.down;
            self.shared.set_believed(self.held.tracked());
        }
    }
}

/// Where a taken virtual key's press is tracked.
fn combo_slot(vk: u32) -> Option<usize> {
    match vk {
        VK_E => Some(0),
        VK_D => Some(1),
        VK_S => Some(2),
        // (Win+1 .. Win+9)
        0x31..=0x39 => Some(3 + (vk - 0x31) as usize),
        // (Win+0, issue 2701)
        0x30 => Some(19),
        VK_OEM_PERIOD => Some(12),
        VK_V => Some(13),
        // (Win+R, issue 1075)
        VK_R => Some(14),
        // (Win+Space: the next keyboard layout)
        VK_SPACE => Some(15),
        // (Win+I: Windows Settings, issue 2279)
        VK_I => Some(16),
        // (Win+X: the system tools menu)
        VK_X => Some(17),
        // (Win+Q, with Win+S: the dock's search)
        super::machine::VK_Q => Some(18),
        // (Win+Tab with no Explorer: the switcher, issue 2731)
        super::machine::VK_TAB => Some(20),
        // (Win+A and Win+N: the dock's control centre and notifications)
        super::machine::VK_A => Some(21),
        super::machine::VK_N => Some(22),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::switcher::chord::Scope;
    use crate::switcher::hook::{FakeFeed, KeyFeed, LLKHF_INJECTED, VK_LCONTROL, VK_LSHIFT, VK_TAB};
    use crate::winkey::fakes::FakeMask;
    use crate::winkey::shared::{Clock, STALE_AFTER_MS};

    const A: u32 = 0x41;
    const LEFT: u32 = 0x25;
    const ESC: u32 = 0x1B;
    const GRAVE: u32 = 0xC0;
    const SCAN_TAB: u32 = 0x0F;
    const SCAN_ALT: u32 = 0x38;
    const SCAN_GRAVE: u32 = 0x29;
    const ALT_DOWN: u32 = LLKHF_ALTDOWN;

    /// A layer behind a fake feed, with a clock the test moves and a mask that counts.
    struct Rig {
        feed: FakeFeed,
        shared: Arc<Shared>,
        clock: Arc<Clock>,
        mask: Arc<FakeMask>,
    }

    fn rig_with(win: bool, alt: bool, log_only: bool) -> Rig {
        rig_probing(win, alt, log_only, None)
    }

    /// [`rig_with`] whose layer also asks a fake keyboard whether a Windows key is really down (what the service gives the real layer).
    fn rig_probing(win: bool, alt: bool, log_only: bool, probe: Option<Arc<crate::winkey::fakes::FakeProbe>>) -> Rig {
        let clock = Arc::new(Clock::manual());
        clock.set(10_000);
        let shared = Arc::new(Shared::new(clock.clone(), log_only));
        shared.set_wanted(win, alt);
        shared.beat(false);
        let mask = Arc::new(FakeMask::default());
        let mut layer = KeyLayer::new(shared.clone(), mask.clone(), false, false);
        if let Some(p) = probe {
            layer = layer.with_probe(p);
        }
        let mut feed = FakeFeed::default();
        feed.start_raw(Box::new(move |k| layer.on_event(k))).unwrap();
        Rig { feed, shared, clock, mask }
    }

    fn rig() -> Rig {
        rig_with(true, true, false)
    }

    impl Rig {
        fn key(&mut self, vk: u32, scan: u32, down: bool, alt: bool) -> bool {
            self.feed.push_raw(vk, scan, if alt { ALT_DOWN } else { 0 }, down)
        }
        fn win_down(&mut self, vk: u32) -> bool {
            self.feed.push_raw(vk, 0x5B, 0, true)
        }
        fn win_up(&mut self, vk: u32) -> bool {
            self.feed.push_raw(vk, 0x5B, 0, false)
        }
        fn alt_down(&mut self) -> bool {
            self.feed.push_raw(VK_LMENU, SCAN_ALT, ALT_DOWN, true)
        }
        fn alt_up(&mut self) -> bool {
            self.feed.push_raw(VK_LMENU, SCAN_ALT, 0, false)
        }
        fn tab_down(&mut self) -> bool {
            self.key(VK_TAB, SCAN_TAB, true, true)
        }
        fn tab_up(&mut self) -> bool {
            self.key(VK_TAB, SCAN_TAB, false, true)
        }
        fn posted(&self) -> Vec<Posted> {
            std::iter::from_fn(|| self.shared.dispatch(self.mask.as_ref())).collect()
        }
    }

    // ---------------------------------------------------------------- the Windows key

    #[test]
    fn a_clean_tap_of_the_windows_key_sends_the_mask_once_posts_one_start_toggle_and_lets_both_events_pass() {
        let mut r = rig();
        assert!(!r.win_down(VK_LWIN), "the press is never swallowed");
        assert_eq!(r.mask.sent(), 0, "nothing is sent on the press");
        assert!(!r.win_up(VK_LWIN), "the release passes");
        assert_eq!(r.mask.sent(), 1, "the mask went in during the release's callback, before the release was let through");
        assert_eq!(r.posted(), vec![Posted::StartTap]);
    }

    #[test]
    fn a_tap_told_late_is_not_acted_on_and_the_next_tap_still_is() {
        // the second tap of a double tap came in while the first one's mask was inside SendInput: it passed already, so no Start
        // toggle and no mask now (issue 3238)
        let mut r = rig();
        r.feed.push_raw_late(VK_LWIN, 0x5B, 0, true);
        r.feed.push_raw_late(VK_LWIN, 0x5B, 0, false);
        assert_eq!(r.mask.sent(), 0, "a mask after the release has passed would be too late");
        assert_eq!(r.posted(), vec![]);
        // and the layer's belief is back in step: the next ordinary tap is a tap
        r.win_down(VK_LWIN);
        r.win_up(VK_LWIN);
        assert_eq!(r.posted(), vec![Posted::StartTap]);
        assert_eq!(r.mask.sent(), 1);
    }

    #[test]
    fn the_right_windows_key_taps_too() {
        let mut r = rig();
        r.win_down(VK_RWIN);
        r.win_up(VK_RWIN);
        assert_eq!(r.posted(), vec![Posted::StartTap]);
        assert_eq!(r.mask.sent(), 1);
    }

    #[test]
    fn win_plus_anything_is_never_touched_nothing_swallowed_nothing_sent_nothing_posted() {
        let mut r = rig();
        for letter in [A, 0x45 /* E */, 0x44 /* D */, 0x4C /* L */, 0x09 /* Tab */, 0x31 /* 1 */] {
            assert!(!r.win_down(VK_LWIN));
            assert!(!r.feed.push_raw(letter, 0x1E, 0, true), "the chord's key passes");
            assert!(!r.feed.push_raw(letter, 0x1E, 0, false));
            assert!(!r.win_up(VK_LWIN));
        }
        assert_eq!(r.mask.sent(), 0);
        assert_eq!(r.posted(), vec![]);
    }

    #[test]
    fn win_with_shift_or_ctrl_held_is_not_a_tap() {
        let mut r = rig();
        r.feed.push_raw(VK_LSHIFT, 0x2A, 0, true);
        r.win_down(VK_LWIN);
        r.win_up(VK_LWIN);
        r.feed.push_raw(VK_LSHIFT, 0x2A, 0, false);
        r.feed.push_raw(VK_LCONTROL, 0x1D, 0, true);
        r.win_down(VK_LWIN);
        r.win_up(VK_LWIN);
        assert_eq!(r.mask.sent(), 0);
        assert_eq!(r.posted(), vec![]);
    }

    #[test]
    fn a_held_key_with_auto_repeat_released_is_one_tap_and_a_double_tap_is_two() {
        let mut r = rig();
        r.win_down(VK_LWIN);
        r.win_down(VK_LWIN);
        r.win_down(VK_LWIN);
        r.win_up(VK_LWIN);
        r.win_down(VK_LWIN);
        r.win_up(VK_LWIN);
        assert_eq!(r.posted(), vec![Posted::StartTap, Posted::StartTap]);
        assert_eq!(r.mask.sent(), 2);
    }

    #[test]
    fn a_windows_key_that_was_already_down_when_the_hook_came_up_does_not_tap_on_its_release() {
        let clock = Arc::new(Clock::manual());
        clock.set(1);
        let shared = Arc::new(Shared::new(clock, false));
        shared.set_wanted(true, true);
        shared.beat(false);
        let mask = Arc::new(FakeMask::default());
        let mut layer = KeyLayer::new(shared.clone(), mask.clone(), true, false);
        let mut feed = FakeFeed::default();
        feed.start_raw(Box::new(move |k| layer.on_event(k))).unwrap();
        assert!(!feed.push_raw(VK_LWIN, 0x5B, 0, false));
        assert_eq!(mask.sent(), 0);
        assert!(shared.pop().is_none());
    }

    #[test]
    fn injected_windows_key_events_are_ignored_the_docks_own_start_button_goes_to_windows() {
        let mut r = rig();
        assert!(!r.feed.push_raw(VK_LWIN, 0x5B, LLKHF_INJECTED, true));
        assert!(!r.feed.push_raw(VK_LWIN, 0x5B, LLKHF_INJECTED, false));
        assert_eq!(r.mask.sent(), 0);
        assert_eq!(r.posted(), vec![]);
    }

    #[test]
    fn with_the_windows_key_setting_off_a_tap_passes_untouched() {
        let mut r = rig_with(false, true, false);
        r.win_down(VK_LWIN);
        assert!(!r.win_up(VK_LWIN));
        assert_eq!(r.mask.sent(), 0);
        assert_eq!(r.posted(), vec![]);
    }

    #[test]
    fn the_windows_key_setting_switched_on_in_the_middle_of_a_hold_does_not_tap_on_that_release() {
        let mut r = rig_with(false, false, false);
        r.win_down(VK_LWIN);
        r.shared.set_wanted(true, false);
        r.win_up(VK_LWIN);
        assert_eq!(r.posted(), vec![], "its press was not seen with the setting on");
    }

    // ---------------------------------------------------------------- Alt+Tab

    #[test]
    fn alt_tab_swallows_the_tab_and_its_release_posts_the_opening_and_masks_the_alt_release() {
        let mut r = rig();
        assert!(!r.alt_down(), "Alt itself is never swallowed");
        assert!(r.tab_down(), "the Tab is swallowed");
        assert!(r.tab_up(), "and its release is");
        assert!(!r.alt_up(), "the Alt release passes");
        assert_eq!(r.mask.sent(), 1, "a lone Alt release would light up the menu bar of the program in front");
        assert_eq!(
            r.posted(),
            vec![
                Posted::Chord { effect: Effect::Open { scope: Scope::AllWindows, backwards: false }, seq: 1 },
                Posted::Chord { effect: Effect::Choose, seq: 1 },
            ]
        );
    }

    #[test]
    fn tab_shift_tab_the_key_above_tab_the_arrows_enter_and_escape_drive_the_switcher() {
        let mut r = rig();
        r.alt_down();
        assert!(r.tab_down());
        assert!(r.tab_up());
        assert!(r.tab_down(), "Tab again steps");
        r.tab_up();
        r.feed.push_raw(VK_LSHIFT, 0x2A, ALT_DOWN, true);
        assert!(r.key(VK_TAB, SCAN_TAB, true, true), "Shift+Tab steps back");
        r.key(VK_TAB, SCAN_TAB, false, true);
        r.feed.push_raw(VK_LSHIFT, 0x2A, ALT_DOWN, false);
        assert!(r.key(GRAVE, SCAN_GRAVE, true, true), "the key above Tab steps within the app");
        r.key(GRAVE, SCAN_GRAVE, false, true);
        assert!(r.key(LEFT, 0x4B, true, true), "an arrow moves");
        r.key(LEFT, 0x4B, false, true);
        assert!(r.key(ESC, 0x01, true, true), "Escape cancels");
        r.key(ESC, 0x01, false, true);
        let effects: Vec<Effect> = r
            .posted()
            .into_iter()
            .filter_map(|p| match p {
                Posted::Chord { effect, .. } => Some(effect),
                _ => None,
            })
            .collect();
        assert_eq!(
            effects,
            vec![
                Effect::Open { scope: Scope::AllWindows, backwards: false },
                Effect::Step { backwards: false },
                Effect::Step { backwards: true },
                Effect::Step { backwards: false },
                Effect::Move(crate::switcher::chord::Dir::Left),
                Effect::Cancel,
            ]
        );
    }

    #[test]
    fn alt_and_the_windows_keys_are_never_swallowed_in_any_state_of_the_chord() {
        let mut r = rig();
        for _ in 0..2 {
            assert!(!r.alt_down());
            assert!(r.tab_down());
            // while the chord is open
            assert!(!r.alt_down(), "Alt auto-repeat");
            assert!(!r.win_down(VK_LWIN));
            assert!(!r.win_up(VK_LWIN));
            assert!(!r.feed.push_raw(VK_RMENU, SCAN_ALT, ALT_DOWN, true));
            assert!(!r.feed.push_raw(VK_RMENU, SCAN_ALT, 0, false));
            r.tab_up();
            assert!(!r.alt_up());
        }
    }

    #[test]
    fn a_key_that_passed_down_has_its_release_passed_not_swallowed() {
        let mut r = rig();
        // Tab typed without Alt passes, and so does its release, wherever the chord is by then
        assert!(!r.key(VK_TAB, SCAN_TAB, true, false));
        r.alt_down();
        assert!(!r.key(VK_TAB, SCAN_TAB, false, true), "the Tab went down before Alt: its release is not ours");
        // an arrow pressed with no switcher open passes, and so does its release
        assert!(!r.key(LEFT, 0x4B, true, false));
        assert!(!r.key(LEFT, 0x4B, false, false));
        r.alt_up();
    }

    #[test]
    fn a_key_that_was_swallowed_down_has_its_release_swallowed_even_after_the_layer_stood_down() {
        let mut r = rig();
        r.alt_down();
        assert!(r.tab_down());
        // the interface stops answering
        r.clock.set(10_000 + STALE_AFTER_MS + 500);
        assert!(r.tab_up(), "the press never reached the program, so its release must not either");
        assert!(!r.alt_up());
    }

    #[test]
    fn a_press_while_the_layer_stands_down_passes_and_its_release_passes_after_the_layer_comes_back() {
        let mut r = rig();
        r.alt_down();
        r.tab_down();
        r.tab_up();
        r.clock.set(10_000 + STALE_AFTER_MS + 500); // stale
        assert!(!r.key(LEFT, 0x4B, true, true), "the chord was open: the arrow passes now");
        r.shared.beat(false); // the interface is back
        assert!(!r.key(LEFT, 0x4B, false, true), "the press passed, so the release passes");
        r.alt_up();
    }

    #[test]
    fn stale_heartbeat_fails_open_every_key_passes_and_nothing_is_swallowed_sent_or_posted() {
        let mut r = rig();
        r.clock.set(10_000 + STALE_AFTER_MS + 1);
        r.alt_down();
        assert!(!r.tab_down(), "Alt+Tab goes to Windows");
        assert!(!r.key(GRAVE, SCAN_GRAVE, true, true));
        r.tab_up();
        r.alt_up();
        r.win_down(VK_LWIN);
        assert!(!r.win_up(VK_LWIN), "Windows' own Start opens");
        assert_eq!(r.mask.sent(), 0);
        assert_eq!(r.posted(), vec![]);
    }

    #[test]
    fn a_heartbeat_that_was_never_stamped_passes_every_key() {
        let clock = Arc::new(Clock::manual());
        let shared = Arc::new(Shared::new(clock, false));
        shared.set_wanted(true, true);
        let mask = Arc::new(FakeMask::default());
        let mut layer = KeyLayer::new(shared.clone(), mask.clone(), false, false);
        let mut feed = FakeFeed::default();
        feed.start_raw(Box::new(move |k| layer.on_event(k))).unwrap();
        feed.push_raw(VK_LMENU, SCAN_ALT, ALT_DOWN, true);
        assert!(!feed.push_raw(VK_TAB, SCAN_TAB, ALT_DOWN, true));
        feed.push_raw(VK_LWIN, 0x5B, 0, true);
        feed.push_raw(VK_LWIN, 0x5B, 0, false);
        assert_eq!(mask.sent(), 0);
        assert!(shared.pop().is_none());
    }

    #[test]
    fn the_layer_comes_back_when_the_heartbeat_does() {
        let mut r = rig();
        r.clock.set(10_000 + STALE_AFTER_MS + 1);
        r.alt_down();
        assert!(!r.tab_down());
        r.tab_up();
        r.shared.beat(false);
        assert!(r.tab_down(), "Alt+Tab is ours again");
    }

    #[test]
    fn a_full_screen_program_in_front_stands_the_switcher_down_but_the_windows_key_stays_ours() {
        let mut r = rig();
        r.shared.beat(true);
        // Alt+Tab is Windows' own over a game
        r.alt_down();
        assert!(!r.tab_down());
        r.tab_up();
        r.alt_up();
        assert_eq!(r.posted(), vec![], "the switcher was not asked for");
        // the Windows key opens OUR Start there too: the mask keeps Windows' Start shut, the tap is posted
        r.win_down(VK_LWIN);
        r.win_up(VK_LWIN);
        assert_eq!(r.mask.sent(), 1);
        assert_eq!(r.posted(), vec![Posted::StartTap]);
        // and nothing changes for it when the program leaves
        r.shared.beat(false);
        r.win_down(VK_LWIN);
        r.win_up(VK_LWIN);
        assert_eq!(r.posted(), vec![Posted::StartTap]);
        r.alt_down();
        assert!(r.tab_down(), "the switcher is back when the program leaves");
    }

    #[test]
    fn a_remote_desktop_client_in_front_keeps_alt_tab_and_the_windows_key_for_the_remote_pc() {
        // issue 4182: Chrome Remote Desktop / mstsc in front, the keys belong to the remote session
        let mut r = rig();
        r.shared.set_remote(true);
        r.alt_down();
        assert!(!r.tab_down(), "Alt+Tab passes to the remote client");
        r.tab_up();
        r.alt_up();
        r.win_down(VK_LWIN);
        r.win_up(VK_LWIN);
        assert_eq!(r.posted(), vec![], "neither our switcher nor our Start was asked for");
        assert_eq!(r.mask.sent(), 0, "the Windows key was not masked, the client gets a plain tap");
        // the client leaves the front: both are ours again
        r.shared.set_remote(false);
        r.win_down(VK_LWIN);
        r.win_up(VK_LWIN);
        assert_eq!(r.posted(), vec![Posted::StartTap]);
        r.alt_down();
        assert!(r.tab_down());
    }

    #[test]
    fn a_chord_that_began_while_the_switcher_stood_down_stays_windows_own_until_alt_is_released() {
        let mut r = rig();
        r.shared.beat(true);
        r.alt_down();
        assert!(!r.tab_down(), "a full-screen program in front: Windows' switcher answers");
        r.tab_up();
        // Windows' switcher is the window in front now, so the stand-down is over, with Alt still held
        r.shared.beat(false);
        assert!(!r.tab_down(), "the same hold: the second Tab is Windows' too");
        r.tab_up();
        assert!(!r.tab_down());
        r.tab_up();
        r.alt_up();
        assert_eq!(r.posted(), vec![], "our switcher was never asked for");
        // the next chord is ours again
        r.alt_down();
        assert!(r.tab_down());
    }

    #[test]
    fn log_only_decides_and_posts_but_swallows_nothing_and_sends_nothing() {
        let mut r = rig_with(true, true, true);
        r.win_down(VK_LWIN);
        assert!(!r.win_up(VK_LWIN));
        r.alt_down();
        assert!(!r.tab_down(), "log-only: the Tab reaches Windows");
        assert!(!r.tab_up());
        assert!(!r.alt_up());
        assert_eq!(r.mask.sent(), 0, "no mask key in log-only mode");
        let p = r.posted();
        assert_eq!(p[0], Posted::StartTap, "the decision is posted, so that it can be logged");
        assert!(matches!(p[1], Posted::Chord { effect: Effect::Open { .. }, .. }));
    }

    #[test]
    fn when_the_switcher_could_not_be_opened_the_chord_is_given_up_at_once() {
        let mut r = rig();
        r.alt_down();
        assert!(r.tab_down());
        let seq = match r.posted()[0] {
            Posted::Chord { seq, .. } => seq,
            other => panic!("{other:?}"),
        };
        // the interface says: could not open
        r.shared.give_up(seq);
        assert!(r.tab_up(), "the press was swallowed: its release is too");
        assert!(!r.tab_down(), "and from now on the Tab goes to Windows");
        assert!(!r.key(GRAVE, SCAN_GRAVE, true, true));
        r.tab_up();
        assert!(!r.alt_up());
        assert_eq!(r.mask.sent(), 1, "the Tab that was swallowed still needs the Alt release masked");
        assert_eq!(r.posted(), vec![], "nothing more is posted");
        // after Alt is let go the next Alt+Tab is ours again
        r.alt_down();
        assert!(r.tab_down());
    }

    #[test]
    fn alt_tab_started_behind_uipi_gives_the_hold_to_windows_until_alt_is_released() {
        let mut r = rig();
        // Alt down and the first Tab were hidden by UIPI (elevated foreground window); Windows' own Alt+Tab opened
        // and took focus, so the hook sees the second Tab with LLKHF_ALTDOWN while neither Alt key is tracked as held.
        assert!(!r.tab_down(), "second Tab passes to Windows' switcher");
        assert!(!r.tab_up());
        assert!(!r.tab_down(), "further Tabs in the same hold also pass");
        assert!(!r.tab_up());
        assert_eq!(r.posted(), vec![], "our switcher is never opened");
        assert_eq!(r.mask.sent(), 0);
        // once Alt is released, the next ordinary Alt+Tab is ours again
        assert!(!r.alt_up());
        r.alt_down();
        assert!(r.tab_down());
        assert!(matches!(r.posted().as_slice(), [Posted::Chord { effect: Effect::Open { .. }, .. }]));
    }

    #[test]
    fn a_switcher_that_closes_by_itself_ends_the_chord_and_the_next_tab_opens_a_new_one() {
        let mut r = rig();
        r.alt_down();
        r.tab_down();
        r.tab_up();
        let seq = match r.posted()[0] {
            Posted::Chord { seq, .. } => seq,
            other => panic!("{other:?}"),
        };
        r.shared.chord_closed(seq); // a click chose a card
        assert!(r.tab_down(), "still Alt+Tab, and it is a new opening");
        let p = r.posted();
        assert!(matches!(p[0], Posted::Chord { effect: Effect::Open { .. }, seq: 2 }), "{p:?}");
    }

    #[test]
    fn a_late_close_of_an_older_opening_does_not_end_the_newer_one() {
        let mut r = rig();
        r.alt_down();
        r.tab_down();
        r.tab_up();
        r.key(ESC, 0x01, true, true); // cancelled: the chord is closed
        r.key(ESC, 0x01, false, true);
        r.tab_down(); // a second opening, number 2
        r.tab_up();
        r.shared.chord_closed(1); // the first switcher's "closed" arrives late
        assert!(r.key(LEFT, 0x4B, true, true), "the second opening is still ours: the arrow moves in it");
    }

    #[test]
    fn switching_the_setting_off_in_the_middle_of_a_chord_closes_it_tells_the_interface_and_passes_new_keys() {
        let mut r = rig();
        r.alt_down();
        r.tab_down();
        r.tab_up();
        let _ = r.posted();
        r.shared.set_wanted(true, false);
        assert!(!r.key(LEFT, 0x4B, true, true));
        assert_eq!(r.posted(), vec![Posted::Lost]);
        assert!(!r.alt_up());
        assert_eq!(r.mask.sent(), 1, "the Tab that was swallowed still needs the mask");
    }

    #[test]
    fn altgr_and_ctrl_alt_tab_are_not_the_chord() {
        let mut r = rig();
        // AltGr: a right Alt with a Ctrl Windows makes up
        r.feed.push_raw(VK_LCONTROL, 0x1D, 0, true);
        r.feed.push_raw(VK_RMENU, SCAN_ALT, ALT_DOWN, true);
        assert!(!r.key(GRAVE, SCAN_GRAVE, true, true), "AltGr + the key above Tab types its character");
        assert!(!r.key(VK_TAB, SCAN_TAB, true, true), "Ctrl+Alt+Tab is Windows' own");
        assert_eq!(r.posted(), vec![]);
    }

    #[test]
    fn injected_alt_tab_is_ignored() {
        let mut r = rig();
        assert!(!r.feed.push_raw(VK_TAB, SCAN_TAB, ALT_DOWN | LLKHF_INJECTED, true));
        assert_eq!(r.posted(), vec![]);
        assert_eq!(r.mask.sent(), 0);
    }

    #[test]
    fn a_plain_alt_press_and_release_is_left_alone() {
        let mut r = rig();
        r.alt_down();
        assert!(!r.alt_up());
        assert_eq!(r.mask.sent(), 0, "no Tab was swallowed: the program's own menu-bar behaviour stays");
    }

    #[test]
    fn a_swallowed_keys_release_is_swallowed_also_when_ctrl_went_down_in_between_and_the_next_plain_press_and_release_pass() {
        // Ctrl pressed in the middle of the chord turns a PRESS into another key for the chord (Ctrl+Alt+Tab is Windows' own), but a
        // release must be found by the key it is: otherwise the release of a swallowed press passes (the system gets a release with
        // no press) and the stale mark swallows the release of a later, plain press (the system believes the key is held).
        for (vk, scan) in [(VK_TAB, SCAN_TAB), (LEFT, 0x4B), (ESC, 0x01)] {
            let mut r = rig();
            r.alt_down();
            assert!(r.tab_down(), "Alt+Tab opens the chord");
            if vk != VK_TAB {
                r.tab_up();
                assert!(r.key(vk, scan, true, true), "the open chord swallows its key");
            }
            r.feed.push_raw(VK_LCONTROL, 0x1D, ALT_DOWN, true);
            assert!(r.key(vk, scan, false, true), "its press never reached the program: neither may its release, Ctrl or not");
            r.feed.push_raw(VK_LCONTROL, 0x1D, ALT_DOWN, false);
            r.alt_up();
            assert!(!r.key(vk, scan, true, false), "a later plain press passes");
            assert!(!r.key(vk, scan, false, false), "and its release passes: the system must not believe the key is still held");
        }
    }

    #[test]
    fn a_windows_key_held_across_a_stand_down_is_not_a_tap_when_it_is_released_after_the_layer_is_back() {
        // Win+arrow (snapping) with the key's auto-repeat: the layer stood down in the middle (stale beat), so the arrow was never
        // seen; the first auto-repeat after it came back must not look like a fresh clean press.
        let mut r = rig();
        r.win_down(VK_LWIN);
        r.clock.set(10_000 + STALE_AFTER_MS + 500);
        r.win_down(VK_LWIN); // auto-repeat while standing down
        r.key(LEFT, 0x4B, true, false);
        r.key(LEFT, 0x4B, false, false);
        r.shared.beat(false); // the interface is back
        r.win_down(VK_LWIN); // auto-repeat
        assert!(!r.win_up(VK_LWIN));
        assert_eq!(r.mask.sent(), 0, "no mask: Windows' own Start is not ours to touch for a chord");
        assert_eq!(r.posted(), vec![]);
        // and the layer is usable at once
        r.win_down(VK_LWIN);
        r.win_up(VK_LWIN);
        assert_eq!(r.posted(), vec![Posted::StartTap]);
    }

    #[test]
    fn a_windows_key_pressed_while_the_layer_stands_down_and_released_after_it_is_back_is_not_a_tap() {
        let mut r = rig();
        r.clock.set(10_000 + STALE_AFTER_MS + 500); // the interface is stuck: standing down
        r.win_down(VK_LWIN);
        r.shared.beat(false); // and back
        assert!(!r.win_up(VK_LWIN));
        assert_eq!(r.posted(), vec![], "its press was not ours to see");
        assert_eq!(r.mask.sent(), 0);
    }

    // ---------------------------------------------------------------- what the layer believes (for the watchdog)

    #[test]
    fn the_belief_follows_the_keys_that_reached_the_system_and_not_the_swallowed_ones() {
        let mut r = rig();
        r.alt_down();
        assert_eq!(r.shared.believed(), Tracked { win: false, alt: true });
        r.tab_down();
        r.tab_up();
        r.alt_up();
        assert_eq!(r.shared.believed(), Tracked::default());
        r.win_down(VK_RWIN);
        assert!(r.shared.believed().win);
        r.win_up(VK_RWIN);
        assert!(!r.shared.believed().win);
    }

    #[test]
    fn injected_keys_count_for_the_belief_because_the_keyboards_state_follows_them() {
        let mut r = rig();
        r.feed.push_raw(VK_LMENU, SCAN_ALT, LLKHF_INJECTED | ALT_DOWN, true);
        assert!(r.shared.believed().alt);
        r.feed.push_raw(VK_LMENU, SCAN_ALT, LLKHF_INJECTED, false);
        assert!(!r.shared.believed().alt);
    }

    #[test]
    fn a_mask_the_system_refuses_is_counted_and_the_layer_goes_on() {
        let mut r = rig();
        r.mask.refuse.store(true, std::sync::atomic::Ordering::Relaxed);
        r.win_down(VK_LWIN);
        assert!(!r.win_up(VK_LWIN), "the release still passes");
        assert_eq!(r.shared.mask_failures(), 1);
        assert_eq!(r.posted(), vec![Posted::StartTap]);
    }

    #[test]
    fn a_layer_is_plain_data_and_ids_and_codes_are_the_only_state_it_keeps() {
        fn is_send<T: Send>() {}
        is_send::<KeyLayer>();
    }

    // ---------------------------------------------------------------- Win+E and Win+D (rule 8)

    const KEY_E: u32 = 0x45;
    const KEY_D: u32 = 0x44;
    const SCAN_E: u32 = 0x12;
    const SCAN_D: u32 = 0x20;

    fn combo_rig(log_only: bool) -> Rig {
        let r = rig_with(true, false, log_only);
        r.shared.set_combos(true);
        r
    }

    #[test]
    fn win_and_tab_opens_the_switcher_only_with_no_explorer() {
        // issue 2731: with no Explorer, Task View is not there and Win+Tab did nothing
        use crate::winkey::Combo;
        for shell in [false, true] {
            let mut r = combo_rig(false);
            r.shared.set_combos(shell);
            assert!(!r.win_down(VK_LWIN));
            assert_eq!(r.feed.push_raw(0x09, 0x0F, 0, true), shell, "the press of Tab is taken in shell mode only");
            assert_eq!(r.feed.push_raw(0x09, 0x0F, 0, false), shell);
            assert!(!r.win_up(VK_LWIN));
            if shell {
                assert_eq!(r.posted(), vec![Posted::WinCombo(Combo::TaskView)]);
            } else {
                assert!(r.posted().is_empty(), "beside Explorer Win+Tab stays Task View");
            }
        }
    }

    #[test]
    fn emoji_alone_never_claims_start_clipboard_or_layout() {
        use crate::shellhost::input_panel::View;
        use crate::winkey::Combo;

        let mut r = rig_with(false, false, false);
        r.shared.set_emoji(true);
        for vk in [VK_V, VK_SPACE, VK_TAB, VK_E] {
            r.win_down(VK_LWIN);
            assert!(!r.key(vk, 0, true, false));
            assert!(!r.key(vk, 0, false, false));
            r.win_up(VK_LWIN);
        }
        r.win_down(VK_LWIN);
        r.win_up(VK_LWIN);
        assert!(r.posted().is_empty());
        r.win_down(VK_RWIN);
        assert!(r.key(VK_OEM_PERIOD, 0x34, true, false));
        assert!(r.key(VK_OEM_PERIOD, 0x34, true, false));
        r.shared.set_emoji(false);
        assert!(r.key(VK_OEM_PERIOD, 0x34, false, false));
        r.win_up(VK_RWIN);
        assert_eq!(r.mask.sent(), 0, "the hook only posts");
        assert_eq!(r.posted(), vec![Posted::WinCombo(Combo::InputPanel(View::Emoji))]);
        assert_eq!(r.mask.sent(), 1);
    }

    #[test]
    fn emoji_fails_open_for_remote_stale_and_injected_input() {
        let mut r = rig_with(false, false, false);
        r.shared.set_emoji(true);
        for case in 0..5 {
            r.shared.beat(case == 0);
            r.shared.set_remote(case == 1);
            if case == 2 {
                r.clock.set(r.clock.now_ms() + STALE_AFTER_MS + 1);
            }
            if case == 4 {
                r.shared.delivery_failed();
            }
            r.win_down(VK_LWIN);
            let flags = if case == 3 { LLKHF_INJECTED } else { 0 };
            assert!(!r.feed.push_raw(VK_OEM_PERIOD, 0x34, flags, true));
            assert!(!r.feed.push_raw(VK_OEM_PERIOD, 0x34, flags, false));
            r.win_up(VK_LWIN);
        }
        assert_eq!(r.mask.sent(), 0);
        assert!(r.posted().is_empty());
    }

    #[test]
    fn an_undeliverable_period_passes_without_masking() {
        let mut r = rig_with(false, false, false);
        r.shared.set_emoji(true);
        for _ in 0..super::super::queue::CAPACITY {
            assert!(r.shared.try_post(Posted::StartTap));
        }
        r.win_down(VK_LWIN);
        assert!(!r.key(VK_OEM_PERIOD, 0x34, true, false));
        assert!(!r.key(VK_OEM_PERIOD, 0x34, false, false));
        assert_eq!(r.mask.sent(), 0);
    }

    #[test]
    fn clipboard_only_can_search_after_selecting_emoji_without_claiming_win_period() {
        use super::PanelMode;
        let mut r = rig_with(false, false, false);
        r.shared.set_panel_session(1, PanelMode::Clipboard);
        assert!(!r.shared.emoji_on());
        assert!(r.key(0x2e, 0, true, false));
        assert!(r.shared.switch_panel(1, 2, PanelMode::Search));
        assert!(r.key(0x2e, 0, false, false));
        assert!(r.key(A, 0, true, false));
        assert!(r.shared.switch_panel(2, 3, PanelMode::Browse));
        assert!(r.shared.renew_emoji(3));
        assert!(r.key(A, 0, true, false));
        assert!(r.key(A, 0, false, false));
        assert!(!r.key(A, 0, true, false));
        assert_eq!(r.shared.emoji_session(), 0);
        assert!(!r.shared.switch_panel(3, 4, PanelMode::Search));
        assert!(matches!(r.posted().as_slice(), [
            Posted::EmojiKey { key: EmojiKey::Nav(ClipKey::Delete), session: 1 },
            Posted::EmojiKey { key: EmojiKey::Text { .. }, session: 2 }
        ]));
        r.shared.set_panel_session(5, PanelMode::Clipboard);
        assert!(!r.key(0x08, 0, true, false));
        assert!(!r.shared.renew_emoji(5));
    }

    #[test]
    fn only_tab_accepts_shift_in_the_grid() {
        let mut r = rig_with(false, false, false);
        r.shared.set_emoji(true);
        r.shared.set_emoji_session(9);
        assert!(!r.key(VK_LSHIFT, 0x2A, true, false));
        assert!(!r.key(LEFT, 0x4B, true, false));
        assert!(!r.key(LEFT, 0x4B, false, false));
        assert!(r.key(VK_TAB, SCAN_TAB, true, false));
        assert!(!r.key(VK_LSHIFT, 0x2A, false, false));
        r.shared.set_emoji_session(0);
        assert!(r.key(VK_TAB, SCAN_TAB, false, false));
        assert_eq!(r.posted(), vec![Posted::EmojiKey { key: EmojiKey::BackTab, session: 9 }]);
    }

    #[test]
    fn emoji_takes_altgr_but_leaves_shortcuts_and_ime_keys_alone() {
        let mut r = rig_with(false, false, false);
        r.shared.set_emoji(true);
        r.shared.set_emoji_session(3);
        assert!(!r.key(VK_LCONTROL, 0, true, false));
        assert!(!r.key(A, 0, true, false));
        assert!(!r.key(A, 0, false, false));
        assert!(!r.alt_down());
        assert!(!r.key(A, 0, true, true));
        assert!(!r.key(A, 0, false, true));
        assert!(!r.alt_up());
        assert!(!r.key(VK_RMENU, SCAN_ALT, true, true));
        assert!(r.key(A, 0x1e, true, true));
        assert!(r.key(A, 0x1e, true, true));
        let posts = r.posted();
        assert_eq!(posts.len(), 2);
        assert!(matches!(posts[0], Posted::EmojiKey { key: EmojiKey::Text { altgr: true, .. }, session: 3 }));
        assert!(!r.key(0xe5, 0, true, false));
        assert!(!r.shared.renew_emoji(3));
        assert!(r.key(A, 0x1e, false, false));
    }

    #[test]
    fn text_releases_follow_their_press_and_overflow_stops_capture() {
        let mut r = rig_with(false, false, false);
        r.shared.set_emoji(true);
        r.shared.set_emoji_session(3);
        assert!(!r.feed.push_raw(A, 0, LLKHF_INJECTED, true));
        assert!(!r.feed.push_raw_late(A, 0, 0, true));
        assert!(r.key(A, 0, true, false));
        r.shared.set_emoji_session(4);
        assert!(r.key(A, 0, true, false));
        assert!(r.key(A, 0, false, false));
        assert_eq!(r.posted().len(), 1);
        for _ in 0..super::super::queue::CAPACITY {
            assert!(r.key(0x08, 0, true, false));
        }
        assert!(!r.key(A, 0, true, false));
        assert_eq!(r.shared.emoji_session(), 0);
        assert!(!r.shared.renew_emoji(4));
        assert!(r.key(0x08, 0, false, false));
    }

    #[test]
    fn emoji_navigation_is_leased_and_repeats_stay_with_their_opening() {
        let mut r = rig_with(false, false, false);
        r.shared.set_emoji(true);
        r.shared.set_emoji_session(7);
        assert!(r.key(LEFT, 0, true, false));
        r.shared.set_emoji_session(8);
        assert!(r.key(LEFT, 0, true, false));
        assert!(r.key(LEFT, 0, false, false));
        assert!(r.key(VK_TAB, SCAN_TAB, true, false));
        assert!(r.key(VK_TAB, SCAN_TAB, false, false));
        assert!(r.key(A, 0, true, false));
        assert_eq!(r.posted(), vec![
            Posted::EmojiKey { key: EmojiKey::Nav(ClipKey::Left), session: 7 },
            Posted::EmojiKey { key: EmojiKey::Nav(ClipKey::Tab), session: 8 },
            Posted::EmojiKey { key: EmojiKey::Text { vk: 65, scan: 0, extended: false, shift: false, altgr: false, caps: false, num: false }, session: 8 },
        ]);
        r.clock.set(r.clock.now_ms() + super::super::shared::CLIP_LEASE_MS);
        r.shared.beat(false);
        assert_eq!(r.shared.emoji_session(), 0);
        assert!(!r.key(LEFT, 0, true, false));
    }

    #[test]
    fn explorer_shortcuts_are_independent_and_a_release_follows_its_press() {
        use crate::shellhost::input_panel::View;
        use crate::winkey::Combo;
        for emoji in [false, true] {
            for history in [false, true] {
                for (vk, take, view) in [(VK_OEM_PERIOD, emoji, View::Emoji), (VK_V, history, View::Clipboard)] {
                    let mut r = rig_with(false, false, false);
                    r.shared.set_emoji(emoji);
                    r.shared.set_history(history);
                    assert!(!r.win_down(VK_LWIN));
                    assert_eq!(r.key(vk, 0, true, false), take);
                    r.shared.set_history(false);
                    r.shared.set_emoji(false);
                    assert_eq!(r.key(vk, 0, true, false), take);
                    assert_eq!(r.key(vk, 0, false, false), take);
                    assert!(!r.win_up(VK_LWIN));
                    let expected = take.then_some(Posted::WinCombo(Combo::InputPanel(view)));
                    assert_eq!(r.posted(), expected.into_iter().collect::<Vec<_>>());
                    assert_eq!(r.mask.sent(), u32::from(take));
                }
            }
        }
    }

    #[test]
    fn clipboard_beside_explorer_passes_when_delivery_is_unsafe() {
        for case in 0..5 {
            let mut r = rig_with(false, false, case == 0);
            r.shared.set_history(true);
            match case {
                1 => r.shared.set_remote(true),
                2 => r.shared.beat(true),
                3 => r.clock.set(r.clock.now_ms() + STALE_AFTER_MS + 1),
                4 => r.shared.delivery_failed(),
                _ => {}
            }
            r.win_down(VK_LWIN);
            assert!(!r.key(VK_V, 0, true, false));
            assert!(!r.key(VK_V, 0, false, false));
            r.win_up(VK_LWIN);
            assert_eq!(r.posted().len(), usize::from(case == 0));
            assert_eq!(r.mask.sent(), 0);
        }
    }

    #[test]
    fn a_failed_fallback_yields_only_its_own_shortcut_and_ends_capture() {
        use crate::shellhost::input_panel::View;
        let mut r = rig_with(false, false, false);
        r.shared.set_emoji(true);
        r.shared.set_history(true);
        r.shared.panel_failed(View::Emoji);
        r.shared.set_emoji_session(4);
        r.win_down(VK_LWIN);
        assert!(!r.key(VK_OEM_PERIOD, 0, true, false));
        assert!(!r.key(VK_OEM_PERIOD, 0, false, false));
        assert!(!r.shared.renew_emoji(4));
        r.win_up(VK_LWIN);
        r.win_down(VK_LWIN);
        assert!(r.key(VK_V, 0, true, false));
        assert!(r.key(VK_V, 0, false, false));
    }

    #[test]
    fn without_overrides_only_the_shell_takes_the_panel_shortcuts() {
        use crate::shellhost::input_panel::View;
        use crate::winkey::Combo;

        for (key, scan, view) in [(VK_OEM_PERIOD, 0x34, View::Emoji), (VK_V, 0x2F, View::Clipboard)] {
            for shell in [false, true] {
                let mut r = combo_rig(false);
                r.shared.set_combos(shell);
                assert!(!r.win_down(VK_LWIN));
                assert_eq!(r.feed.push_raw(key, scan, 0, true), shell);
                assert_eq!(r.feed.push_raw(key, scan, 0, true), shell, "repeat follows the press");
                assert_eq!(r.feed.push_raw(key, scan, 0, false), shell, "release follows the press");
                if !shell {
                    r.shared.set_digits(true);
                    assert!(!r.feed.push_raw(0x33, 0x04, 0, true), "the same Windows-key hold cannot start a dock chord");
                    assert!(!r.feed.push_raw(0x33, 0x04, 0, false));
                }
                assert!(!r.win_up(VK_LWIN));
                if shell {
                    assert_eq!(r.posted(), vec![Posted::WinCombo(Combo::InputPanel(view))]);
                } else {
                    assert!(r.posted().is_empty());
                }
                assert_eq!(r.mask.sent(), u32::from(shell));
            }
        }
    }

    #[test]
    fn win_and_e_takes_the_e_posts_the_chord_masks_once_and_never_opens_start() {
        let mut r = combo_rig(false);
        assert!(!r.win_down(VK_LWIN));
        assert!(r.feed.push_raw(KEY_E, SCAN_E, 0, true), "the press of E is swallowed");
        assert_eq!(r.mask.sent(), 1, "the mask goes in while the Windows key is down, so Windows' Start does not open on its release");
        assert!(r.feed.push_raw(KEY_E, SCAN_E, 0, true), "the auto-repeat is swallowed too");
        assert!(r.feed.push_raw(KEY_E, SCAN_E, 0, false), "the release follows the press");
        assert!(!r.win_up(VK_LWIN), "the Windows key itself always passes");
        assert_eq!(r.posted(), vec![Posted::WinCombo(crate::winkey::machine::Combo::Explorer)], "one chord, and no StartTap");
        assert_eq!(r.mask.sent(), 1);
        // the next ordinary tap is a tap again
        r.win_down(VK_LWIN);
        r.win_up(VK_LWIN);
        assert_eq!(r.posted(), vec![Posted::StartTap]);
        assert_eq!(r.mask.sent(), 2);
    }

    /// rustyfiles is the default file manager and no other key setting is on (issue 44): Win+E alone is taken, the Windows key's tap and
    /// the other chords stay Windows'.
    #[test]
    fn with_win_e_alone_only_win_e_is_taken_and_the_tap_and_win_d_stay_windows() {
        let mut r = rig_with(false, false, false);
        r.shared.set_win_e(true);
        r.win_down(VK_LWIN);
        assert!(r.feed.push_raw(KEY_E, SCAN_E, 0, true), "the press of E is swallowed");
        assert!(r.feed.push_raw(KEY_E, SCAN_E, 0, false));
        assert!(!r.win_up(VK_LWIN), "the Windows key itself passes");
        assert_eq!(r.posted(), vec![Posted::WinCombo(crate::winkey::machine::Combo::Explorer)]);
        assert_eq!(r.mask.sent(), 1, "masked, so Windows' Start does not open on the release");
        // a tap alone: Windows' Start, untouched (no mask, no post)
        r.win_down(VK_LWIN);
        assert!(!r.win_up(VK_LWIN));
        assert!(r.posted().is_empty(), "no StartTap");
        assert_eq!(r.mask.sent(), 1);
        // Win+D is Windows'
        r.win_down(VK_LWIN);
        assert!(!r.feed.push_raw(KEY_D, SCAN_D, 0, true), "the press of D passes");
        r.feed.push_raw(KEY_D, SCAN_D, 0, false);
        r.win_up(VK_LWIN);
        assert!(r.posted().is_empty());
    }

    /// Win+1 .. Win+9 open the dock's apps when the dock stands in for the taskbar (issue 91), beside Explorer too: with the digits on,
    /// Win+3 is taken and the release of 3 with it; with them off it is Windows'.
    #[test]
    fn win_and_a_digit_is_taken_only_while_the_digits_are_on() {
        use crate::winkey::machine::Combo;
        let (key_3, scan_3) = (0x33, 0x04);
        let mut r = rig_with(true, false, false);
        r.shared.set_digits(true);
        r.win_down(VK_LWIN);
        assert!(r.feed.push_raw(key_3, scan_3, 0, true), "the press of 3 is swallowed");
        assert!(r.feed.push_raw(key_3, scan_3, 0, false), "and its release");
        r.win_up(VK_LWIN);
        assert_eq!(r.posted(), vec![Posted::WinCombo(Combo::App(2))]);
        // Win+0 is the tenth app (issue 2701)
        r.win_down(VK_LWIN);
        assert!(r.feed.push_raw(0x30, 0x0B, 0, true), "the press of 0 is swallowed");
        assert!(r.feed.push_raw(0x30, 0x0B, 0, false));
        r.win_up(VK_LWIN);
        assert_eq!(r.posted(), vec![Posted::WinCombo(Combo::App(9))]);
        r.shared.set_digits(false);
        r.win_down(VK_LWIN);
        assert!(!r.feed.push_raw(key_3, scan_3, 0, true), "off: the press of 3 passes");
        r.feed.push_raw(key_3, scan_3, 0, false);
        r.win_up(VK_LWIN);
        assert!(r.posted().is_empty());
    }

    /// Win+S and Win+Q open the dock's search when Settings asks for it, beside Explorer too; otherwise they are Windows' search,
    /// also while the other chords are ours (no Explorer).
    #[test]
    fn win_s_and_win_q_are_taken_only_while_the_search_is_on() {
        use crate::winkey::machine::{Combo, VK_Q};
        const SCAN_Q: u32 = 0x10;
        let mut r = combo_rig(false);
        for (key, scan) in [(KEY_S, SCAN_S), (VK_Q, SCAN_Q)] {
            r.win_down(VK_LWIN);
            assert!(!r.feed.push_raw(key, scan, 0, true), "off: {key:#x} passes");
            r.feed.push_raw(key, scan, 0, false);
            r.win_up(VK_LWIN);
        }
        assert!(r.posted().is_empty());
        r.shared.set_search(true);
        for (key, scan) in [(KEY_S, SCAN_S), (VK_Q, SCAN_Q)] {
            r.win_down(VK_LWIN);
            assert!(r.feed.push_raw(key, scan, 0, true), "on: the press of {key:#x} is swallowed");
            assert!(r.feed.push_raw(key, scan, 0, false), "and its release");
            r.win_up(VK_LWIN);
        }
        assert_eq!(r.posted(), vec![Posted::WinCombo(Combo::Search), Posted::WinCombo(Combo::Search)]);
        // Win+Shift+S stays the snip
        r.win_down(VK_LWIN);
        r.feed.push_raw(VK_LSHIFT, SCAN_SHIFT, 0, true);
        assert!(r.feed.push_raw(KEY_S, SCAN_S, 0, true));
        r.feed.push_raw(KEY_S, SCAN_S, 0, false);
        r.feed.push_raw(VK_LSHIFT, SCAN_SHIFT, 0, false);
        r.win_up(VK_LWIN);
        assert_eq!(r.posted(), vec![Posted::WinCombo(Combo::Snip)]);
    }

    /// Win+A and Win+N open the dock's control centre and notifications while the dock says so (each on its own), and are Windows'
    /// otherwise, also while the other chords are ours (no Explorer: nothing answers them then, but that is the dock's setting to make).
    #[test]
    fn win_a_and_win_n_are_taken_only_while_their_panel_is_the_docks() {
        use crate::winkey::machine::{Combo, VK_A, VK_N};
        const SCAN_A: u32 = 0x1E;
        const SCAN_N: u32 = 0x31;
        let mut r = combo_rig(false);
        for (key, scan) in [(VK_A, SCAN_A), (VK_N, SCAN_N)] {
            r.win_down(VK_LWIN);
            assert!(!r.feed.push_raw(key, scan, 0, true), "off: {key:#x} passes");
            r.feed.push_raw(key, scan, 0, false);
            r.win_up(VK_LWIN);
        }
        assert!(r.posted().is_empty());
        r.shared.set_panels(true, false);
        r.win_down(VK_LWIN);
        assert!(r.feed.push_raw(VK_A, SCAN_A, 0, true), "the control centre is ours: Win+A is swallowed");
        assert!(r.feed.push_raw(VK_A, SCAN_A, 0, false), "and its release");
        r.win_up(VK_LWIN);
        r.win_down(VK_LWIN);
        assert!(!r.feed.push_raw(VK_N, SCAN_N, 0, true), "the notifications are not: Win+N passes");
        r.feed.push_raw(VK_N, SCAN_N, 0, false);
        r.win_up(VK_LWIN);
        assert_eq!(r.posted(), vec![Posted::WinCombo(Combo::ControlCentre)]);
        r.shared.set_panels(false, true);
        r.win_down(VK_LWIN);
        assert!(r.feed.push_raw(VK_N, SCAN_N, 0, true));
        assert!(r.feed.push_raw(VK_N, SCAN_N, 0, false));
        r.win_up(VK_LWIN);
        assert_eq!(r.posted(), vec![Posted::WinCombo(Combo::Notifications)]);
    }

    #[test]
    fn a_second_chord_in_the_same_hold_is_taken_with_no_second_mask() {
        let mut r = combo_rig(false);
        r.win_down(VK_RWIN);
        assert!(r.feed.push_raw(KEY_E, SCAN_E, 0, true));
        r.feed.push_raw(KEY_E, SCAN_E, 0, false);
        assert!(r.feed.push_raw(KEY_D, SCAN_D, 0, true));
        r.feed.push_raw(KEY_D, SCAN_D, 0, false);
        r.win_up(VK_RWIN);
        use crate::winkey::machine::Combo;
        assert_eq!(r.posted(), vec![Posted::WinCombo(Combo::Explorer), Posted::WinCombo(Combo::Desktop)]);
        assert_eq!(r.mask.sent(), 1, "one mask for the hold");
    }

    #[test]
    fn the_release_of_a_taken_key_is_swallowed_even_after_the_layer_stood_down() {
        let mut r = combo_rig(false);
        r.win_down(VK_LWIN);
        assert!(r.feed.push_raw(KEY_E, SCAN_E, 0, true));
        r.clock.set(10_000 + STALE_AFTER_MS + 10);
        assert!(r.feed.push_raw(KEY_E, SCAN_E, 0, false), "a key that was swallowed down never comes up in the program");
        // the next E is not tracked any more: while standing down it passes
        assert!(!r.feed.push_raw(KEY_E, SCAN_E, 0, true));
        assert!(!r.feed.push_raw(KEY_E, SCAN_E, 0, false));
        r.win_up(VK_LWIN);
    }

    #[test]
    fn with_the_chords_not_ours_every_key_passes_and_nothing_is_masked() {
        // the setting for the chords is off (an Explorer shell answers them itself)
        let mut r = rig_with(true, false, false);
        r.win_down(VK_LWIN);
        assert!(!r.feed.push_raw(KEY_E, SCAN_E, 0, true));
        assert!(!r.feed.push_raw(KEY_E, SCAN_E, 0, false));
        r.win_up(VK_LWIN);
        assert_eq!(r.mask.sent(), 0);
        assert_eq!(r.posted(), vec![]);
        // and with the Windows-key setting off altogether, the chords are not looked at either
        let mut r = rig_with(false, true, false);
        r.shared.set_combos(true);
        r.win_down(VK_LWIN);
        assert!(!r.feed.push_raw(KEY_E, SCAN_E, 0, true));
        r.win_up(VK_LWIN);
        assert_eq!(r.posted(), vec![]);
    }

    #[test]
    fn other_chords_a_shifted_chord_and_a_programs_own_key_are_not_ours() {
        let mut r = combo_rig(false);
        // Win+Shift+E
        r.win_down(VK_LWIN);
        r.feed.push_raw(VK_LSHIFT, 0x2A, 0, true);
        assert!(!r.feed.push_raw(KEY_E, SCAN_E, 0, true));
        r.feed.push_raw(KEY_E, SCAN_E, 0, false);
        r.feed.push_raw(VK_LSHIFT, 0x2A, 0, false);
        r.win_up(VK_LWIN);
        // Win+L, Win+K (Win+Tab is ours with no Explorer since issue 2731: see `win_and_tab_opens_the_switcher_only_with_no_explorer`)
        for key in [0x4C, 0x4B] {
            r.win_down(VK_LWIN);
            assert!(!r.feed.push_raw(key, 0x1E, 0, true));
            r.feed.push_raw(key, 0x1E, 0, false);
            r.win_up(VK_LWIN);
        }
        // an E a program sent while the Windows key is held
        r.win_down(VK_LWIN);
        assert!(!r.feed.push_raw(KEY_E, SCAN_E, LLKHF_INJECTED, true));
        r.feed.push_raw(KEY_E, SCAN_E, LLKHF_INJECTED, false);
        r.win_up(VK_LWIN);
        // (a key a program sent while the Windows key is held makes the hold a chord, as it does for Windows' own Start: a hotkey
        // daemon sends one in place of the key it took, issue 2308; it is still not answered as a chord of ours)
        assert!(r.posted().is_empty());
        assert_eq!(r.mask.sent(), 0);
    }

    #[test]
    fn in_log_only_mode_the_chord_is_posted_and_nothing_is_swallowed_or_sent() {
        let mut r = combo_rig(true);
        r.win_down(VK_LWIN);
        assert!(!r.feed.push_raw(KEY_E, SCAN_E, 0, true));
        assert!(!r.feed.push_raw(KEY_E, SCAN_E, 0, false));
        r.win_up(VK_LWIN);
        assert_eq!(r.mask.sent(), 0);
        assert_eq!(r.posted(), vec![Posted::WinCombo(crate::winkey::machine::Combo::Explorer)]);
    }

    #[test]
    fn a_mask_the_system_refused_is_counted_and_the_chord_still_works() {
        let mut r = combo_rig(false);
        r.mask.refuse.store(true, std::sync::atomic::Ordering::Relaxed);
        r.win_down(VK_LWIN);
        assert!(r.feed.push_raw(KEY_E, SCAN_E, 0, true));
        r.feed.push_raw(KEY_E, SCAN_E, 0, false);
        r.win_up(VK_LWIN);
        assert_eq!(r.shared.mask_failures(), 1);
        assert_eq!(r.posted().len(), 1);
    }

    #[test]
    fn the_same_chord_key_pressed_again_while_the_windows_key_is_still_held_is_taken_again() {
        // Hold Win, press E (a window opens), let go of E, press E again: the second press is a second chord, not an auto-repeat
        let mut r = combo_rig(false);
        r.win_down(VK_LWIN);
        assert!(r.feed.push_raw(KEY_E, SCAN_E, 0, true));
        assert!(r.feed.push_raw(KEY_E, SCAN_E, 0, true), "its auto-repeat is swallowed");
        assert!(r.feed.push_raw(KEY_E, SCAN_E, 0, false));
        assert!(r.feed.push_raw(KEY_E, SCAN_E, 0, true), "the second press is taken, not passed to the focused program");
        assert!(r.feed.push_raw(KEY_E, SCAN_E, 0, false));
        r.win_up(VK_LWIN);
        use crate::winkey::machine::Combo;
        assert_eq!(r.posted(), vec![Posted::WinCombo(Combo::Explorer), Posted::WinCombo(Combo::Explorer)]);
        assert_eq!(r.mask.sent(), 1, "still one mask for the hold");
    }

    #[test]
    fn a_key_up_a_program_sent_does_not_end_the_tracking_of_a_taken_key() {
        // A remote-input tool or an IME injects an E key-up while the user still holds E: the real repeats and the real release must
        // keep being swallowed (the press was)
        let mut r = combo_rig(false);
        r.win_down(VK_LWIN);
        assert!(r.feed.push_raw(KEY_E, SCAN_E, 0, true));
        r.feed.push_raw(KEY_E, SCAN_E, LLKHF_INJECTED, false);
        assert!(r.feed.push_raw(KEY_E, SCAN_E, 0, true), "the real auto-repeat after the synthetic key-up is still swallowed");
        assert!(r.feed.push_raw(KEY_E, SCAN_E, 0, false), "and the real release");
        // after the real release the key is free again
        assert!(!r.feed.push_raw(KEY_E, SCAN_E, 0, false), "a stray release now is nobody's to swallow");
        r.win_up(VK_LWIN);
    }

    #[test]
    fn a_windows_key_the_keyboard_says_is_up_does_not_make_a_typed_e_a_chord() {
        // The layer believes Win is down (its release was never seen: secure desktop, a stalled hook), the keyboard says it is up.
        let probe = Arc::new(crate::winkey::fakes::FakeProbe::default());
        let mut r = rig_probing(true, false, false, Some(probe.clone()));
        r.shared.set_combos(true);
        probe.set(VK_LWIN, true);
        r.win_down(VK_LWIN);
        probe.set(VK_LWIN, false); // released where the hook could not see it
        assert!(!r.feed.push_raw(KEY_E, SCAN_E, 0, true), "a typed e passes");
        assert!(!r.feed.push_raw(KEY_E, SCAN_E, 0, false));
        assert_eq!(r.mask.sent(), 0, "no mask is sent for a chord that never was");
        assert_eq!(r.posted(), vec![], "nothing is opened");
        // the belief was repaired: the hold is over for the layer, and the next tap is a tap
        r.win_down(VK_LWIN);
        probe.set(VK_LWIN, true);
        r.win_up(VK_LWIN);
        assert_eq!(r.posted(), vec![Posted::StartTap]);
    }

    #[test]
    fn a_windows_key_the_keyboard_says_is_down_still_makes_the_chord() {
        let probe = Arc::new(crate::winkey::fakes::FakeProbe::default());
        let mut r = rig_probing(true, false, false, Some(probe.clone()));
        r.shared.set_combos(true);
        probe.set(VK_LWIN, true);
        r.win_down(VK_LWIN);
        assert!(r.feed.push_raw(KEY_E, SCAN_E, 0, true));
        r.feed.push_raw(KEY_E, SCAN_E, 0, false);
        r.win_up(VK_LWIN);
        assert_eq!(r.posted(), vec![Posted::WinCombo(crate::winkey::machine::Combo::Explorer)]);
    }

    // ---------------------------------------------------------------- Win+Shift+S (rule 8)

    const KEY_S: u32 = 0x53;
    const SCAN_S: u32 = 0x1F;
    const SCAN_SHIFT: u32 = 0x2A;

    #[test]
    fn win_shift_s_takes_the_s_posts_the_snip_masks_once_lets_the_shift_and_the_windows_key_pass_and_never_opens_start() {
        use crate::winkey::machine::Combo;
        let mut r = combo_rig(false);
        assert!(!r.win_down(VK_LWIN));
        assert!(!r.feed.push_raw(VK_LSHIFT, SCAN_SHIFT, 0, true), "the Shift is never swallowed");
        assert!(r.feed.push_raw(KEY_S, SCAN_S, 0, true), "the press of S is swallowed");
        assert_eq!(r.mask.sent(), 1, "one mask while the Windows key is down, so Windows' Start does not open on its release");
        assert!(r.feed.push_raw(KEY_S, SCAN_S, 0, true), "the auto-repeat is swallowed too");
        assert!(r.feed.push_raw(KEY_S, SCAN_S, 0, false), "the release follows the press");
        assert!(!r.feed.push_raw(VK_LSHIFT, SCAN_SHIFT, 0, false));
        assert!(!r.win_up(VK_LWIN), "the Windows key itself always passes");
        assert_eq!(r.posted(), vec![Posted::WinCombo(Combo::Snip)], "one snip, and no StartTap");
        assert_eq!(r.mask.sent(), 1);
        // the next plain tap is a tap
        r.win_down(VK_LWIN);
        r.win_up(VK_LWIN);
        assert_eq!(r.posted(), vec![Posted::StartTap]);
    }

    #[test]
    fn shift_held_before_the_windows_key_is_the_snip_too() {
        use crate::winkey::machine::Combo;
        let mut r = combo_rig(false);
        assert!(!r.feed.push_raw(VK_LSHIFT, SCAN_SHIFT, 0, true));
        r.win_down(VK_RWIN);
        assert!(r.feed.push_raw(KEY_S, SCAN_S, 0, true));
        r.feed.push_raw(KEY_S, SCAN_S, 0, false);
        r.win_up(VK_RWIN);
        r.feed.push_raw(VK_LSHIFT, SCAN_SHIFT, 0, false);
        assert_eq!(r.posted(), vec![Posted::WinCombo(Combo::Snip)]);
        assert_eq!(r.mask.sent(), 1);
    }

    #[test]
    fn win_s_and_win_shift_e_and_win_ctrl_shift_s_pass_untouched() {
        let mut r = combo_rig(false);
        // Win+S: Windows' search
        r.win_down(VK_LWIN);
        assert!(!r.feed.push_raw(KEY_S, SCAN_S, 0, true));
        assert!(!r.feed.push_raw(KEY_S, SCAN_S, 0, false));
        r.win_up(VK_LWIN);
        // Win+Shift+E
        r.win_down(VK_LWIN);
        r.feed.push_raw(VK_LSHIFT, SCAN_SHIFT, 0, true);
        assert!(!r.feed.push_raw(KEY_E, SCAN_E, 0, true));
        assert!(!r.feed.push_raw(KEY_E, SCAN_E, 0, false));
        r.feed.push_raw(VK_LSHIFT, SCAN_SHIFT, 0, false);
        r.win_up(VK_LWIN);
        // Win+Ctrl+Shift+S
        r.win_down(VK_LWIN);
        r.feed.push_raw(VK_LCONTROL, 0x1D, 0, true);
        r.feed.push_raw(VK_LSHIFT, SCAN_SHIFT, 0, true);
        assert!(!r.feed.push_raw(KEY_S, SCAN_S, 0, true));
        r.feed.push_raw(KEY_S, SCAN_S, 0, false);
        r.feed.push_raw(VK_LSHIFT, SCAN_SHIFT, 0, false);
        r.feed.push_raw(VK_LCONTROL, 0x1D, 0, false);
        r.win_up(VK_LWIN);
        assert_eq!(r.mask.sent(), 0);
        assert_eq!(r.posted(), vec![]);
    }

    #[test]
    fn beside_explorer_win_shift_s_is_explorers_and_passes() {
        // the chords are not ours (an Explorer shell answers them itself): no swallow, no mask, no post
        let mut r = rig_with(true, false, false);
        r.win_down(VK_LWIN);
        r.feed.push_raw(VK_LSHIFT, SCAN_SHIFT, 0, true);
        assert!(!r.feed.push_raw(KEY_S, SCAN_S, 0, true));
        assert!(!r.feed.push_raw(KEY_S, SCAN_S, 0, false));
        r.feed.push_raw(VK_LSHIFT, SCAN_SHIFT, 0, false);
        r.win_up(VK_LWIN);
        assert_eq!(r.mask.sent(), 0);
        assert_eq!(r.posted(), vec![]);
        // and with the Windows-key setting off altogether it is not looked at either
        let mut off = rig_with(false, false, false);
        off.shared.set_combos(true);
        off.win_down(VK_LWIN);
        off.feed.push_raw(VK_LSHIFT, SCAN_SHIFT, 0, true);
        assert!(!off.feed.push_raw(KEY_S, SCAN_S, 0, true));
        assert_eq!(off.posted(), vec![]);
    }

    #[test]
    fn log_only_decides_the_snip_and_posts_it_but_swallows_and_sends_nothing() {
        use crate::winkey::machine::Combo;
        let mut r = combo_rig(true);
        r.win_down(VK_LWIN);
        r.feed.push_raw(VK_LSHIFT, SCAN_SHIFT, 0, true);
        assert!(!r.feed.push_raw(KEY_S, SCAN_S, 0, true), "log only swallows nothing");
        r.feed.push_raw(KEY_S, SCAN_S, 0, false);
        r.feed.push_raw(VK_LSHIFT, SCAN_SHIFT, 0, false);
        r.win_up(VK_LWIN);
        assert_eq!(r.mask.sent(), 0);
        assert_eq!(r.posted(), vec![Posted::WinCombo(Combo::Snip)]);
    }

    #[test]
    fn the_release_of_a_swallowed_s_is_swallowed_even_after_the_layer_stood_down() {
        let mut r = combo_rig(false);
        r.win_down(VK_LWIN);
        r.feed.push_raw(VK_LSHIFT, SCAN_SHIFT, 0, true);
        assert!(r.feed.push_raw(KEY_S, SCAN_S, 0, true));
        r.clock.set(10_000 + STALE_AFTER_MS + 10);
        assert!(r.feed.push_raw(KEY_S, SCAN_S, 0, false), "a key that was swallowed down never comes up in the program");
        assert!(!r.feed.push_raw(KEY_S, SCAN_S, 0, true), "while standing down the next S passes");
        assert!(!r.feed.push_raw(KEY_S, SCAN_S, 0, false));
        r.feed.push_raw(VK_LSHIFT, SCAN_SHIFT, 0, false);
        r.win_up(VK_LWIN);
    }

    #[test]
    fn an_injected_s_with_win_and_shift_down_is_not_the_users_chord() {
        let mut r = combo_rig(false);
        r.win_down(VK_LWIN);
        r.feed.push_raw(VK_LSHIFT, SCAN_SHIFT, 0, true);
        assert!(!r.feed.push_raw(KEY_S, SCAN_S, LLKHF_INJECTED, true));
        assert!(!r.feed.push_raw(KEY_S, SCAN_S, LLKHF_INJECTED, false));
        assert_eq!(r.posted(), vec![]);
        assert_eq!(r.mask.sent(), 0);
    }

    #[test]
    fn win_i_opens_windows_settings_only_with_no_explorer_as_the_shell() {
        // (issue 2279: Explorer is the one that answers Win+I, so with no Explorer Settings never opened from the keyboard)
        use crate::winkey::machine::{Combo, VK_I};
        const SCAN_I: u32 = 0x17;
        let mut r = combo_rig(false);
        r.win_down(VK_LWIN);
        assert!(r.feed.push_raw(VK_I, SCAN_I, 0, true), "I press is swallowed");
        assert!(r.feed.push_raw(VK_I, SCAN_I, 0, true), "I auto-repeat is swallowed");
        assert!(r.feed.push_raw(VK_I, SCAN_I, 0, false), "I release follows its press");
        assert!(!r.win_up(VK_LWIN), "the Windows key itself always passes");
        assert_eq!(r.posted(), vec![Posted::WinCombo(Combo::Settings)]);
        assert_eq!(r.mask.sent(), 1);

        // Beside Explorer: Win+I stays Explorer's
        let mut beside = rig_with(true, false, false);
        beside.shared.set_win_e(true);
        beside.shared.set_digits(true);
        beside.win_down(VK_LWIN);
        assert!(!beside.feed.push_raw(VK_I, SCAN_I, 0, true));
        assert!(!beside.feed.push_raw(VK_I, SCAN_I, 0, false));
        beside.win_up(VK_LWIN);
        assert_eq!(beside.posted(), vec![]);
        assert_eq!(beside.mask.sent(), 0);
    }

    #[test]
    fn win_x_opens_the_system_tools_menu_only_with_no_explorer_as_the_shell() {
        // (Explorer is the one that answers Win+X, so with no Explorer the system tools menu never opened from the keyboard)
        use crate::winkey::machine::{Combo, VK_X};
        const SCAN_X: u32 = 0x2D;
        let mut r = combo_rig(false);
        r.win_down(VK_LWIN);
        assert!(r.feed.push_raw(VK_X, SCAN_X, 0, true), "X press is swallowed");
        assert!(r.feed.push_raw(VK_X, SCAN_X, 0, false), "X release follows its press");
        assert!(!r.win_up(VK_LWIN), "the Windows key itself always passes");
        assert_eq!(r.posted(), vec![Posted::WinCombo(Combo::SystemMenu)]);
        assert_eq!(r.mask.sent(), 1);

        // Beside Explorer: Win+X stays Explorer's
        let mut beside = rig_with(true, false, false);
        beside.shared.set_win_e(true);
        beside.win_down(VK_LWIN);
        assert!(!beside.feed.push_raw(VK_X, SCAN_X, 0, true));
        assert!(!beside.feed.push_raw(VK_X, SCAN_X, 0, false));
        beside.win_up(VK_LWIN);
        assert_eq!(beside.posted(), vec![]);
    }

    #[test]
    fn win_r_swallows_r_masks_once_and_posts_only_when_combos_are_on() {
        use crate::winkey::machine::Combo;
        const SCAN_R: u32 = 0x13;
        let mut r = combo_rig(false);
        r.win_down(VK_LWIN);
        assert!(r.feed.push_raw(VK_R, SCAN_R, 0, true), "R press is swallowed");
        assert!(r.feed.push_raw(VK_R, SCAN_R, 0, true), "R auto-repeat is swallowed");
        assert!(r.feed.push_raw(VK_R, SCAN_R, 0, false), "R release follows its press");
        assert!(!r.win_up(VK_LWIN), "the Windows key itself always passes");
        assert_eq!(r.posted(), vec![Posted::WinCombo(Combo::Run)]);
        assert_eq!(r.mask.sent(), 1);

        // Beside Explorer (`combos` off, even with `win_e` and `digits` on): Win+R is left untouched
        let mut beside = rig_with(true, false, false);
        beside.shared.set_win_e(true);
        beside.shared.set_digits(true);
        beside.win_down(VK_LWIN);
        assert!(!beside.feed.push_raw(VK_R, SCAN_R, 0, true));
        assert!(!beside.feed.push_raw(VK_R, SCAN_R, 0, false));
        beside.win_up(VK_LWIN);
        assert_eq!(beside.posted(), vec![]);
        assert_eq!(beside.mask.sent(), 0);

        // A stale Windows-key belief must not swallow a plain typed `r`
        let probe = Arc::new(crate::winkey::fakes::FakeProbe::default());
        let mut stale = rig_probing(true, false, false, Some(probe));
        stale.shared.set_combos(true);
        stale.win_down(VK_LWIN);
        assert!(!stale.feed.push_raw(VK_R, SCAN_R, 0, true), "probe says Win is up: R passes as typing");
        assert!(!stale.feed.push_raw(VK_R, SCAN_R, 0, false));
        assert_eq!(stale.posted(), vec![]);
    }

    #[test]
    fn injected_win_space_switches_once_per_press_only_as_the_shell() {
        use crate::winkey::Combo;
        for shell in [false, true] {
            let mut r = rig();
            r.shared.set_combos(shell);
            assert!(!r.feed.push_raw(VK_LWIN, 0x5B, LLKHF_INJECTED, true));
            for _ in 0..2 {
                assert_eq!(r.feed.push_raw(VK_SPACE, 0x39, LLKHF_INJECTED, true), shell);
                assert_eq!(r.feed.push_raw(VK_SPACE, 0x39, LLKHF_INJECTED, true), shell, "repeat");
                assert_eq!(r.feed.push_raw(VK_SPACE, 0x39, LLKHF_INJECTED, false), shell);
                assert_eq!(r.posted(), vec![Posted::WinCombo(Combo::NextLayout); usize::from(shell)]);
            }
            assert!(!r.feed.push_raw(VK_LWIN, 0x5B, LLKHF_INJECTED, false));
            assert!(!r.feed.push_raw(VK_SPACE, 0x39, LLKHF_INJECTED, true));
            assert!(!r.feed.push_raw(VK_SPACE, 0x39, LLKHF_INJECTED, false));
            assert!(r.posted().is_empty());
        }
    }

    #[test]
    fn injected_space_already_down_passes_until_release_and_a_lost_win_up_does_not_take_spaces() {
        let probe = Arc::new(crate::winkey::fakes::FakeProbe::default());
        let mut r = rig_probing(true, true, false, Some(probe.clone()));
        r.shared.set_combos(true);
        assert!(!r.feed.push_raw(VK_SPACE, 0x39, LLKHF_INJECTED, true));
        assert!(!r.feed.push_raw(VK_RWIN, 0x5C, LLKHF_INJECTED, true));
        probe.set(VK_RWIN, true);
        for down in [true, false] {
            assert!(!r.feed.push_raw(VK_SPACE, 0x39, LLKHF_INJECTED, down));
        }
        assert!(r.posted().is_empty());
        for down in [true, false] {
            assert!(r.feed.push_raw(VK_SPACE, 0x39, LLKHF_INJECTED, down));
        }
        assert_eq!(r.posted(), vec![Posted::WinCombo(crate::winkey::Combo::NextLayout)]);
        probe.set(VK_RWIN, false);
        for down in [true, false] {
            assert!(!r.feed.push_raw(VK_SPACE, 0x39, LLKHF_INJECTED, down));
        }
        assert!(r.posted().is_empty());
    }

    #[test]
    fn injected_win_space_leaves_modified_lower_integrity_and_stale_input_alone() {
        let mut r = rig();
        r.shared.set_combos(true);
        assert!(!r.feed.push_raw(VK_LWIN, 0x5B, LLKHF_INJECTED, true));
        for extra in [ALT_DOWN, 0x02] {
            for down in [true, false] {
                assert!(!r.feed.push_raw(VK_SPACE, 0x39, LLKHF_INJECTED | extra, down));
            }
        }
        for modifier in [VK_LSHIFT, VK_LCONTROL] {
            assert!(!r.feed.push_raw(modifier, 0, LLKHF_INJECTED, true));
            for down in [true, false] {
                assert!(!r.feed.push_raw(VK_SPACE, 0x39, LLKHF_INJECTED, down));
            }
            assert!(!r.feed.push_raw(modifier, 0, LLKHF_INJECTED, false));
        }
        r.clock.set(10_000 + STALE_AFTER_MS + 1);
        assert!(!r.feed.push_raw(VK_SPACE, 0x39, LLKHF_INJECTED, true));
        assert!(!r.feed.push_raw(VK_SPACE, 0x39, LLKHF_INJECTED, false));
        assert!(r.posted().is_empty());
        assert_eq!(r.mask.sent(), 0);
    }

    #[test]
    fn injected_win_r_still_passes_without_opening_run_or_start() {
        let mut r = rig();
        r.shared.set_combos(true);
        assert!(!r.feed.push_raw(VK_RWIN, 0x5C, LLKHF_INJECTED, true));
        assert!(!r.feed.push_raw(VK_R, 0x13, LLKHF_INJECTED, true));
        assert!(!r.feed.push_raw(VK_R, 0x13, LLKHF_INJECTED, false));
        assert!(!r.feed.push_raw(VK_RWIN, 0x5C, LLKHF_INJECTED, false));
        assert!(r.posted().is_empty());
        assert_eq!(r.mask.sent(), 0);
    }

    #[test]
    fn injected_e_cancels_a_physical_win_tap_without_opening_a_window() {
        let mut r = rig();
        r.shared.set_win_e(true);
        assert!(!r.win_down(VK_LWIN));
        for down in [true, false] {
            assert!(!r.feed.push_raw(VK_E, 0x12, LLKHF_INJECTED, down));
        }
        assert!(!r.win_up(VK_LWIN));
        assert!(r.posted().is_empty());
    }

    #[test]
    fn injected_win_e_opens_one_window_per_press_only_when_we_own_the_shortcut() {
        use crate::winkey::machine::Combo;
        for (default_manager, shell, taken) in [(false, false, false), (true, false, true), (false, true, true)] {
            let mut r = rig_with(shell, false, false);
            r.shared.set_combos(shell);
            r.shared.set_win_e(default_manager);
            assert!(!r.feed.push_raw(VK_LWIN, 0x5B, LLKHF_INJECTED, true));
            for _ in 0..2 {
                for down in [true, true, false] {
                    assert_eq!(r.feed.push_raw(KEY_E, SCAN_E, LLKHF_INJECTED, down), taken);
                }
                assert_eq!(r.posted(), vec![Posted::WinCombo(Combo::Explorer); usize::from(taken)]);
            }
            assert!(!r.feed.push_raw(VK_LWIN, 0x5B, LLKHF_INJECTED, false));
            assert!(r.posted().is_empty());
        }
    }

    #[test]
    fn injected_e_held_before_win_and_injected_modified_chords_pass() {
        let mut r = rig_with(false, false, false);
        r.shared.set_win_e(true);
        assert!(!r.feed.push_raw(KEY_E, SCAN_E, LLKHF_INJECTED, true));
        assert!(!r.feed.push_raw(VK_RWIN, 0x5C, LLKHF_INJECTED, true));
        for down in [true, false] {
            assert!(!r.feed.push_raw(KEY_E, SCAN_E, LLKHF_INJECTED, down));
        }
        for modifier in [VK_LSHIFT, VK_LCONTROL] {
            assert!(!r.feed.push_raw(modifier, 0, LLKHF_INJECTED, true));
            for down in [true, false] {
                assert!(!r.feed.push_raw(KEY_E, SCAN_E, LLKHF_INJECTED, down));
            }
            assert!(!r.feed.push_raw(modifier, 0, LLKHF_INJECTED, false));
        }
        for extra in [ALT_DOWN, 0x02] {
            for down in [true, false] {
                assert!(!r.feed.push_raw(KEY_E, SCAN_E, LLKHF_INJECTED | extra, down));
            }
        }
        assert!(r.posted().is_empty());
        assert_eq!(r.mask.sent(), 0);
    }

    #[test]
    fn injected_e_passes_after_a_missed_win_release_or_a_stale_heartbeat() {
        use crate::winkey::machine::Combo;
        let probe = Arc::new(crate::winkey::fakes::FakeProbe::default());
        let mut r = rig_probing(false, false, false, Some(probe.clone()));
        r.shared.set_win_e(true);
        assert!(!r.feed.push_raw(VK_RWIN, 0x5C, LLKHF_INJECTED, true));
        probe.set(VK_RWIN, true);
        for down in [true, false] {
            assert!(r.feed.push_raw(KEY_E, SCAN_E, LLKHF_INJECTED, down));
        }
        assert_eq!(r.posted(), vec![Posted::WinCombo(Combo::Explorer)]);
        probe.set(VK_RWIN, false);
        for down in [true, false] {
            assert!(!r.feed.push_raw(KEY_E, SCAN_E, LLKHF_INJECTED, down));
        }
        assert!(!r.feed.push_raw(VK_RWIN, 0x5C, LLKHF_INJECTED, true));
        probe.set(VK_RWIN, true);
        r.clock.set(10_000 + STALE_AFTER_MS + 1);
        for down in [true, false] {
            assert!(!r.feed.push_raw(KEY_E, SCAN_E, LLKHF_INJECTED, down));
        }
        assert!(r.posted().is_empty());
        assert_eq!(r.mask.sent(), 1);
    }

    #[test]
    fn injected_space_cancels_a_physical_win_tap_without_switching_layout() {
        let mut r = rig();
        r.shared.set_combos(true);
        assert!(!r.win_down(VK_LWIN));
        for down in [true, false] {
            assert!(!r.feed.push_raw(VK_SPACE, 0x39, LLKHF_INJECTED, down));
        }
        assert!(!r.win_up(VK_LWIN));
        assert!(r.posted().is_empty());
    }

    #[test]
    fn injected_e_and_space_have_independent_repeats_and_releases() {
        use crate::winkey::Combo;
        let mut r = rig();
        r.shared.set_combos(true);
        r.shared.set_win_e(true);
        assert!(!r.feed.push_raw(VK_LWIN, 0x5b, LLKHF_INJECTED, true));
        for (vk, scan) in [(VK_E, 0x12), (VK_SPACE, 0x39), (VK_E, 0x12), (VK_SPACE, 0x39)] {
            assert!(r.feed.push_raw(vk, scan, LLKHF_INJECTED, true));
        }
        for (vk, scan) in [(VK_SPACE, 0x39), (VK_E, 0x12)] {
            assert!(r.feed.push_raw(vk, scan, LLKHF_INJECTED, false));
        }
        assert!(!r.feed.push_raw(VK_LWIN, 0x5b, LLKHF_INJECTED, false));
        assert_eq!(r.posted(), vec![Posted::WinCombo(Combo::Explorer), Posted::WinCombo(Combo::NextLayout)]);
    }

    #[test]
    fn physical_win_hold_cannot_confirm_a_lost_remote_win_release() {
        let probe = Arc::new(crate::winkey::fakes::FakeProbe::default());
        let mut r = rig_probing(true, true, false, Some(probe.clone()));
        r.shared.set_combos(true);
        r.shared.set_win_e(true);
        assert!(!r.feed.push_raw(VK_LWIN, 0x5b, LLKHF_INJECTED, true));
        assert!(!r.win_down(VK_LWIN));
        probe.set(VK_LWIN, true);
        for (vk, scan) in [(VK_E, 0x12), (VK_SPACE, 0x39)] {
            assert!(!r.feed.push_raw(vk, scan, LLKHF_INJECTED, true));
            assert!(!r.feed.push_raw(vk, scan, LLKHF_INJECTED, false));
        }
        assert!(!r.win_up(VK_LWIN));
        assert!(r.posted().is_empty());
        assert_eq!(r.mask.sent(), 0);
    }

    // ---------------------------------------------------------------- the clipboard panel's keys (rule 9)

    const UP: u32 = 0x26;
    const DOWN: u32 = 0x28;
    const ENTER: u32 = 0x0D;
    const DELETE: u32 = 0x2E;

    fn open_panel(r: &Rig) {
        r.shared.set_clip_open(true, r.clock.now_ms() + 100_000);
    }

    // ---------------------------------------------------------------- Alt+` left to the program in front (issue 4712)

    #[test]
    fn alt_grave_passes_and_opens_nothing_while_it_is_left_to_the_program_in_front() {
        let mut r = rig();
        r.shared.set_grave_left(true);
        r.alt_down();
        assert!(!r.key(GRAVE, SCAN_GRAVE, true, true), "the press reaches the program in front");
        assert!(!r.key(GRAVE, SCAN_GRAVE, false, true), "and so does its release");
        r.alt_up();
        assert_eq!(r.posted(), vec![], "no switcher opened");
        assert_eq!(r.mask.sent(), 0, "nothing was swallowed, so Alt needs no mask");
    }

    #[test]
    fn alt_grave_opens_the_switcher_for_the_front_app_while_the_setting_is_off() {
        let mut r = rig();
        r.alt_down();
        assert!(r.key(GRAVE, SCAN_GRAVE, true, true));
        assert!(r.key(GRAVE, SCAN_GRAVE, false, true), "its release follows its press");
        assert!(matches!(r.posted().as_slice(), [Posted::Chord { effect: Effect::Open { scope: Scope::ThisApp, .. }, .. }]));
    }

    #[test]
    fn the_key_above_tab_still_steps_a_switcher_alt_tab_opened_while_alt_grave_is_left() {
        let mut r = rig();
        r.shared.set_grave_left(true);
        r.alt_down();
        assert!(r.tab_down());
        r.tab_up();
        assert!(r.key(GRAVE, SCAN_GRAVE, true, true), "inside the open switcher the key still steps");
        assert!(r.key(GRAVE, SCAN_GRAVE, false, true));
        let effects: Vec<Effect> = r.posted().into_iter().filter_map(|p| match p { Posted::Chord { effect, .. } => Some(effect), _ => None }).collect();
        assert!(matches!(effects.as_slice(), [Effect::Open { scope: Scope::AllWindows, .. }, Effect::Step { backwards: false }]), "{effects:?}");
    }

    // ---------------------------------------------------------------- Ctrl+Shift+Esc

    fn task_manager_rig() -> Rig {
        let r = rig();
        r.shared.set_task_manager(true);
        r
    }

    fn ctrl_shift_down(r: &mut Rig) {
        assert!(!r.feed.push_raw(VK_LCONTROL, 0x1D, 0, true), "Ctrl is never swallowed");
        assert!(!r.feed.push_raw(VK_LSHIFT, 0x2A, 0, true), "Shift is never swallowed");
    }

    fn ctrl_shift_up(r: &mut Rig) {
        assert!(!r.feed.push_raw(VK_LCONTROL, 0x1D, 0, false));
        assert!(!r.feed.push_raw(VK_LSHIFT, 0x2A, 0, false));
    }

    #[test]
    fn ctrl_shift_esc_is_swallowed_and_posted_once_with_its_release() {
        let mut r = task_manager_rig();
        ctrl_shift_down(&mut r);
        assert!(r.feed.push_raw(ESC, 0x01, 0, true), "the press is swallowed");
        assert!(r.feed.push_raw(ESC, 0x01, 0, true), "so is an auto-repeat");
        assert!(r.feed.push_raw(ESC, 0x01, 0, false), "and the release");
        ctrl_shift_up(&mut r);
        assert_eq!(r.posted(), vec![Posted::TaskManager], "posted once, not for the repeat");
        assert!(!r.feed.push_raw(ESC, 0x01, 0, false), "a release with no press of ours passes");
    }

    #[test]
    fn ctrl_shift_esc_passes_while_the_setting_is_off() {
        let mut r = rig();
        ctrl_shift_down(&mut r);
        assert!(!r.feed.push_raw(ESC, 0x01, 0, true));
        assert!(!r.feed.push_raw(ESC, 0x01, 0, false));
        ctrl_shift_up(&mut r);
        assert_eq!(r.posted(), vec![]);
    }

    #[test]
    fn ctrl_shift_esc_needs_exactly_ctrl_and_shift() {
        let mut r = task_manager_rig();
        // Esc alone, Ctrl+Esc and Shift+Esc are Windows' (Ctrl+Esc is the Start menu)
        assert!(!r.feed.push_raw(ESC, 0x01, 0, true));
        r.feed.push_raw(ESC, 0x01, 0, false);
        r.feed.push_raw(VK_LCONTROL, 0x1D, 0, true);
        assert!(!r.feed.push_raw(ESC, 0x01, 0, true));
        r.feed.push_raw(ESC, 0x01, 0, false);
        r.feed.push_raw(VK_LCONTROL, 0x1D, 0, false);
        r.feed.push_raw(VK_LSHIFT, 0x2A, 0, true);
        assert!(!r.feed.push_raw(ESC, 0x01, 0, true));
        r.feed.push_raw(ESC, 0x01, 0, false);
        // with Alt too (Ctrl+Shift+Alt+Esc)
        r.feed.push_raw(VK_LCONTROL, 0x1D, 0, true);
        assert!(!r.feed.push_raw(ESC, 0x01, ALT_DOWN, true));
        r.feed.push_raw(ESC, 0x01, ALT_DOWN, false);
        r.feed.push_raw(VK_LCONTROL, 0x1D, 0, false);
        r.feed.push_raw(VK_LSHIFT, 0x2A, 0, false);
        // with the Windows key too
        ctrl_shift_down(&mut r);
        r.win_down(VK_LWIN);
        assert!(!r.feed.push_raw(ESC, 0x01, 0, true));
        r.feed.push_raw(ESC, 0x01, 0, false);
        r.win_up(VK_LWIN);
        ctrl_shift_up(&mut r);
        assert_eq!(r.posted().iter().filter(|p| **p == Posted::TaskManager).count(), 0);
    }

    #[test]
    fn ctrl_shift_esc_works_with_the_right_hand_keys_too() {
        let mut r = task_manager_rig();
        r.feed.push_raw(0xA3, 0x1D, 0, true);
        r.feed.push_raw(0xA1, 0x36, 0, true);
        assert!(r.feed.push_raw(ESC, 0x01, 0, true));
        assert!(r.feed.push_raw(ESC, 0x01, 0, false));
        r.feed.push_raw(0xA1, 0x36, 0, false);
        r.feed.push_raw(0xA3, 0x1D, 0, false);
        assert_eq!(r.posted(), vec![Posted::TaskManager]);
    }

    #[test]
    fn ctrl_shift_esc_release_follows_its_press_after_ctrl_came_up_or_the_layer_stood_down() {
        let mut r = task_manager_rig();
        ctrl_shift_down(&mut r);
        assert!(r.feed.push_raw(ESC, 0x01, 0, true));
        ctrl_shift_up(&mut r);
        r.clock.set(r.clock.now_ms() + STALE_AFTER_MS + 1);
        assert!(r.feed.push_raw(ESC, 0x01, 0, false), "the release of a taken press is swallowed though the layer stood down");
        assert!(!r.feed.push_raw(ESC, 0x01, 0, false), "and only once");
    }

    #[test]
    fn ctrl_shift_esc_fails_open_on_a_stale_heartbeat() {
        let mut r = task_manager_rig();
        r.clock.set(r.clock.now_ms() + STALE_AFTER_MS + 1);
        ctrl_shift_down(&mut r);
        assert!(!r.feed.push_raw(ESC, 0x01, 0, true), "no beat for a second: Windows gets the key");
        r.feed.push_raw(ESC, 0x01, 0, false);
        ctrl_shift_up(&mut r);
        assert_eq!(r.posted(), vec![]);
    }

    #[test]
    fn ctrl_shift_esc_passes_while_the_switcher_stands_down_for_a_full_screen_program() {
        let mut r = task_manager_rig();
        r.shared.beat(true);
        ctrl_shift_down(&mut r);
        assert!(!r.feed.push_raw(ESC, 0x01, 0, true));
        r.feed.push_raw(ESC, 0x01, 0, false);
        ctrl_shift_up(&mut r);
        assert_eq!(r.posted(), vec![]);
    }

    #[test]
    fn ctrl_shift_esc_sent_by_a_program_passes() {
        let mut r = task_manager_rig();
        ctrl_shift_down(&mut r);
        assert!(!r.feed.push_raw(ESC, 0x01, LLKHF_INJECTED, true));
        assert!(!r.feed.push_raw(ESC, 0x01, LLKHF_INJECTED, false));
        ctrl_shift_up(&mut r);
        assert_eq!(r.posted(), vec![]);
    }

    #[test]
    fn ctrl_shift_esc_in_log_only_mode_posts_but_swallows_nothing() {
        let mut r = rig_with(true, true, true);
        r.shared.set_task_manager(true);
        ctrl_shift_down(&mut r);
        assert!(!r.feed.push_raw(ESC, 0x01, 0, true));
        assert!(!r.feed.push_raw(ESC, 0x01, 0, false));
        ctrl_shift_up(&mut r);
        assert_eq!(r.posted(), vec![Posted::TaskManager]);
    }

    #[test]
    fn clip_keys_are_swallowed_only_while_open() {
        let mut r = rig();
        assert!(!r.feed.push_raw(DOWN, 0x50, 0, true), "closed: the key passes");
        r.feed.push_raw(DOWN, 0x50, 0, false);
        assert_eq!(r.posted(), vec![]);
        open_panel(&r);
        for (key, k) in [(UP, ClipKey::Up), (DOWN, ClipKey::Down), (ENTER, ClipKey::Enter), (ESC, ClipKey::Esc), (DELETE, ClipKey::Delete)] {
            assert!(r.feed.push_raw(key, 0x50, 0, true), "open: the press is swallowed");
            assert!(r.feed.push_raw(key, 0x50, 0, false), "and so is the release");
            assert_eq!(r.posted(), vec![Posted::ClipKey(k)]);
        }
    }

    #[test]
    fn clip_open_never_swallows_with_ctrl_alt_shift_or_win_held() {
        let mut r = rig();
        open_panel(&r);
        r.feed.push_raw(VK_LCONTROL, 0x1D, 0, true);
        assert!(!r.feed.push_raw(DOWN, 0x50, 0, true));
        r.feed.push_raw(DOWN, 0x50, 0, false);
        r.feed.push_raw(VK_LCONTROL, 0x1D, 0, false);
        r.feed.push_raw(VK_LSHIFT, 0x2A, 0, true);
        assert!(!r.feed.push_raw(DOWN, 0x50, 0, true));
        r.feed.push_raw(DOWN, 0x50, 0, false);
        r.feed.push_raw(VK_LSHIFT, 0x2A, 0, false);
        assert!(!r.feed.push_raw(DOWN, 0x50, ALT_DOWN, true), "Alt held");
        r.feed.push_raw(DOWN, 0x50, ALT_DOWN, false);
        r.win_down(VK_LWIN);
        assert!(!r.feed.push_raw(DOWN, 0x50, 0, true), "Windows key held");
        r.feed.push_raw(DOWN, 0x50, 0, false);
        r.win_up(VK_LWIN);
        assert_eq!(r.posted().iter().filter(|p| matches!(p, Posted::ClipKey(_))).count(), 0);
    }

    #[test]
    fn clip_key_up_follows_its_down_after_the_panel_closed() {
        let mut r = rig();
        open_panel(&r);
        assert!(r.feed.push_raw(ENTER, 0x1C, 0, true));
        r.shared.set_clip_open(false, 0);
        assert!(r.feed.push_raw(ENTER, 0x1C, 0, false), "the release of a taken press is swallowed though the panel is closed");
        assert!(!r.feed.push_raw(ENTER, 0x1C, 0, false), "and only once");
        assert!(!r.feed.push_raw(ENTER, 0x1C, 0, true), "a new press passes now");
        r.feed.push_raw(ENTER, 0x1C, 0, false);
    }

    #[test]
    fn clip_open_fails_open_on_a_stale_heartbeat() {
        let mut r = rig();
        open_panel(&r);
        r.clock.set(r.clock.now_ms() + STALE_AFTER_MS + 1);
        assert!(!r.feed.push_raw(DOWN, 0x50, 0, true), "no beat for a second: every key passes");
        r.feed.push_raw(DOWN, 0x50, 0, false);
        assert_eq!(r.posted().iter().filter(|p| matches!(p, Posted::ClipKey(_))).count(), 0);
    }

    #[test]
    fn clip_open_expires_at_its_deadline() {
        let mut r = rig();
        let now = r.clock.now_ms();
        r.shared.set_clip_open(true, now + 500);
        r.clock.set(now + 499);
        assert!(r.shared.clip_open());
        assert!(r.feed.push_raw(DOWN, 0x50, 0, true), "before the deadline the key is ours");
        r.feed.push_raw(DOWN, 0x50, 0, false);
        r.clock.set(now + 500);
        r.shared.beat(false); // (keeps the heartbeat fresh; the lease is renewed by it, so close it first to look at the bare deadline)
        assert!(r.shared.clip_open(), "a beat renews the lease");
        r.shared.set_clip_open(true, now + 600);
        r.clock.set(now + 600);
        assert!(!r.shared.clip_open(), "at the deadline it is over");
        assert!(!r.feed.push_raw(UP, 0x48, 0, true), "so the key passes again");
        r.feed.push_raw(UP, 0x48, 0, false);
    }

    #[test]
    fn letters_and_digits_pass_while_the_panel_is_open() {
        let mut r = rig();
        open_panel(&r);
        for vk in [A, 0x42, 0x31, 0x39, 0x20, 0x08, GRAVE, 0x25, 0x27] {
            assert!(!r.feed.push_raw(vk, 0x1E, 0, true), "{vk:#x} passes");
            assert!(!r.feed.push_raw(vk, 0x1E, 0, false));
        }
        // each of them also asks the panel to close: the user is typing in the program in front (one request per press)
        assert_eq!(r.posted(), vec![Posted::ClipKey(ClipKey::Esc); 9]);
    }

    #[test]
    fn shortcuts_and_modifier_keys_leave_the_panel_open() {
        let mut r = rig();
        open_panel(&r);
        // Ctrl+C: the copy lands in the open list
        r.feed.push_raw(VK_LCONTROL, 0x1D, 0, true);
        assert!(!r.feed.push_raw(0x43, 0x2E, 0, true));
        r.feed.push_raw(0x43, 0x2E, 0, false);
        r.feed.push_raw(VK_LCONTROL, 0x1D, 0, false);
        // Shift alone, and Alt+letter
        r.feed.push_raw(VK_LSHIFT, 0x2A, 0, true);
        r.feed.push_raw(VK_LSHIFT, 0x2A, 0, false);
        assert!(!r.feed.push_raw(A, 0x1E, ALT_DOWN, true));
        r.feed.push_raw(A, 0x1E, ALT_DOWN, false);
        assert_eq!(r.posted().iter().filter(|p| matches!(p, Posted::ClipKey(_))).count(), 0);
        // closed: typing asks for nothing
        r.shared.set_clip_open(false, 0);
        assert!(!r.feed.push_raw(A, 0x1E, 0, true));
        r.feed.push_raw(A, 0x1E, 0, false);
        assert_eq!(r.posted().iter().filter(|p| matches!(p, Posted::ClipKey(_))).count(), 0);
    }

    #[test]
    fn an_injected_clip_key_passes_and_the_moves_repeat_but_delete_does_not() {
        let mut r = rig();
        open_panel(&r);
        assert!(!r.feed.push_raw(DOWN, 0x50, LLKHF_INJECTED, true), "a program's key is never ours");
        r.feed.push_raw(DOWN, 0x50, LLKHF_INJECTED, false);
        assert!(r.feed.push_raw(DOWN, 0x50, 0, true));
        assert!(r.feed.push_raw(DOWN, 0x50, 0, true), "the auto-repeat is swallowed too");
        assert!(r.feed.push_raw(DELETE, 0x53, 0, true));
        assert!(r.feed.push_raw(DELETE, 0x53, 0, true));
        assert_eq!(r.posted(), vec![Posted::ClipKey(ClipKey::Down), Posted::ClipKey(ClipKey::Down), Posted::ClipKey(ClipKey::Delete)]);
    }

    #[test]
    fn win_v_still_posts_the_combo() {
        use crate::winkey::Combo;
        use crate::shellhost::input_panel::View;
        let mut r = rig();
        r.shared.set_combos(true);
        open_panel(&r);
        r.win_down(VK_LWIN);
        assert!(r.feed.push_raw(VK_V, 0x2F, 0, true), "Win+V is swallowed as before");
        r.feed.push_raw(VK_V, 0x2F, 0, false);
        r.win_up(VK_LWIN);
        assert_eq!(r.posted(), vec![Posted::WinCombo(Combo::InputPanel(View::Clipboard))]);
    }
}
