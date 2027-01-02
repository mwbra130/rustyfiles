//! The right island: a network and a volume symbol (they show the real state and open our own control centre, `control_centre.rs`;
//! with "rustyfiles denetim merkezini kullan" off they open Windows' quick settings as before), a thin separator, the time and the date in two
//! lines (they open our own calendar panel, `cal_view.rs`; Windows' notification centre and calendar with "rustyfiles takvimini kullan"
//! off) and a bell (our own notification panel, `notif_view.rs`, with a badge carrying the count of notifications while there are
//! any; Windows' notification centre with "rustyfiles bildirim panelini kullan" off). All of it is the user's
//! own click on that element; nothing here ever presses a key by itself.
//!
//! THE SYMBOLS follow the system: the volume symbol is the level in steps, muted, or no sound device; the network symbol is Ethernet,
//! Wi-Fi in four strengths, or not connected (`sysstate.rs` keeps the sources, which call back when Windows says something changed).
//!
//! THE ISLAND'S OWN BUTTONS are those two symbols, Windows Security and safe removal (while a removable drive holds a volume). Their
//! order and which of them are shown are the user's (Settings > Dock > "Durum simgeleri"; `rf_win::dock::status_order`). A button
//! can also be DRAGGED to another place among them, as the programs' tray icons beside them are: the press is followed by looks at
//! the pointer (`tray_strip::step`, the same rule and the same four logical px before a press is a drag), the dragged button is drawn
//! faint, a thin mark in the accent colour shows where it would land, and the release writes the new order to the settings. A press
//! that never became a drag is the button's click.
//!
//! ON A SECONDARY MONITOR (`mon` is not the home dock) the island holds the clock and the bell only: the tray strip, the network and
//! volume symbols and the separator after them stay on the primary monitor's, as on Windows' secondary taskbars; on a narrow monitor the
//! bell goes too (`rf_win::dock::monitors::content`).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use rf_ui::{Icon, IconName as L};
use gpui::*;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};
use rf_win::dock::clock::{self, ClockLines};
use rf_win::dock::monitors::Content;
use rf_win::dock::panel as geo;
use rf_win::dock::status_order::{self, Status};
use rf_win::dock::tray_strip::{self as ts, PointerButton, Press, Step};
use rf_win::sysstatus::brightness::BrightnessSnapshot;
use rf_win::sysstatus::netspeed;
use rf_win::sysstatus::network::NetworkSnapshot;

use super::backdrop::IslandGlass;
use super::host::{Kind, MonId};
use super::clip_strip::{self, ClipStrip, Phase};
use super::level_bar::{Kind as Bar, LevelBar};
use super::look::Palette;
use super::net_speed;
use super::plan;

/// How long files are held over the "Show desktop" strip before the desktop is shown: as over an app's icon before its window comes
/// forward (`middle.rs`, `drag_over_icon`). Shorter, and a file carried across the corner would hide every window.
const DESKTOP_HOLD: Duration = Duration::from_millis(700);

pub struct RightIsland {
    glass: Rc<RefCell<IslandGlass>>,
    /// The monitor whose dock this island is on.
    mon: MonId,
    /// What the host's layout last said this island holds (the bell may be gone on a narrow secondary monitor).
    content: Content,
    lines: ClockLines,
    /// The clock shows the seconds (`dock_clock_seconds`), as the island last read the setting.
    seconds: bool,
    /// The task that keeps the clock on time; replaced (and so ended) when `seconds` changes.
    clock_task: Option<Task<()>>,
    reported: f32,
    /// What the tray strip adds to the island's width (logical px; 0 without one).
    tray_extra: f32,
    /// The keys, once the keyboard is in the tray strip (`tray_strip::focus_strip`). Made when the island first draws a strip: without
    /// one the island tracks no focus at all, so it behaves as it did before the strip existed.
    focus: Option<FocusHandle>,
    /// The drives have been read once: the first reading also tells the host the island's width with its own buttons.
    drives_read: bool,
    /// One of the island's own buttons is held, or dragged to another place.
    status_press: Option<StatusPress>,
    /// The input language of the window in front and how many keyboard layouts the user has (`rf_win::inputlang`; the primary
    /// monitor's island reads it). The button is there with two input methods or more, and the IME's mode while the window in front
    /// types through an IME.
    lang: rf_win::inputlang::Current,
    /// Polls the foreground input language while the language button or HyperIsland needs it; dropped when paused.
    lang_task: Option<Task<()>>,
    /// The own control the pointer rests on, for its tooltip (`own_hover`).
    tip_on: Option<OwnTip>,
    /// Files are held over the "Show desktop" strip: the task that shows the desktop after a moment. It stays until they leave the
    /// strip, so one visit shows it once (`drag_over_strip`).
    desktop_hold: Option<Task<()>>,
    /// The icons of the IMEs the button has shown, by text service (`rf_win::inputlang::ImeTool::clsid`): read once each, on a worker.
    ime_icons: std::collections::HashMap<String, Option<std::sync::Arc<RenderImage>>>,
    /// A part of a wheel notch turned over the volume symbol and not used yet (a touchpad turns in small parts).
    vol_rest: f32,
    /// The island as one bar, while the wheel is turned over a symbol and a moment after (`level_bar.rs`), and the count of its turns.
    bar: Option<LevelBar>,
    bar_serial: u64,
    bright: Bright,
    /// The clipboard history on the island, while the wheel is turned over the clock (`clip_strip.rs`).
    clips: Clips,
    /// The network's speed as last read (`dock_network_speed`): `None` with the setting off, before the second reading and while no
    /// network card is up.
    speed: Option<net_speed::Texts>,
    /// The task that reads it, while the setting is on.
    speed_task: Option<Task<()>>,
    /// The chevron of the hidden tray icons on its way over and back, while their panel opens and closes (`tray_turn`).
    tray_turn: rf_win::dock::grow::Motion,
    /// The button the control centre was opened with (three of them open it), and whether it was open at the last drawing: the button
    /// is forgotten once the control centre has closed, so one opened by a key does not light it (`lit_status`).
    controls_from: Option<Status>,
    controls_open: bool,
    /// Measured clock width in dock units for the current time/date text and active dock font.
    clock_measure: Option<(String, String, Option<String>, f32)>,
}

/// A button held on one of the island's own buttons, from the press to the release.
struct StatusPress {
    which: Status,
    press: Press,
    /// While it is dragged: where it would be put, an index into the buttons the island shows (`status_order::drop_index`); `None`
    /// while the pointer is away from the island (a release there changes nothing).
    target: Option<usize>,
    /// The language button's list was open when the button went down: the click puts it away.
    list_open: bool,
}

/// The right island's symbols (network, volume, the bell…), dock units: sized to sit within the 20-unit separator
/// height and balance with the 16-unit tray icons, language label, and two-line clock inside the 32-unit button.
const STATUS_GLYPH: f32 = 18.0;
/// The bell's badge, dock units (issue 1953: the 8-unit dot was easy to miss): macOS' dock badge, an accent pill over the glyph's
/// top-right corner with the count of notifications in it. As tall as a digit needs, never narrower than it is tall, and as wide as
/// its digits are.
const BELL_BADGE_H: f32 = 14.0;
const BELL_BADGE_PAD: f32 = 3.5;
const BELL_BADGE_TEXT: f32 = 10.0;
const BELL_BADGE_TOP: f32 = 0.0;
const BELL_BADGE_RIGHT: f32 = 0.0;
/// From this many notifications the badge reads "99+": a fourth digit would not fit inside the button.
const BELL_BADGE_MAX: usize = 99;

/// How often the pointer is looked at while one of the island's own buttons is held (the tray strip's rate).
const STATUS_POLL: Duration = Duration::from_millis(16);

/// The size the IMEs' icons are read at, device px (drawn at 20 units on the input language's button and 20 px in its list: sharp up
/// to about 160 % scale, and still clear above it).
const IME_ICON_PX: u32 = 32;

/// How often the removable drives are looked at (off the UI thread: a few system calls).
const DRIVES_EVERY: Duration = Duration::from_secs(3);

/// How often the input language of the window in front is looked at while its button is shown (off the UI thread: three system
/// calls, and two short questions to the IME with a Japanese, Chinese or Korean layout; the island hears of it only when it changed).
const LANG_EVERY: Duration = Duration::from_millis(350);
/// The same with one layout without an IME, or while fullscreen hides the dock.
const LANG_IDLE: Duration = Duration::from_secs(5);

/// How often the network's speed is read while it is shown (off the UI thread).
const SPEED_EVERY: Duration = Duration::from_secs(1);

impl RightIsland {
    pub fn new(glass: Rc<RefCell<IslandGlass>>, mon: MonId, lines: ClockLines, content: Content, cx: &mut Context<Self>) -> Self {
        let reported = if mon.is_home() { plan::right_width(&lines) } else { plan::right_width_secondary(plan::clock_width(&lines), content.bell) };
        // The island's own safe-removal button (and Windows Security, beside the network and volume
        // symbols, as ours and not as Windows' notification icons, which reach a taskbar that is not Explorer's only by luck). It is
        // there while a removable drive holds a volume and opens OUR panel with the drives (`eject_view.rs`). The drives are read
        // every few seconds on a worker thread, and the island is drawn again only when they changed.
        if mon.is_home() {
            cx.spawn(async move |this, cx| {
                loop {
                    let drives = cx.background_executor().spawn(async { super::eject_view::read_drives() }).await;
                    if this.update(cx, |me, cx| me.set_drives(drives, cx)).is_err() {
                        break;
                    }
                    cx.background_executor().timer(DRIVES_EVERY).await;
                }
            })
            .detach();
        }
        let mut island = RightIsland { glass, mon, content, lines, seconds: clock_seconds_on(cx), clock_task: None, reported, tray_extra: 0.0, focus: None, drives_read: false, status_press: None, lang: Default::default(), lang_task: None, vol_rest: 0.0, bar: None, bar_serial: 0, bright: Bright::default(), clips: Clips::default(), tip_on: None, desktop_hold: None, ime_icons: Default::default(), speed: None, speed_task: None, tray_turn: rf_win::dock::grow::Motion::closed(), controls_from: None, controls_open: false, clock_measure: None };
        cx.observe_global::<super::sysstate::SysState>(|_, cx| cx.notify()).detach();
        island.start_clock(cx);
        island.network_speed_changed(cx);
        island.language_setting_changed(cx);
        if mon.is_home() && island.lang_task.is_none() {
            // Read once at startup even when the language button is hidden so the right-click menu still knows whether 2+ layouts exist.
            cx.spawn(async move |this, cx| {
                let now = cx.background_executor().spawn(async { read_language() }).await;
                let _ = this.update(cx, |me, cx| me.set_language(now, cx));
            })
            .detach();
        }
        island
    }

    /// The clock follows the wall clock: one wake-up per minute (per second when it shows the seconds), a moment after it changes.
    fn start_clock(&mut self, cx: &mut Context<Self>) {
        let seconds = self.seconds;
        self.clock_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let now = clock::local_time();
                let wait = if seconds { super::cal_view::ms_to_next_second(now.millisecond) + 5 } else { u64::from(clock::ms_until_next_minute(&now)) + 50 };
                cx.background_executor().timer(Duration::from_millis(wait)).await;
                if this.update(cx, |me, cx| me.refresh_clock(cx)).is_err() {
                    break;
                }
            }
        }));
    }

    /// The settings were read again: the seconds or the date may have been switched on or off.
    pub fn clock_setting_changed(&mut self, cx: &mut Context<Self>) {
        let seconds = clock_seconds_on(cx);
        if seconds != self.seconds {
            self.seconds = seconds;
            self.start_clock(cx);
        }
        // (the lines are read again either way: the date's switch needs no new timer, and lines that did not change draw nothing)
        self.refresh_clock(cx);
    }

    /// The settings or fullscreen visibility changed: start or stop the input-language poller.
    pub fn language_setting_changed(&mut self, cx: &mut Context<Self>) {
        let on = self.mon.is_home() && language_poll_needed(self.mon, cx);
        if on == self.lang_task.is_some() {
            return;
        }
        self.lang_task = on.then(|| Self::follow_language(self.lang.clone(), cx));
    }

    /// Polls the foreground input language off the UI thread while needed, stopping cleanly when dropped.
    fn follow_language(initial: rf_win::inputlang::Current, cx: &mut Context<Self>) -> Task<()> {
        struct AliveGuard(std::sync::Arc<std::sync::atomic::AtomicBool>);
        impl Drop for AliveGuard {
            fn drop(&mut self) {
                self.0.store(false, std::sync::atomic::Ordering::Relaxed);
            }
        }
        cx.spawn(async move |this, cx| {
            let alive = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
            let _guard = AliveGuard(std::sync::Arc::clone(&alive));
            let mut last = initial;
            loop {
                let (prev, timers, flag) = (last.clone(), cx.background_executor().clone(), std::sync::Arc::clone(&alive));
                let changed = cx
                    .background_executor()
                    .spawn(async move {
                        let mut empty: u8 = if prev.no_window { 2 } else { 0 };
                        loop {
                            if !flag.load(std::sync::atomic::Ordering::Relaxed) {
                                return None;
                            }
                            let mut now = read_language();
                            // (no window in front for a moment, as between two windows, is not a change of language; for two
                            // readings in a row it is the desktop, and the IME's mode becomes "×", as on Windows' taskbar)
                            empty = if now.no_window { empty.saturating_add(1) } else { 0 };
                            now.no_window = empty >= 2;
                            if !language_poll_same(&prev, &now) {
                                return Some(now);
                            }
                            timers.timer(if now.shown() { LANG_EVERY } else { LANG_IDLE }).await;
                        }
                    })
                    .await;
                let Some(now) = changed else { break };
                let Ok(kept) = this.update(cx, |me, cx| me.set_language(now, cx)) else { break };
                last = kept;
                // Wait before polling again so a normalisation difference in `set_language` can never turn into a 0 ms spin (#8303).
                cx.background_executor().timer(if last.shown() { LANG_EVERY } else { LANG_IDLE }).await;
            }
        })
    }

    /// The settings were read again: the speed beside the network symbol may have been switched on or off.
    pub fn network_speed_changed(&mut self, cx: &mut Context<Self>) {
        let on = self.mon.is_home() && net_speed::on(cx);
        if on == self.speed_task.is_some() {
            return;
        }
        self.speed_task = on.then(|| Self::follow_speed(cx));
        if !on {
            self.set_speed(None, cx);
        }
    }

    /// Reads the network's speed every second for as long as the task is kept. Nothing is read while the dock is away or the user hid
    /// the network button, and the first reading after that only starts the count: the time away is not averaged in.
    fn follow_speed(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let mut last = None;
            loop {
                let seen = this.update(cx, |me, cx| {
                    let hidden = cx.try_global::<crate::settings::Settings>().is_some_and(|s| status_order::is_hidden(&s.dock_status_hidden, Status::Network));
                    !hidden && !super::host::dock_away_on(me.mon, cx)
                });
                let Ok(seen) = seen else { break };
                let now = if seen { cx.background_executor().spawn(async { netspeed::read() }).await } else { None };
                let rate = last.as_ref().zip(now.as_ref()).and_then(|(a, b)| netspeed::rate(a, b));
                // (the last speed stays until the second reading after the dock came back, so the island does not change its width twice)
                if (rate.is_some() || (seen && now.is_none())) && this.update(cx, |me, cx| me.set_speed(rate, cx)).is_err() {
                    break;
                }
                last = now;
                cx.background_executor().timer(SPEED_EVERY).await;
            }
        })
    }

    /// The speed was read: the button and an open tip follow it. The same text draws nothing.
    fn set_speed(&mut self, rate: Option<netspeed::Rate>, cx: &mut Context<Self>) {
        let speed = rate.map(net_speed::Texts::of);
        if speed != self.speed {
            self.speed = speed;
            // (the button is wider with a speed in it: the island's width follows, as with the drives)
            self.drives_changed(cx);
            self.refresh_tip(Status::Network, cx);
        }
    }

    /// The tip over one of the island's own buttons says what is new at once, while the pointer rests on it. Only the text of a tip
    /// already shown, and only with the pointer on the button: the island is not always told the pointer left (`tip_on` may be stale),
    /// and a tip opened from here then stood where the pointer was not. After this update, not inside it (issue 193: showing the tip
    /// reads this island).
    fn refresh_tip(&self, which: Status, cx: &mut Context<Self>) {
        if self.tip_on == Some(OwnTip::Status(which))
            && let Some(anchor) = self.own_anchor(OwnTip::Status(which), cx)
            && geo::cursor().is_some_and(|(x, y)| anchor.rect.contains(x, y))
        {
            cx.defer(move |cx| super::tray_tip::update(Some(anchor), cx));
        }
    }

    /// Whether the last IME symbol stands for this reading: the same IME layout is still in front and this reading
    /// brought no symbol, as when a busy program did not answer in time (issue 7520). Pure.
    fn ime_mode_kept(prev: &rf_win::inputlang::Current, now: &rf_win::inputlang::Current) -> bool {
        now.ime_layout && now.ime.is_empty() && !now.no_window && prev.ime_layout && prev.code == now.code && !prev.ime.is_empty()
    }

    /// The input language was read: the button follows it. A reading without a window in front keeps the name that was shown.
    /// Returns what the island now holds.
    fn set_language(&mut self, mut now: rf_win::inputlang::Current, cx: &mut Context<Self>) -> rf_win::inputlang::Current {
        if now.code.is_empty() && now.shown() {
            now.code = self.lang.code.clone();
            now.ime = self.lang.ime.clone();
            now.mode = self.lang.mode;
            now.ime_layout = self.lang.ime_layout;
            now.tool = self.lang.tool.clone();
            // (the desktop in front with an IME in use: nothing to type in, the mode is a cross (`ime_off`), and the window's mode is
            // not kept; the IME's button stays. A reading that has not seen the desktop twice yet, as the first of the worker's next
            // round, keeps it.)
            now.no_window |= self.lang.no_window;
            if now.no_window && now.ime_layout {
                (now.ime, now.mode) = (String::new(), None);
            }
        }
        // (issue 7520: a busy program can leave the short IME question unanswered for one reading. That empty symbol
        // took the mode button away and the tray shifted beside it. While the same IME layout stays in front the last
        // symbol stands. The next answered reading still wins.)
        if Self::ime_mode_kept(&self.lang, &now) {
            now.ime = self.lang.ime.clone();
            now.mode = self.lang.mode;
        }
        // The input language's picture with an IME: the IME in use by its own icon, as Windows' taskbar shows it (read from the IME's
        // file once, on a worker).
        if let Some(tool) = now.tool.clone()
            && !self.ime_icons.contains_key(&tool.clsid)
        {
            self.ime_icons.insert(tool.clsid.clone(), None);
            cx.spawn(async move |this, cx| {
                let bgra = cx
                    .background_executor()
                    .spawn(async move {
                        let (file, index) = tool.icon.clone()?;
                        super::icons::load_bgra(&[rf_win::dock::IconSource::Resource { file, index }], IME_ICON_PX)
                    })
                    .await;
                let _ = this.update(cx, |me, cx| {
                    if let Some(img) = bgra.and_then(super::icons::to_image) {
                        me.ime_icons.insert(tool.clsid.clone(), Some(img));
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        if now != self.lang {
            // HyperIsland says the new keyboard language (Win+Space, the language bar): a change of the language itself, not of an
            // IME's mode, and not the first reading
            if !now.code.is_empty() && !self.lang.code.is_empty() && now.code != self.lang.code {
                let code = now.code.clone();
                cx.defer(move |cx| super::hyperisland::sources::push(rf_win::dock::hyperisland::Activity::Language { code }, cx));
            }
            self.lang = now;
            // (the button comes and goes with the second layout: the island's width follows, as with the drives)
            self.drives_changed(cx);
            // The tip over the IME's mode says the new mode at once, as the volume's says its new level: the mode also changes while
            // the pointer rests on it (the IME's key, or the desktop clicked), and the tip kept the old name.
            self.refresh_tip(Status::ImeMode, cx);
        }
        self.lang.clone()
    }

    /// A click on the IME's mode: what a click on Windows' own symbol does, a Japanese IME on or off (あ/A), a Chinese or Korean one
    /// between its letters and Latin ones (中/英, 가/A; `rf_win::inputlang::toggled`). The IME is asked with a short time limit: on a
    /// worker, and the island shows what it reads after.
    fn toggle_ime(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let now = cx.background_executor().spawn(async { (rf_win::inputlang::toggle_foreground_ime(), read_language()) }).await;
            if !now.0 {
                log::info!("dock: the IME was not turned on or off (no window in front, no IME, or it did not answer)");
            }
            let _ = this.update(cx, |me, cx| me.set_language(now.1, cx));
        })
        .detach();
    }

    /// The island's own buttons to draw now, in the user's order and without the ones the user hid (the settings `dock_status_order`
    /// and `dock_status_hidden`; `status_order::drawn`: the IME's mode with the input language). Safe removal is among them only while
    /// there is something to remove. They are the primary monitor's: a secondary monitor's island has none.
    fn status_buttons(&self, cx: &App) -> Vec<Status> {
        if !self.mon.is_home() {
            return Vec::new();
        }
        let (removable, languages, mode) = (!super::eject_view::drives(cx).is_empty(), self.lang.languages(), !self.lang.ime.is_empty() || self.ime_off());
        let list = match cx.try_global::<crate::settings::Settings>() {
            Some(s) => status_order::drawn(&s.dock_status_order, &s.dock_status_hidden, removable, languages, mode, super::sysstate::has_battery(cx)),
            None => status_order::drawn(&[], &[], removable, languages, mode, super::sysstate::has_battery(cx)),
        };
        // the tray strip leaves Windows' own icon out while its button is drawn here, and takes it back when the user hides the
        // button, so the icon falls back to the strip and its ^ panel instead of vanishing from both (issue 2741)
        let buttons = rf_win::trayhost::own_icons::OwnButtons {
            volume: list.contains(&Status::Volume),
            network: list.contains(&Status::Network),
            power: list.contains(&Status::Battery),
        };
        super::tray_feed::set_buttons_shown(buttons, list.contains(&Status::Security));
        list
    }

    /// Nothing can be typed in while an IME is in use (the desktop in front): the IME's mode is a cross, as on Windows' taskbar.
    fn ime_off(&self) -> bool {
        self.lang.no_window && self.lang.ime_layout
    }

    /// The icon of the IME in use, once it was read: the input language's picture while the window in front types through an IME.
    fn lang_icon(&self) -> Option<std::sync::Arc<RenderImage>> {
        self.lang.tool.as_ref().and_then(|t| self.ime_icons.get(&t.clsid).cloned().flatten())
    }

    /// The drives were read (by this island's own look every few seconds): kept where the panel reads them too, and when they
    /// changed the island's width and picture follow.
    fn set_drives(&mut self, drives: Vec<(char, String)>, cx: &mut Context<Self>) {
        // a drive that came after the first read (not one that was there when the dock started): AutoPlay, when we are the shell
        if self.drives_read {
            let before: Vec<char> = super::eject_view::drives(cx).iter().map(|(l, _)| *l).collect();
            for (letter, _) in drives.iter().filter(|(l, _)| !before.contains(l)) {
                crate::shell::autoplay::arrived(*letter);
            }
        }
        let changed = super::eject_view::set_drives(drives, cx);
        if changed || !self.drives_read {
            self.drives_read = true;
            self.drives_changed(cx);
        }
    }

    /// The island's own buttons on the screen (device px): the first one's left edge, the distance from one's left edge to the next
    /// one's, a button's width, and the glass they stand in as it is drawn now.
    fn status_geo(&self, cx: &App) -> Option<(i32, i32, i32, rf_win::dock::layout::Rect)> {
        let glass = rf_win::dock::layout::edge_axes(super::host::current_glass_rect_on(self.mon, Kind::Right, cx)?, super::host::dock_edge(cx).upright());
        let unit = super::host::side_unit_on(self.mon, cx)?;
        let u = |v: f32| rf_win::dock::layout::px(v, unit);
        Some((glass.left + u(plan::SIDE_PAD + self.tray_extra), u(plan::BUTTON + plan::RIGHT_GAP), u(plan::BUTTON), glass))
    }

    /// Where the pointer at `cursor` would put a dragged button: `None` when it is away from the island (more than the island's
    /// height above or below it, or more than a button beside it).
    fn status_target(&self, cursor: (i32, i32), cx: &App) -> Option<usize> {
        let cursor = if super::host::vertical(cx) { (cursor.1, cursor.0) } else { cursor };
        let (first, step, button, glass) = self.status_geo(cx)?;
        let near = cursor.1 >= glass.top - glass.height() && cursor.1 < glass.bottom + glass.height() && cursor.0 >= glass.left - step && cursor.0 < glass.right + step;
        let unit = super::host::side_unit_on(self.mon, cx)?;
        let widths: Vec<i32> = self.status_widths(cx).iter().map(|w| rf_win::dock::layout::px(*w, unit)).collect();
        near.then(|| status_order::drop_index(first, step - button, &widths, cursor.0))
    }

    /// Whether the pointer at `cursor` is on this button.
    fn status_hit(&self, which: Status, cursor: (i32, i32), cx: &App) -> bool {
        let cursor = if super::host::vertical(cx) { (cursor.1, cursor.0) } else { cursor };
        let Some((first, step, button, glass)) = self.status_geo(cx) else { return false };
        let Some(i) = self.status_buttons(cx).iter().position(|s| *s == which) else { return false };
        // (a wider button moves the buttons after it and is wider itself: `status_widths`)
        let Some(unit) = super::host::side_unit_on(self.mon, cx) else { return false };
        let widths = self.status_widths(cx);
        let extra = |w: f32| rf_win::dock::layout::px(w - plan::BUTTON, unit);
        let left = first + i as i32 * step + widths[..i].iter().map(|w| extra(*w)).sum::<i32>();
        rf_win::dock::layout::Rect::from_xywh(left, glass.top + (glass.height() - button) / 2, button + extra(widths[i]), button).contains(cursor.0, cursor.1)
    }

    /// The widths of the island's own buttons, in their order (dock units): `plan::BUTTON`, and on a horizontal dock the wider ones
    /// of the battery block (`plan::BATTERY_BLOCK_BUTTON`, `dock_battery_block`) and of the network's speed (`net_speed::button_width`,
    /// `dock_network_speed`). Along a side edge the column keeps its width, and both buttons stay square.
    fn status_widths(&self, cx: &App) -> Vec<f32> {
        let block = battery_block_wide(cx);
        let speed = self.speed.is_some() && !super::host::vertical(cx);
        self.status_buttons(cx)
            .iter()
            .map(|s| match s {
                Status::Battery if block => plan::BATTERY_BLOCK_BUTTON,
                Status::Network if speed => net_speed::button_width(),
                _ => plan::BUTTON,
            })
            .collect()
    }

    /// The left button went down on one of the island's own buttons: the pointer is looked at until it is up again.
    fn status_down(&mut self, which: Status, count: usize, cx: &mut Context<Self>) {
        // (a second button pressed while one is held is ignored)
        if self.status_press.is_some() {
            return;
        }
        let Some(at) = geo::cursor() else { return };
        let list_open = which == Status::Language && super::island_menu::language_list_pressed(self.mon, cx);
        self.status_press = Some(StatusPress { which, press: Press { button: PointerButton::Left, count, at, dragging: false }, target: None, list_open });
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(STATUS_POLL).await;
                if !this.update(cx, |me, cx| me.status_poll(cx)).unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    /// One look at the held button. False when the press is over: a drag that ended on the island wrote the new order, a press that
    /// never became a drag and ended on its button was that button's click.
    fn status_poll(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(mut sp) = self.status_press.take() else { return false };
        let cursor = geo::cursor().unwrap_or(sp.press.at);
        let scale = super::host::home_work(cx).map_or(1.0, |(s, _)| s);
        match ts::step(&mut sp.press, cursor, geo::any_button_down(), scale) {
            Step::Idle => {
                self.status_press = Some(sp);
                true
            }
            step @ (Step::DragBegan | Step::DragMove) => {
                let target = self.status_target(cursor, cx);
                if step == Step::DragBegan || target != sp.target {
                    cx.notify();
                }
                sp.target = target;
                self.status_press = Some(sp);
                true
            }
            Step::Released { dragged } => {
                if dragged {
                    let new = self.status_target(cursor, cx).and_then(|insert| {
                        let saved = cx.try_global::<crate::settings::Settings>().map(|s| s.dock_status_order.clone()).unwrap_or_default();
                        status_order::dropped(&saved, &self.status_buttons(cx), sp.which, insert)
                    });
                    if let Some(new) = new {
                        // (this process's own change of the settings: the save writes this key on top of the file as it is now)
                        crate::settings::update(cx, move |s| s.dock_status_order = new);
                    }
                } else if self.status_hit(sp.which, cursor, cx) {
                    if sp.which == Status::Language {
                        // (a second click closes it, as the other buttons close their panels)
                        if sp.list_open {
                            super::island_menu::close(geo::CloseCause::Button, cx);
                        } else {
                            self.open_methods_menu(cx);
                        }
                    } else if sp.which == Status::ImeMode {
                        self.toggle_ime(cx);
                    } else {
                        self.controls_from = Some(sp.which);
                        run_status(sp.which, cx);
                    }
                }
                cx.notify();
                false
            }
        }
    }

    /// The island's own buttons changed (the removable drives were read here or one was removed from the panel, or the settings gave
    /// them another order or hid one): the island's width and its picture follow.
    pub fn drives_changed(&mut self, cx: &mut Context<Self>) {
        let w = self.wanted_width(cx);
        if (w - self.reported).abs() > 0.5 {
            self.reported = w;
            super::host::set_width(self.mon, Kind::Right, w, cx);
        }
        cx.notify();
    }

    /// Clock width in dock units: at least `plan::clock_width`, expanded when the active dock font is wider.
    fn clock_width(&self) -> f32 {
        let base = plan::clock_width(&self.lines);
        self.clock_measure.as_ref().map_or(base, |(_, _, _, w)| base.max(*w))
    }

    /// How far the chevron of the hidden tray icons has turned over (0 to 1), and another frame while it is on its way. It goes with the
    /// time and the curve of the glass that grows into the panel, and turns round where it is when the panel does.
    fn tray_turn(&mut self, window: &mut Window, cx: &App) -> f32 {
        let (open, now) = (super::tray_strip::overflow_rect(cx).is_some(), super::backdrop::now_ms());
        if open != self.tray_turn.is_opening() {
            let animate = crate::settings::animations();
            if open { self.tray_turn.open(now, animate) } else { self.tray_turn.close(now, animate) }
        }
        if !self.tray_turn.settled(now) {
            window.request_animation_frame();
        }
        rf_win::dock::grow::ease_out(self.tray_turn.s_at(now))
    }

    fn sync_clock_measure(&mut self, window: &Window, cx: &App) {
        let font = super::host::dock_font(cx);
        if let Some((t, d, f, _)) = &self.clock_measure
            && *t == self.lines.time
            && *d == self.lines.date
            && *f == font
        {
            return;
        }
        let ts = window.text_system();
        let mut style_font = window.text_style().font();
        style_font.features = clock_features();
        if let Some(ref fam) = font {
            style_font.family = fam.clone().into();
        }
        let measure = |s: &str, size: f32| -> f32 {
            if s.is_empty() {
                return 0.0;
            }
            let run = TextRun { len: s.len(), font: style_font.clone(), color: black(), background_color: None, underline: None, strikethrough: None };
            f32::from(ts.layout_line(s, px(size), &[run], None).width)
        };
        let w = measure(&self.lines.time, plan::CLOCK_TIME_SIZE).max(measure(&self.lines.date, plan::CLOCK_DATE_SIZE)).ceil() + 2.0 * plan::CLOCK_PAD;
        self.clock_measure = Some((self.lines.time.clone(), self.lines.date.clone(), font, w));
    }

    fn show_bell(&self, cx: &App) -> bool {
        self.content.bell && !hide_bell_on(cx)
    }

    /// The width the content needs now (logical px). The primary monitor's: the symbols, the clock and the bell, and the tray strip's
    /// room; a secondary monitor's: the clock and, when there is room, the bell.
    fn wanted_width(&self, cx: &App) -> f32 {
        let bell = self.show_bell(cx);
        if super::host::vertical(cx) {
            let buttons = self.status_buttons(cx).len();
            let status = plan::status_block(buttons);
            // (the clock's length along the edge is its packed lines' height, never less than the horizontal block's, issue 1932)
            let clock = plan::vertical_height(&self.lines, self.clock_room(cx)).max(plan::CLOCK_H);
            return 2.0 * plan::SIDE_PAD + status + clock + self.tray_extra + if bell { plan::RIGHT_GAP + plan::BUTTON } else { 0.0 } + if self.mon.is_home() && show_desktop_on(cx) { plan::SHOW_DESKTOP_EXTRA } else { 0.0 };
        }
        let clock_w = self.clock_width();
        if self.mon.is_home() {
            plan::SIDE_PAD + plan::status_block_of(&self.status_widths(cx)) + clock_w + if bell { plan::RIGHT_GAP + plan::BUTTON } else { 0.0 } + plan::SIDE_PAD + self.tray_extra + if show_desktop_on(cx) { plan::SHOW_DESKTOP_EXTRA } else { 0.0 }
        } else {
            plan::right_width_secondary(clock_w, bell)
        }
    }

    /// The vertical clock block's length along the edge (dock units): its packed lines' height, never less than the horizontal
    /// block's (issue 1932 — the block used to be [`plan::CLOCK_H`] whatever the lines needed, so the wrapped extra lines spilled
    /// out of it).
    /// Stable vertical clock wrapping width: pinned to `THIN_HEIGHT` in unified thin mode so thin/full transitions never reflow mid-slide.
    fn clock_room(&self, cx: &App) -> f32 {
        let h = if cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_unified && s.dock_thin_when_maximized) {
            rf_win::dock::thin::THIN_HEIGHT
        } else {
            super::host::side_height_on(self.mon, cx)
        };
        plan::vertical_room(h)
    }

    fn vertical_clock_h(&self, cx: &App) -> f32 {
        plan::vertical_height(&self.lines, self.clock_room(cx)).max(plan::CLOCK_H)
    }

    /// The host's layout may have changed what this island holds (the bell, by the monitor's width): true when it did.
    fn sync_content(&mut self, cx: &App) -> bool {
        let content = super::host::content_on(self.mon, cx);
        std::mem::replace(&mut self.content, content) != content
    }

    /// Reads the time and the user's formats again (a minute or a second went by, or the system time or zone changed).
    pub fn refresh_clock(&mut self, cx: &mut Context<Self>) {
        let lines = clock_lines(self.seconds, cx);
        if lines != self.lines {
            self.lines = lines;
            let w = self.wanted_width(cx);
            if (w - self.reported).abs() > 0.5 {
                self.reported = w;
                super::host::set_width(self.mon, Kind::Right, w, cx);
            }
            cx.notify();
        }
    }

    /// The tray strip needs `extra` logical px of the island's width (0: it has gone). All three islands are placed again.
    pub fn set_tray_extra(&mut self, extra: f32, cx: &mut Context<Self>) {
        if (extra - self.tray_extra).abs() < 0.01 {
            return;
        }
        self.tray_extra = extra;
        let w = self.wanted_width(cx);
        if (w - self.reported).abs() > 0.5 {
            self.reported = w;
            super::host::set_width(self.mon, Kind::Right, w, cx);
        }
        cx.notify();
    }

    /// A right click at `at` (the window's logical px): the island's menu for what is there (`island_menu`): the empty glass (or
    /// anywhere on the island with Shift held, or a plain right click on the overflow chevron), one of the island's own symbols, the
    /// clock or the bell. Without Shift, a tray icon's right click is its program's: nothing here. The volume symbol's right click
    /// is its menu (sound settings, volume mixer) only with its switch on; off, it is the output devices (`open_output_devices`).
    fn right_click(&mut self, at: Point<Pixels>, shift: bool, cx: &mut Context<Self>) {
        let spot = if shift {
            super::island_menu::Spot::Glass
        } else {
            let Some(spot) = self.spot_at(at, true, cx) else { return };
            if spot == super::island_menu::Spot::Status(Status::Volume) && !volume_right_click_opens_menu(cx) {
                return;
            }
            spot
        };
        let Some((x, _)) = geo::cursor() else { return };
        let offered = if self.mon.is_home() { super::island_menu::offered(self.lang.shown(), super::sysstate::has_battery(cx)) } else { Vec::new() };
        let tray = self.mon.is_home() && super::tray_strip::shape(cx).is_some();
        let req = super::island_menu::MenuRequest { kind: Kind::Right, spot, mon: self.mon, offered, tray, anchor_x: x as f32, glass: self.glass.clone(), ime: None };
        // The IME's mode: its menu has the IME's modes and settings first, as Windows' own does. The window that types and its mode
        // are read now, before the menu takes the keyboard; the IME is asked with a short time limit and the registry is read, so on a
        // worker, and the menu opens after.
        if spot == super::island_menu::Spot::Status(Status::ImeMode) {
            cx.spawn(async move |_, cx| {
                let ime = cx
                    .background_executor()
                    .spawn(async {
                        // (the IME in use, when it can be told: only its settings, as its own menu on Windows' taskbar has; else
                        // every IME's)
                        let tools = rf_win::inputlang::ime_tools();
                        let active = rf_win::inputlang::active_tool(&tools);
                        let tools = match active {
                            Some(i) => tools.into_iter().skip(i).take(1).collect(),
                            None => tools,
                        };
                        super::island_menu::ImeMenu { target: rf_win::inputlang::japanese_ime_of_foreground(), tools, ..Default::default() }
                    })
                    .await;
                cx.update(|cx| super::island_menu::open(super::island_menu::MenuRequest { ime: Some(ime), ..req }, cx));
            })
            .detach();
            return;
        }
        super::island_menu::open(req, cx);
    }

    /// A click on the input language: the user's input methods to switch to, the one in use ticked, as Windows 11's taskbar lists
    /// them on a click on its button (`rf_win::inputlang::methods_of`: each keyboard layout, and each IME in its language's place).
    /// Read on a worker (registry reads and the window in front's threads), and the menu opens after. The list is read again here,
    /// not the one the reading of the indicator keeps, so an IME just added is in it.
    fn open_methods_menu(&mut self, cx: &mut Context<Self>) {
        let Some((x, _)) = geo::cursor() else { return };
        let spot = super::island_menu::Spot::Status(Status::Language);
        let offered = if self.mon.is_home() { super::island_menu::offered(self.lang.shown(), super::sysstate::has_battery(cx)) } else { Vec::new() };
        let tray = self.mon.is_home() && super::tray_strip::shape(cx).is_some();
        let req = super::island_menu::MenuRequest { kind: Kind::Right, spot, mon: self.mon, offered, tray, anchor_x: x as f32, glass: self.glass.clone(), ime: None };
        cx.spawn(async move |_, cx| {
            let ime = cx
                .background_executor()
                .spawn(async move {
                    use rf_win::inputlang as il;
                    let tools = il::methods_of(&il::layouts(), &il::ime_tools(), il::layout_name);
                    let active = il::of_foreground().and_then(|(_, layout)| il::active_method(&tools, layout));
                    // (each IME's own icon, read from its file, for its row; a keyboard layout has none)
                    let icons: Vec<_> = tools
                        .iter()
                        .map(|t| t.icon.clone().and_then(|(file, index)| super::icons::load_bgra(&[rf_win::dock::IconSource::Resource { file, index }], IME_ICON_PX)))
                        .collect();
                    // (each row's language by the name Windows' list gives it, and a keyboard layout's short name for its icon's place)
                    let langs = tools.iter().map(|t| il::language_name(t.lang)).collect();
                    let codes = tools.iter().map(|t| if t.layout != 0 { il::code(t.layout) } else { String::new() }).collect();
                    // (nothing to list, as when the layouts could not be read: the button's usual menu instead of an empty one)
                    let only = !tools.is_empty();
                    (super::island_menu::ImeMenu { target: None, tools, active, switch: true, only, icons: Vec::new(), langs, codes }, icons)
                })
                .await;
            let (mut ime, icons) = ime;
            ime.icons = icons.into_iter().map(|b| b.and_then(super::icons::to_image)).collect();
            cx.update(|cx| super::island_menu::open(super::island_menu::MenuRequest { ime: Some(ime), ..req }, cx));
        })
        .detach();
    }

    /// A left press at `at`: the second of a double click on the empty glass shows the desktop (again: brings the windows back), as
    /// the island's menu says beside "Masaüstünü göster".
    fn left_down(&mut self, at: Point<Pixels>, clicks: usize, cx: &mut Context<Self>) {
        if clicks == 2 && self.spot_at(at, false, cx) == Some(super::island_menu::Spot::Glass) {
            crate::shell::keylayer::toggle_show_desktop();
        }
    }

    /// What is at `at` (the window's logical px): the empty glass (the "Show desktop" strip counts as glass only for menus, and for a right click
    /// `for_menu = true` the tray overflow chevron counts as glass too), one of the island's own symbols, the clock or the bell.
    /// `None` off the glass and on a tray icon (and on the chevron for a left double click, so double-clicking it never minimizes windows).
    fn spot_at(&self, at: Point<Pixels>, for_menu: bool, cx: &App) -> Option<super::island_menu::Spot> {
        use super::island_menu::Spot;
        let k = super::host::side_size_on(self.mon, cx);
        let [ml, mt, ..] = super::host::insets_on(self.mon, Kind::Right, cx).margins;
        let point = ((f32::from(at.x) - ml) / k, (f32::from(at.y) - mt) / k);
        let point = if super::host::vertical(cx) { (point.1, point.0) } else { point };
        let (width, height) = (self.wanted_width(cx), super::host::side_height_on(self.mon, cx));
        let controls = self.controls(cx);
        if super::empty::side_is_empty(width, height, &controls, point) {
            return Some(Spot::Glass);
        }
        let down = (height - rf_win::dock::layout::SIDE_HEIGHT) / 2.0;
        let hit = controls.iter().position(|b| point.0 >= b[0] && point.0 < b[0] + b[2] && point.1 >= b[1] + down && point.1 < b[1] + down + b[3])?;
        if !self.mon.is_home() {
            return Some(if hit == 0 { Spot::Clock } else { Spot::Bell });
        }
        let shape = super::tray_strip::shape(cx);
        let visible = shape.map_or(0, |s| s.visible);
        let has_chevron = shape.is_some_and(|s| s.chevron);
        let buttons = self.status_buttons(cx);
        classify_home_hit(hit, visible, has_chevron, &buttons, self.show_bell(cx), for_menu)
    }

    /// The boxes of the island's controls, dock units from its glass's top left corner (`empty.rs`).
    fn controls(&self, cx: &App) -> Vec<[f32; 4]> {
        let clock_width = if super::host::vertical(cx) { self.vertical_clock_h(cx) } else { self.clock_width() };
        let bell = self.show_bell(cx);
        if self.mon.is_home() {
            let mut c = super::empty::right_controls_with_bell(clock_width, super::tray_strip::shape(cx), self.tray_extra, &self.status_widths(cx), bell);
            // the "Show desktop" strip after the bell (or the clock when the bell is hidden), the island's full height
            if show_desktop_on(cx)
                && let Some(last) = c.last().copied()
            {
                c.push([last[0] + last[2] + plan::RIGHT_GAP, 0.0, plan::SHOW_DESKTOP_W + plan::SIDE_PAD, super::host::side_height_on(self.mon, cx)]);
            }
            c
        } else {
            super::empty::right_controls_secondary(clock_width, bell)
        }
    }

    /// Files are held over the "Show desktop" strip (`over`) or have left it. After [`DESKTOP_HOLD`] there the desktop is shown and the
    /// files can be let go on it, as over the end of Windows' taskbar (issue 5493: the strip took no notice of them). It is what a
    /// click there does.
    fn drag_over_strip(&mut self, over: bool, cx: &mut Context<Self>) {
        if !over {
            self.desktop_hold = None;
            return;
        }
        if self.desktop_hold.is_some() {
            return;
        }
        self.desktop_hold = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DESKTOP_HOLD).await;
            let _ = this.update(cx, |_, cx| {
                // (the files are still in the hand; leaving the strip has ended this task)
                if cx.has_active_drag() {
                    crate::shell::keylayer::toggle_show_desktop();
                }
            });
        }));
    }

    /// The pointer rests on (`on`) or left one of the island's own controls: the tray's tooltip window shows its name above it, as
    /// Windows' taskbar does for its symbols and its clock (issue 147: "The icons in the right dock don't show a tooltip when hovering
    /// over them"). A toolkit tooltip cannot be used: it is drawn inside the island's window, which is cut to the island's shape.
    fn own_hover(&mut self, which: OwnTip, on: bool, cx: &mut Context<Self>) {
        if !on {
            // (moving from one control to the next is a leave and then an enter: the tip is told only if nothing was entered)
            self.tip_on = self.tip_on.filter(|t| *t != which);
            cx.spawn(async move |this, cx| {
                let still = this.update(cx, |me, _| me.tip_on.is_some()).unwrap_or(false);
                if !still {
                    let _ = cx.update(|cx| super::tray_tip::hover(None, cx));
                }
            })
            .detach();
            return;
        }
        self.tip_on = Some(which);
        let anchor = self.own_anchor(which, cx);
        super::tray_tip::hover(anchor, cx);
    }

    /// Where one of the island's own controls is on the screen (device px), with its tip's text.
    fn own_anchor(&self, which: OwnTip, cx: &App) -> Option<super::tray_tip::Anchor> {
        let edge = super::host::dock_edge(cx).upright();
        let logical = rf_win::dock::layout::edge_axes(super::host::current_glass_rect_on(self.mon, Kind::Right, cx)?, edge);
        let unit = super::host::side_unit_on(self.mon, cx)?;
        let clock_w = if super::host::vertical(cx) { self.vertical_clock_h(cx) } else { self.clock_width() };
        let bell = self.show_bell(cx);
        let (controls, first_button) = if self.mon.is_home() {
            let shape = super::tray_strip::shape(cx);
            let cells = shape.map_or(0, |s| s.visible + usize::from(s.chevron));
            (super::empty::right_controls_with_bell(clock_w, shape, self.tray_extra, &self.status_widths(cx), bell), cells)
        } else {
            (super::empty::right_controls_secondary(clock_w, bell), 0)
        };
        let buttons = self.status_buttons(cx);
        let clock_ix = if self.mon.is_home() { first_button + buttons.len() } else { 0 };
        let (ix, text) = match which {
            OwnTip::Status(s) => (
                first_button + buttons.iter().position(|b| *b == s)?,
                // (the battery says its level and what it is doing, as Windows' own does)
                match s {
                    Status::Battery => super::sysstate::battery_tip(cx),
                    // (the network says what the PC is connected through, as Windows' own does, and the speed while it is read)
                    Status::Network => network_tip(super::sysstate::network(cx), self.speed.as_ref()),
                    // (the volume says its level, as Windows' own symbol does: issue 147, "the Volume % when changing the volume")
                    Status::Volume => volume_tip(rf_win::sysstatus::audio::snapshot().filter(|a| a.available).map(|a| (a.volume, a.muted))),
                    // (the IME's mode by its name, as Windows' own symbol says it; the symbol itself for an IME whose modes have no
                    // name here)
                    Status::ImeMode if self.ime_off() => crate::t!("IME devre dışı").to_string(),
                    Status::ImeMode => self.lang.mode.map_or_else(|| self.lang.ime.clone(), |m| super::island_menu::mode_name(m).to_string()),
                    // (the input language with an IME: the IME in use by its name, when it can be told)
                    Status::Language if self.lang.ime_layout => self.lang.tool.as_ref().map_or_else(|| super::status_card::name(s).to_string(), |t| t.name.clone()),
                    _ => super::status_card::name(s).to_string(),
                },
            ),
            OwnTip::Clock => (clock_ix, rf_win::dock::clock::long_date().unwrap_or_else(|| self.lines.date.clone())),
            OwnTip::Bell => (clock_ix + 1, crate::t!("Bildirimler").to_string()),
            OwnTip::ShowDesktop => (clock_ix + 1 + usize::from(bell), crate::t!("Masaüstünü göster").to_string()),
        };
        let b = match (which, controls.get(ix).copied()) {
            (_, Some(b)) => b,
            // (the "Show desktop" strip is not among the controls: it stands after the bell, the island's full height)
            (OwnTip::ShowDesktop, None) => {
                let bell = controls.last().copied()?;
                [bell[0] + bell[2] + plan::RIGHT_GAP, 0.0, plan::SHOW_DESKTOP_W + plan::SIDE_PAD, super::host::side_height_on(self.mon, cx)]
            }
            _ => return None,
        };
        let d = |v: f32| rf_win::dock::layout::px(v, unit);
        let glass = rf_win::dock::layout::edge_axes(logical, edge);
        let down = (super::host::side_height_on(self.mon, cx) - rf_win::dock::layout::SIDE_HEIGHT) / 2.0;
        let rect = rf_win::dock::layout::edge_axes(rf_win::dock::layout::Rect::from_xywh(logical.left + d(b[0]), logical.top + d(b[1] + if super::host::vertical(cx) { down } else { 0.0 }), d(b[2]), d(b[3])), edge);
        Some(super::tray_tip::Anchor { key: which.key(), text, rect, clear_top: glass.top.min(rect.top) })
    }

    /// The island's glass (the tray strip's tips take its tone).
    pub fn island_glass(&self) -> Rc<RefCell<IslandGlass>> {
        self.glass.clone()
    }

    /// The focus the island's keys go to while the keyboard is in the tray strip.
    pub fn focus_handle(&self) -> Option<FocusHandle> {
        self.focus.clone()
    }
}

/// What a click on one of the island's own buttons does: safe removal opens our own panel with the drives, Windows Security opens
/// that app, the network and the volume symbol open the control centre. (The input language is the island's own:
/// `RightIsland::open_methods_menu`; the island does not take the focus, so the window the user types in is still in front.)
fn run_status(which: Status, cx: &mut App) {
    match which {
        Status::Eject => super::panel::toggle_eject(cx),
        Status::Security => super::panel_parts::open_uri("windowsdefender:"),
        // (the island's own: `RightIsland::open_methods_menu`, `RightIsland::toggle_ime`)
        Status::Language | Status::ImeMode => {}
        Status::Volume => open_volume(cx),
        Status::Network | Status::Battery => open_controls(cx),
    }
}

/// One of the island's own buttons as it looks; what it does is `run_status`, started by the island when a press ends on it
/// (`RightIsland::status_poll`), because the same press may turn into a drag. (`k` is the dock's size factor: the lengths are dock
/// units.)
fn icon_button(id: &'static str, icon: L, pal: Palette, k: f32) -> impl IntoElement {
    let (hover, pressed) = (pal.hover_fill().hsla(), pal.press_plate().hsla());
    div()
        .id(id)
        .size(px(plan::BUTTON * k))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(8. * k))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .active(move |s| s.bg(pressed))
        // (18, not 16: the island's symbols looked small for its height, issue 455)
        .child(Icon::new(icon).size(px(STATUS_GLYPH * k)).text_color(pal.text().hsla()))
}

/// The network button, with the speed beside its symbol when there is one to show (`dock_network_speed`). A Wi-Fi signal of fewer than
/// full bars is drawn over the whole symbol in a faint tone, as Windows' taskbar does: the symbols of fewer bars have no top arcs, so
/// alone they sat low in the button beside the others, and read as a weak signal even at two bars of three (#2376).
fn network_button(icon: L, speed: Option<&net_speed::Texts>, pal: Palette, k: f32) -> gpui::AnyElement {
    let (hover, pressed) = (pal.hover_fill().hsla(), pal.press_plate().hsla());
    let glyph = px(STATUS_GLYPH * k);
    let weak = matches!(icon, L::WifiZero | L::WifiLow | L::WifiHigh);
    div()
        .id("dock-network")
        .w(px(speed.map_or(plan::BUTTON, |_| net_speed::button_width()) * k))
        .h(px(plan::BUTTON * k))
        .px(px((plan::BUTTON - STATUS_GLYPH) / 2.0 * k))
        .gap(px(plan::SPEED_GAP * k))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(8. * k))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .active(move |s| s.bg(pressed))
        .child(
            div()
                .relative()
                .flex_shrink_0()
                .size(glyph)
                .when(weak, |d| d.child(Icon::new(L::Wifi).size(glyph).text_color(pal.text().hsla().opacity(0.3))))
                .child(div().absolute().top_0().left_0().child(Icon::new(icon).size(glyph).text_color(pal.text().hsla()))),
        )
        .children(speed.map(|s| net_speed::lines(s, pal, k)))
        .into_any_element()
}

/// The battery button: its symbol alone, or (`dock_battery_level`) a smaller symbol over the percentage, both coloured when the
/// battery charges or runs low (see `cc_model::battery_tone`), or (`dock_battery_block`) a filled block (`battery_level_block`), which on a
/// horizontal dock has a wider button (`battery_block_wide`).
fn battery_button(cx: &App, pal: Palette, k: f32) -> gpui::AnyElement {
    let icon = super::sysstate::battery_icon(cx);
    let level = cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_battery_level);
    let snap = cx.try_global::<super::sysstate::SysState>().map(|s| s.battery);
    let block = cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_battery_block);
    if let Some(snap) = snap.filter(|_| block) {
        let (hover, pressed) = (pal.hover_fill().hsla(), pal.press_plate().hsla());
        let width = if battery_block_wide(cx) { plan::BATTERY_BLOCK_BUTTON } else { plan::BUTTON };
        return div()
            .id("dock-battery")
            .w(px(width * k))
            .h(px(plan::BUTTON * k))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8. * k))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .active(move |s| s.bg(pressed))
            .child(battery_level_block(&super::cc_model::battery_block(&snap), pal, k))
            .into_any_element();
    }
    let Some(snap) = snap.filter(|_| level) else { return icon_button("dock-battery", icon, pal, k).into_any_element() };
    let color: gpui::Hsla = match super::cc_model::battery_tone(&snap) {
        super::cc_model::BatteryTone::Plain => pal.text().hsla(),
        super::cc_model::BatteryTone::Charging => gpui::rgb(0x3fb950).into(),
        super::cc_model::BatteryTone::Low => gpui::rgb(0xf0a030).into(),
        super::cc_model::BatteryTone::Critical => gpui::rgb(0xf0504a).into(),
    };
    let (hover, pressed) = (pal.hover_fill().hsla(), pal.press_plate().hsla());
    let mut b = div()
        .id("dock-battery")
        .size(px(plan::BUTTON * k))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .rounded(px(8. * k))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .active(move |s| s.bg(pressed))
        .child(Icon::new(icon).size(px(14. * k)).text_color(color));
    if let Some(p) = snap.percent {
        b = b.child(
            div().text_size(px(9. * k)).line_height(px(10. * k)).font_weight(gpui::FontWeight::SEMIBOLD).text_color(color).child(SharedString::from(crate::i18n::pct(f32::from(p)))),
        );
    }
    b.into_any_element()
}

/// Whether the battery button is the battery block's wider one (`dock_battery_block`, a horizontal dock, a battery to show).
fn battery_block_wide(cx: &App) -> bool {
    !super::host::vertical(cx)
        && cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_battery_block)
        && cx.try_global::<super::sysstate::SysState>().is_some_and(|s| s.battery.present)
}

/// `dock_battery_block`: the level as Samsung's One UI 7 shows it, a rounded block, its track the text's colour faint, filled from
/// the left (`cc_model::battery_block`'s tone) as far as the level, and in it the state's small picture and the number in the
/// island's own dark (on the dark glass) or light (on the light glass), so they read on the fill and on the track alike. The whole
/// width of the button's square: smaller, the picture before the number could not be made out.
fn battery_level_block(b: &super::cc_model::BatteryBlock, pal: Palette, k: f32) -> gpui::AnyElement {
    use super::cc_model::BatteryTone;
    const W: f32 = 32.;
    // (19 high it stood out above the other symbols; 16 is about Windows' own battery's height)
    const H: f32 = 16.;
    const R: f32 = 5.;
    let fill: Hsla = match b.tone {
        BatteryTone::Plain => pal.text().hsla(),
        BatteryTone::Charging => gpui::rgb(0x3fb950).into(),
        BatteryTone::Low => gpui::rgb(0xf0a030).into(),
        BatteryTone::Critical => gpui::rgb(0xf0504a).into(),
    };
    // (the colours at full strength jumped out of the island; half their saturation reads as the state without shouting)
    let mut fill = fill;
    fill.s *= 0.55;
    let mut track = pal.text().hsla();
    track.a *= 0.4;
    // (dark on the dark glass's white fill, white on the light glass's dark one; the palette turns between the two)
    let ink = super::look::Tint::mix(super::look::Tint::new(0x101010, 1.0), super::look::Tint::new(0xffffff, 1.0), pal.mix).hsla();
    // (painted as the block's own shape cut off at the level, not as a bar rounded on its left: at a few percent such a bar is
    // narrower than the corner, and its square ends stuck out over the block's rounded edge)
    let level = b.fill;
    let bar = canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let (x, y) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
            let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            let outline = super::cc_model::battery_fill_outline(w, h, R * k, w * level);
            if outline.len() < 3 {
                return;
            }
            let pts: Vec<Point<Pixels>> = outline.iter().map(|&(a, b)| point(px(x + a), px(y + b))).collect();
            let mut path = PathBuilder::fill();
            path.add_polygon(&pts, true);
            if let Ok(path) = path.build() {
                window.paint_path(path, fill);
            }
        },
    )
    .absolute()
    .left_0()
    .top_0()
    .size_full();
    let glyph = b.glyph.map(|g| match g {
        L::Zap => filled_bolt(ink, 11. * k),
        L::TriangleAlert => bold_exclamation(ink, 11. * k),
        _ => Icon::new(g).size(px(11. * k)).text_color(ink).into_any_element(),
    });
    let content = h_flex()
        .absolute()
        .left_0()
        .top_0()
        .size_full()
        .items_center()
        .justify_center()
        .gap(px(1. * k))
        .children(glyph)
        .child(div().text_size(px(11. * k)).line_height(px(H * k)).font_weight(gpui::FontWeight::BOLD).text_color(ink).child(SharedString::from(b.number.clone())));
    div().relative().w(px(W * k)).h(px(H * k)).rounded(px(R * k)).bg(track).child(bar).child(content).into_any_element()
}

/// A bare, bold "!" for the battery block when the battery is all but empty (Lucide's own sit in a circle or a triangle, which at a
/// dozen pixels in a 16 px block read as a blot). As narrow as the mark itself, so it sits close to the number.
fn bold_exclamation(color: Hsla, size: f32) -> gpui::AnyElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            // on a 10 by 24 grid: a stroke narrowing downwards, and a dot under it
            const STROKE: [(f32, f32); 4] = [(2.5, 2.), (7.5, 2.), (6.5, 15.5), (3.5, 15.5)];
            const DOT: [(f32, f32); 4] = [(2.75, 18.), (7.25, 18.), (7.25, 22.), (2.75, 22.)];
            let s = f32::from(bounds.size.height) / 24.;
            let (x, y) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
            for part in [&STROKE, &DOT] {
                let pts: Vec<Point<Pixels>> = part.iter().map(|&(a, b)| point(px(x + a * s), px(y + b * s))).collect();
                let mut b = PathBuilder::fill();
                b.add_polygon(&pts, true);
                if let Ok(path) = b.build() {
                    window.paint_path(path, color);
                }
            }
        },
    )
    .w(px(size * 10. / 24.))
    .h(px(size))
    .into_any_element()
}

/// Lucide's bolt filled (its own is an outline, which at a dozen pixels reads as a scribble).
fn filled_bolt(color: Hsla, size: f32) -> gpui::AnyElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            // Lucide's bolt on its 24 grid, as a polygon
            const BOLT: [(f32, f32); 6] = [(4., 14.), (14., 2.), (12., 10.), (20., 10.), (10., 22.), (12., 14.)];
            let s = f32::from(bounds.size.width) / 24.;
            let (x, y) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
            let pts: Vec<Point<Pixels>> = BOLT.iter().map(|&(a, b)| point(px(x + a * s), px(y + b * s))).collect();
            let mut b = PathBuilder::fill();
            b.add_polygon(&pts, true);
            if let Ok(path) = b.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(px(size))
    .into_any_element()
}

/// Whether a polled reading `now` yields the same indicator state as `prev` after [`RightIsland::set_language`]
/// applies its normalisation: an elevated or busy foreground window that cannot answer `WM_IME_CONTROL` returns an
/// empty `ime` which `set_language` keeps as `prev.ime` (#7520, #8303), so treating it as changed would spin the poller.
fn language_poll_same(prev: &rf_win::inputlang::Current, now: &rf_win::inputlang::Current) -> bool {
    let ime_kept = RightIsland::ime_mode_kept(prev, now);
    now.no_window == prev.no_window
        && now.layouts == prev.layouts
        && now.methods == prev.methods
        && now.has_ime == prev.has_ime
        && (now.code.is_empty()
            || (now.code == prev.code
                && now.ime_layout == prev.ime_layout
                && now.tool == prev.tool
                && (ime_kept || (now.ime == prev.ime && now.mode == prev.mode))))
}

/// Whether the right island needs continuous input-language polling: HyperIsland announces a switch, over a full-screen window
/// too, or the button is there and no full-screen window hides it.
fn language_poll_needed(mon: MonId, cx: &App) -> bool {
    let hidden = super::host::is_fullscreen_on(mon, cx);
    cx.try_global::<crate::settings::Settings>()
        .is_none_or(|s| s.dock_hyperisland || (!hidden && !status_order::is_hidden(&s.dock_status_hidden, Status::Language)))
}

/// The input language as the island reads it. `RUSTYFILES_DOCK_LANG=ENG` stands in for a second keyboard layout on a PC that has one,
/// so that the button can be looked at there (a developer's switch: a click still asks the window in front, which then has nothing
/// to switch to).
fn read_language() -> rf_win::inputlang::Current {
    static OVERRIDE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let code = OVERRIDE.get_or_init(|| {
        std::env::var("RUSTYFILES_DOCK_LANG")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    });
    match code {
        Some(code) => rf_win::inputlang::Current { layouts: 2, methods: 2, code: rf_win::inputlang::short_code(code, ""), ..Default::default() },
        None => rf_win::inputlang::current(),
    }
}

/// The input-language button: the language's short name ("TUR", "ENG") in a button of the others' size, as Windows' taskbar writes it.
/// The IME's mode button is the same with the IME's symbol ("あ", "A", "中"), larger, as Windows' does (`id` tells them apart).
/// Before the first reading with a window in front there is no name yet: the symbol stands in.
fn lang_button(id: &'static str, code: &str, pal: Palette, k: f32) -> gpui::AnyElement {
    if code.is_empty() {
        return icon_button(id, L::Languages, pal, k).into_any_element();
    }
    let (hover, pressed) = (pal.hover_fill().hsla(), pal.press_plate().hsla());
    let (size, line) = if code.chars().count() == 1 { (14., 18.) } else { (11., 14.) };
    div()
        .id(id)
        .size(px(plan::BUTTON * k))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(8. * k))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .active(move |s| s.bg(pressed))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(pal.text().hsla())
        .child(div().text_size(px(size * k)).line_height(px(line * k)).child(SharedString::from(code.to_string())))
        .into_any_element()
}

/// The input language's button while the window in front types through an IME: the IME in use by its own icon, as Windows' taskbar
/// shows it (`rf_win::inputlang::active_tool`); a keyboard while the IME in use cannot be told (with "a different input method for
/// each app window" on) or its icon is not read yet.
fn ime_button(icon: Option<std::sync::Arc<RenderImage>>, pal: Palette, k: f32) -> gpui::AnyElement {
    let Some(icon) = icon else { return icon_button("dock-ime", L::Keyboard, pal, k).into_any_element() };
    let (hover, pressed) = (pal.hover_fill().hsla(), pal.press_plate().hsla());
    div()
        .id("dock-ime")
        .size(px(plan::BUTTON * k))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(8. * k))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .active(move |s| s.bg(pressed))
        .child(gpui::img(icon).size(px(20. * k)))
        .into_any_element()
}

/// The island's own button that belongs to the open panel. The network, the volume and the battery symbol all open the control centre:
/// the one that was pressed (`from`), or the first of them on the island when a key opened it.
fn lit_status(open: Option<geo::PanelId>, from: Option<Status>, buttons: &[Status]) -> Option<Status> {
    let opens_controls = |b: &Status| matches!(b, Status::Network | Status::Volume | Status::Battery);
    match open? {
        super::panel::EJECT => Some(Status::Eject),
        super::panel::CONTROL_CENTRE_ID => from.filter(opens_controls).or_else(|| buttons.iter().copied().find(opens_controls)),
        _ => None,
    }
}

/// Whether the symbols open our own control centre (the setting "rustyfiles denetim merkezini kullan"; on by default).
fn own_control_centre(cx: &App) -> bool {
    cx.try_global::<crate::settings::Settings>().is_none_or(|s| s.dock_own_control_centre)
}

/// Whether the clock opens our own calendar (the setting "rustyfiles takvimini kullan"; on by default).
fn own_calendar(cx: &App) -> bool {
    cx.try_global::<crate::settings::Settings>().is_none_or(|s| s.dock_own_calendar)
}

/// Whether the bell opens our own notification panel (the setting "rustyfiles bildirim panelini kullan"; on by default).
fn own_notifications(cx: &App) -> bool {
    cx.try_global::<crate::settings::Settings>().is_none_or(|s| s.dock_own_notifications)
}

/// What a click on the clock does: our calendar, or Windows' notification centre and calendar (Win+N) as before.
fn open_calendar(mon: MonId, cx: &mut App) {
    if own_calendar(cx) {
        super::panel::toggle_calendar_on(mon, cx);
    } else {
        rf_win::dock::triggers::notification_center();
    }
}

/// What a click on the bell does: our notification panel, or Windows' notification centre (Win+N) as before.
fn open_notifications(mon: MonId, cx: &mut App) {
    if own_notifications(cx) {
        super::panel::toggle_notifications_on(mon, cx);
    } else {
        rf_win::dock::triggers::notification_center();
    }
}

/// The setting "Saatte saniyeleri göster".
pub fn clock_seconds_on(cx: &App) -> bool {
    cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_clock_seconds)
}

/// The clock's and the date's text is drawn without kerning. Inal Sans pulls a full stop under the 7 before it by the full stop's
/// whole width, so "27.12" read as "2712" at the date's size.
fn clock_features() -> FontFeatures {
    FontFeatures::new([(FontFeatureTag::expect_valid(*b"kern"), 0)])
}

/// The clock's lines as the island shows them: the time, and the date unless the setting leaves it out (`dock_clock_hide_date`;
/// an empty date is a clock of one line).
pub fn clock_lines(seconds: bool, cx: &App) -> ClockLines {
    let lines = clock::system_lines(seconds);
    let hide_date = cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_clock_hide_date);
    without_date(lines, hide_date)
}

fn without_date(lines: ClockLines, hide_date: bool) -> ClockLines {
    if hide_date { ClockLines { date: String::new(), ..lines } } else { lines }
}

/// The setting to hide the notification bell on the Dock (issue 8332).
fn hide_bell_on(cx: &App) -> bool {
    cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_hide_bell)
}

/// The setting "Masaüstünü göster şeridi" (issue 127).
pub(super) fn show_desktop_on(cx: &App) -> bool {
    cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_show_desktop)
}

/// The "Show desktop" strip: a thin bar with a hairline on its left, as at the end of Windows' taskbar. A click minimizes every window
/// and shows the desktop, the next one brings them back (Win+D's own toggle, `shell::keylayer`).
fn show_desktop_strip(pal: Palette, k: f32, vertical: bool) -> Stateful<Div> {
    rf_ui::a11y::button(div().id("dock-show-desktop"), crate::t!("Masaüstünü göster"))
        .when(!vertical, |d| d.ml(px(plan::RIGHT_GAP * k)).w(px((plan::SHOW_DESKTOP_W + plan::SIDE_PAD) * k)).mr(px(-plan::SIDE_PAD * k)).h(px(plan::BUTTON * k)))
        .when(vertical, |d| d.mt(px(plan::RIGHT_GAP * k)).h(px((plan::SHOW_DESKTOP_W + plan::SIDE_PAD) * k)).mb(px(-plan::SIDE_PAD * k)).w(px(plan::BUTTON * k)))
        .flex_shrink_0()
        .rounded(px(3. * k))
        // the hairline stands between the strip and the clock: on its left on a horizontal dock, on its top on a vertical one (a
        // Discord report, 2026-12-19: on a right-side Dock the line ran down the strip's side)
        .when(!vertical, |d| d.border_l_1())
        .when(vertical, |d| d.border_t_1())
        .border_color(pal.separator().hsla())
        .hover(move |s| s.bg(pal.hover_fill().hsla()))
        .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(pal.hover_fill().hsla()))
        .on_click(|_, _, _| crate::shell::keylayer::toggle_show_desktop())
}

/// One of the island's own controls that has a tooltip (`RightIsland::own_hover`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OwnTip {
    Status(Status),
    Clock,
    Bell,
    ShowDesktop,
}

impl OwnTip {
    /// The tip machine's key: apart from every tray icon's (theirs are hashes; the chevron's is `u64::MAX`).
    fn key(self) -> super::tray_source::IconKey {
        let n = match self {
            OwnTip::Status(s) => 4 + s as u64,
            OwnTip::Clock => 1,
            OwnTip::Bell => 2,
            OwnTip::ShowDesktop => 3,
        };
        u64::MAX - 0x100 - n
    }
}

/// The bell, wearing its badge while there are notifications: the count on an accent pill at the glyph's top-right corner, in the
/// colour that goes on the accent, as macOS' dock badge (issue 1953, where it was an 8-unit dot and easy to miss).
fn bell_button(pal: Palette, badge: Option<usize>, k: f32, on_click: impl Fn(&mut App) + 'static) -> impl IntoElement {
    let (hover, pressed) = (pal.hover_fill().hsla(), pal.press_plate().hsla());
    // the accent the app wears (Settings > Appearance moves it, and the Windows accent is the default) with the colour that goes on
    // it, as the dock's panels take their pair: `Look`'s two colours.
    let look = super::panel_parts::Look::of(pal);
    let label = match badge {
        Some(count) => format!("{} ({})", crate::t!("Bildirimler"), badge_text(count)),
        None => crate::t!("Bildirimler").to_string(),
    };
    rf_ui::a11y::button(div().id("dock-bell"), label)
        .relative()
        .size(px(plan::BUTTON * k))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(8. * k))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .active(move |s| s.bg(pressed))
        .child(Icon::new(L::Bell).size(px(STATUS_GLYPH * k)).text_color(pal.text().hsla()))
        .when_some(badge, |d, count| {
            d.child(
                div()
                    .absolute()
                    .top(px(BELL_BADGE_TOP * k))
                    .right(px(BELL_BADGE_RIGHT * k))
                    .h(px(BELL_BADGE_H * k))
                    .min_w(px(BELL_BADGE_H * k))
                    .px(px(BELL_BADGE_PAD * k))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(look.accent)
                    .text_color(look.on_accent)
                    .text_size(px(BELL_BADGE_TEXT * k))
                    .line_height(px(BELL_BADGE_TEXT * 1.2 * k))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(badge_text(count)),
            )
        })
        .on_click(move |_, _, cx| on_click(cx))
}

/// What the bell's badge says for `count` notifications: the number, and "99+" from [`BELL_BADGE_MAX`] on (as macOS caps a dock badge
/// it cannot fit).
fn badge_text(count: usize) -> String {
    if count > BELL_BADGE_MAX { format!("{BELL_BADGE_MAX}+") } else { count.to_string() }
}

impl RightIsland {
    /// The wheel was turned over the volume symbol: the system's volume goes 2 % up or down a notch, as over Windows' own symbol (issue
    /// 136). An upward turn lifts the mute so the level can grow (issue 3420). A downward turn leaves the mute as it is.
    fn volume_scrolled(&mut self, ev: &ScrollEvent, cx: &mut Context<Self>) {
        let notches = wheel_notches(&mut self.vol_rest, ev);
        if notches == 0 {
            return;
        }
        let step = wheel_step(cx.try_global::<crate::settings::Settings>(), true);
        if self.volume_on_bar(notches, step, cx) {
            cx.stop_propagation();
            return;
        }
        // (a dock at the screen's side has no room for the bar: the tip says the level, and HyperIsland would say it a second time)
        let tell = !(bar_wanted(cx) && super::host::vertical(cx));
        let Some((after, muted)) = turn_system_volume(notches, step, tell) else { return };
        cx.stop_propagation();
        // the tip above the symbol says the new level at once (the snapshot may not have it yet)
        self.tip_says(Status::Volume, volume_tip(Some((after, muted))), cx);
    }

    /// The tip of `which`, while it is up, says `text`.
    fn tip_says(&self, which: Status, text: String, cx: &mut Context<Self>) {
        if self.tip_on == Some(OwnTip::Status(which))
            && let Some(mut anchor) = self.own_anchor(OwnTip::Status(which), cx)
        {
            anchor.text = text;
            // After this update, not inside it (issue 193, the dock crashed on a wheel turn over the volume): showing the tip reads
            // this island (its glass), and the toolkit stops the process for a read of an island that is being updated.
            cx.defer(move |cx| {
                super::tray_tip::update(Some(anchor.clone()), cx);
                super::tray_tip::hover(Some(anchor), cx);
            });
        }
    }

    /// Whether the island can become the bar for `which` now: its symbol is on it, it lies along a level edge, and no panel has grown
    /// out of it.
    fn bar_fits(&self, which: Status, cx: &App) -> bool {
        !super::host::vertical(cx)
            && super::panel::open_on(self.mon, cx).is_none()
            && super::grow_host::island_fade(self.mon, Kind::Right, cx).is_none()
            && self.status_buttons(cx).contains(&which)
    }

    /// Turns the system's volume and shows the level on this island. False, with nothing turned, when the bar is off or has no room.
    /// Also for the wheel over an app's icon that turns the system's volume (`middle.rs`): the level is the system's, not the app's.
    pub(super) fn volume_on_bar(&mut self, notches: i32, step: u8, cx: &mut Context<Self>) -> bool {
        if !bar_wanted(cx) || !self.bar_fits(Status::Volume, cx) {
            return false;
        }
        let Some(before) = rf_win::sysstatus::audio::snapshot().filter(|s| s.available).map(|s| s.volume) else { return false };
        // (not told to HyperIsland: it opened beside the bar with the same number)
        let Some((after, muted)) = turn_system_volume(notches, step, false) else { return false };
        self.show_bar(Bar::Volume, &[before], &[after], muted, cx);
        true
    }

    /// The wheel was turned over the network symbol: with its switch on, every display that answers goes a step brighter or darker.
    /// The displays are asked when the first notch comes (DDC/CI takes its time, on a thread of its own); what is turned meanwhile
    /// counts from their answer on.
    fn brightness_scrolled(&mut self, ev: &ScrollEvent, cx: &mut Context<Self>) {
        if !cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_network_brightness) {
            return;
        }
        let notches = wheel_notches(&mut self.bright.rest, ev);
        if notches == 0 {
            return;
        }
        cx.stop_propagation();
        self.bright.waiting += notches;
        if self.bright.screens.is_none() {
            let external = cx.try_global::<crate::settings::Settings>().is_none_or(|s| s.dock_monitor_brightness);
            let (tx, mut rx) = futures::channel::mpsc::unbounded::<Vec<BrightnessSnapshot>>();
            self.bright.read = false;
            self.bright.screens = Some(rf_win::sysstatus::brightness::open_all(external, move |list| {
                let _ = tx.unbounded_send(list.to_vec());
            }));
            cx.spawn(async move |this, cx| {
                use futures::StreamExt as _;
                let Some(list) = rx.next().await else { return };
                let _ = this.update(cx, |me, cx| {
                    me.bright.levels = list.iter().enumerate().filter(|(_, s)| s.available).map(|(i, s)| (i, *s, s.fraction())).collect();
                    me.bright.read = true;
                    me.turn_brightness(cx);
                });
            })
            .detach();
        }
        self.turn_brightness(cx);
        // the displays are let go a while after the last turn: their own buttons may change them, and that cannot be heard
        self.bright.serial += 1;
        let serial = self.bright.serial;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SCREENS_FOR).await;
            let _ = this.update(cx, |me, _| {
                if me.bright.serial == serial {
                    me.bright = Bright { serial, ..Default::default() };
                }
            });
        })
        .detach();
    }

    /// The notches turned so far go to the displays, once they have answered.
    fn turn_brightness(&mut self, cx: &mut Context<Self>) {
        if !self.bright.read {
            return;
        }
        let notches = std::mem::take(&mut self.bright.waiting);
        let before: Vec<f32> = self.bright.levels.iter().map(|(_, _, l)| *l).collect();
        if notches == 0 || before.is_empty() {
            return;
        }
        let after = super::level_bar::step_all(&before, notches);
        for ((i, snap, level), now) in self.bright.levels.iter_mut().zip(&after) {
            *level = *now;
            if let Some(screens) = &self.bright.screens {
                screens.set(*i, snap.value_at(*now));
            }
        }
        super::hyperisland::sources::note_dock_brightness();
        if self.bar_fits(Status::Network, cx) {
            self.show_bar(Bar::Brightness, &before, &after, false, cx);
        } else {
            let levels: Vec<String> = after.iter().map(|l| format!("{} %", (l * 100.0).round() as u32)).collect();
            self.tip_says(Status::Network, format!("{}: {}", crate::t!("Parlaklık"), levels.join(" / ")), cx);
        }
    }

    /// The island becomes the bar (or stays it) with the levels gone from `before` to `after`, and is itself again a moment after the
    /// last turn.
    fn show_bar(&mut self, kind: Bar, before: &[f32], after: &[f32], muted: bool, cx: &mut Context<Self>) {
        let (now, animate) = (super::backdrop::now_ms(), crate::settings::animations());
        if !self.bar.as_ref().is_some_and(|b| b.kind == kind && !b.gone(now)) {
            self.bar = Some(LevelBar::new(kind, before));
        }
        let Some(bar) = self.bar.as_mut() else { return };
        // (a new bar's count starts again: the timer of the one before it must not close it)
        self.bar_serial += 1;
        bar.turned(after, muted, now, animate);
        bar.serial = self.bar_serial;
        let serial = self.bar_serial;
        // (the symbol the tip hangs over is on its way, and the bar says what the tip would)
        if self.tip_on.take().is_some() {
            cx.defer(|cx| super::tray_tip::hover(None, cx));
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(super::level_bar::STAY_MS)).await;
            let _ = this.update(cx, |me, cx| {
                if me.bar_serial == serial {
                    me.close_bar(cx);
                }
            });
        })
        .detach();
    }

    /// The wheel was turned over the clock, or anywhere on the island once the strip is on it: the next copied entry, or the one before.
    fn clock_scrolled(&mut self, ev: &ScrollEvent, cx: &mut Context<Self>) {
        if !cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_clock_clips) {
            return;
        }
        // (down the wheel is down the list)
        let down = -wheel_notches(&mut self.clips.rest, ev);
        if down == 0 {
            return;
        }
        cx.stop_propagation();
        if let Some(strip) = self.clips.strip.as_mut().filter(|s| s.phase() != Phase::Leaving) {
            strip.turn(down, super::backdrop::now_ms(), crate::settings::animations());
            cx.notify();
            return;
        }
        self.clips.waiting = (self.clips.waiting + down).max(0);
        if self.clips.waiting == 0 || self.clips.loading {
            return;
        }
        let Some(rows) = crate::clip_panel::snapshot(cx) else {
            self.clips.waiting = 0;
            return;
        };
        self.clips.loading = true;
        cx.spawn(async move |this, cx| {
            let mut rows = rows.await;
            // (the newest first, a pinned one at its own time: the panel lists those on top)
            rows.sort_by_key(|r| std::cmp::Reverse((r.at_ms, r.id)));
            let _ = this.update(cx, |me, cx| me.open_clips(rows, cx));
        })
        .detach();
    }

    fn open_clips(&mut self, rows: Vec<crate::clip_panel::Row>, cx: &mut Context<Self>) {
        self.clips.loading = false;
        let down = std::mem::take(&mut self.clips.waiting);
        let fits = !super::host::vertical(cx) && super::panel::open_on(self.mon, cx).is_none() && super::grow_host::island_fade(self.mon, Kind::Right, cx).is_none();
        if rows.is_empty() || down == 0 || !fits {
            return;
        }
        let mut strip = ClipStrip::new(rows);
        strip.turn(down, super::backdrop::now_ms(), crate::settings::animations());
        self.clips.strip = Some(strip);
        self.bar = None;
        // (the clock the tip hangs over is on its way out)
        if self.tip_on.take().is_some() {
            cx.defer(|cx| super::tray_tip::hover(None, cx));
        }
        cx.notify();
        // Looked at while it is there: an entry rested on long enough, a tick shown long enough, and the pointer, whose leaving the
        // toolkit does not tell when it never moved over the strip itself.
        self.clips.watch = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(50)).await;
                if !this.update(cx, |me, cx| me.watch_clips(cx)).unwrap_or(false) {
                    return;
                }
            }
        }));
        use futures::StreamExt as _;
        self.clips.pictures = crate::clip_panel::file_pictures(cx).map(|mut made| {
            cx.spawn(async move |this, cx| {
                while let Some((id, picture)) = made.next().await {
                    let shown = this.update(cx, |me, cx| {
                        let Some(strip) = me.clips.strip.as_mut() else { return false };
                        if let Some(row) = strip.rows.iter_mut().find(|r| r.id == id) {
                            row.thumb = Some(picture);
                            cx.notify();
                        }
                        true
                    });
                    if !shown.unwrap_or(false) {
                        return;
                    }
                }
            })
        });
    }

    /// One look at the strip; false when it is over.
    fn watch_clips(&mut self, cx: &mut Context<Self>) -> bool {
        let (now, animate) = (super::backdrop::now_ms(), crate::settings::animations());
        let away = rf_win::dock::hit::pointer_over_window(self.glass.borrow().hwnd()) == Some(false);
        let Some(strip) = self.clips.strip.as_mut() else { return false };
        match strip.phase() {
            Phase::Leaving => {
                // (an island that is not drawn would keep it)
                if strip.gone(now) {
                    self.clips.strip = None;
                    self.clips.pictures = None;
                    cx.notify();
                    return false;
                }
            }
            Phase::Copying => {}
            Phase::Looking if away => {
                strip.leave(now, animate);
                cx.notify();
            }
            Phase::Copied if strip.told(now) => {
                strip.leave(now, animate);
                cx.notify();
            }
            Phase::Looking if strip.due(now) => self.copy_clip(cx),
            Phase::Looking | Phase::Copied => {}
        }
        true
    }

    /// The entry the strip stands on goes to the clipboard.
    fn copy_clip(&mut self, cx: &mut Context<Self>) {
        let Some(strip) = self.clips.strip.as_mut().filter(|s| s.phase() == Phase::Looking) else { return };
        let Some(id) = strip.current().map(|r| r.id) else { return };
        strip.copying(super::backdrop::now_ms());
        let copy = crate::clip_panel::copy_entry(id, cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let done = match copy {
                Some(copy) => copy.await,
                None => false,
            };
            let _ = this.update(cx, |me, cx| {
                // (the same entry: one turned to meanwhile is not the copied one)
                if let Some(strip) = me.clips.strip.as_mut().filter(|s| s.current().is_some_and(|r| r.id == id)) {
                    strip.copied(done, super::backdrop::now_ms(), crate::settings::animations());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The entries of the strip and the outline that fills, over the island's row. The wheel and a click anywhere on it are the strip's.
    fn clips_element(&self, strip: &ClipStrip<crate::clip_panel::Row>, pages: &[clip_strip::Page], now: u64, pal: Palette, k: f32, cx: &mut Context<Self>) -> gpui::AnyElement {
        let height = super::host::side_height_on(self.mon, cx);
        let accent: Hsla = gpui::rgb(cx.try_global::<super::look::Env>().map_or(0x0078D4, |e| e.accent)).into();
        let copied = strip.phase() == Phase::Copied;
        let mut el = div().id("dock-clip-strip").absolute().inset_0().overflow_hidden();
        for p in pages {
            let Some(row) = p.page.checked_sub(1).and_then(|i| strip.rows.get(i)) else { continue };
            let (icon, title) = crate::clip_panel::label(&row.shown);
            let under = if copied { crate::t!("Kopyalandı").to_string() } else { copied_ago(row.at_ms) };
            let picture = match row.thumb.clone() {
                _ if copied => Icon::new(L::Check).size(px(18. * k)).text_color(accent).into_any_element(),
                Some(t) => img(t).max_w(px(44. * k)).max_h(px((height - 14.) * k)).object_fit(ObjectFit::Contain).rounded(px(4. * k)).into_any_element(),
                None => Icon::new(icon).size(px(STATUS_GLYPH * k)).text_color(pal.text().hsla()).into_any_element(),
            };
            el = el.child(
                h_flex()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(p.below * height * k))
                    .h(px(height * k))
                    .pl(px(12. * k))
                    .pr(px(16. * k))
                    .gap(px(10. * k))
                    .items_center()
                    .opacity(p.alpha)
                    .child(h_flex().flex_none().min_w(px(24. * k)).justify_center().child(picture))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().text_size(px(plan::CLOCK_TIME_SIZE * k)).line_height(px(plan::CLOCK_TIME_LINE * k)).child(title))
                            .child(div().truncate().text_size(px(plan::CLOCK_DATE_SIZE * k)).line_height(px(plan::CLOCK_DATE_LINE * k)).text_color(pal.text_secondary().hsla()).child(under)),
                    ),
            );
        }
        let (filled, alpha) = strip.outline(now);
        if filled > 0.0 && alpha > 0.0 {
            let (line, radius) = (clip_strip::LINE * k, rf_win::dock::layout::radius() * k);
            el = el.child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        // (inside the glass by half its width, so the island's edge cuts nothing off)
                        let half = line / 2.0;
                        let (w, h) = (f32::from(bounds.size.width) - line, f32::from(bounds.size.height) - line);
                        let (x0, y0) = (f32::from(bounds.origin.x) + half, f32::from(bounds.origin.y) + half);
                        for side in clip_strip::outline(w, h, radius - half, filled) {
                            if side.len() < 2 {
                                continue;
                            }
                            let points: Vec<Point<Pixels>> = side.iter().map(|(x, y)| point(px(x0 + x), px(y0 + y))).collect();
                            let mut path = PathBuilder::stroke(px(line));
                            path.add_polygon(&points, false);
                            if let Ok(path) = path.build() {
                                window.paint_path(path, accent.opacity(alpha));
                            }
                        }
                    },
                )
                .absolute()
                .inset_0(),
            );
        }
        // (on its way back it takes nothing: the clock and the symbols are themselves again)
        el.when(strip.phase() != Phase::Leaving, |d| {
            d.occlude()
                .on_scroll(cx.listener(|me, ev: &ScrollEvent, _, cx| me.clock_scrolled(ev, cx)))
                .on_mouse_down(MouseButton::Left, cx.listener(|me, _, _, cx| {
                    cx.stop_propagation();
                    me.copy_clip(cx)
                }))
        })
        .into_any_element()
    }

    fn close_bar(&mut self, cx: &mut Context<Self>) {
        if let Some(bar) = self.bar.as_mut().filter(|b| b.is_open()) {
            bar.close(super::backdrop::now_ms(), crate::settings::animations());
            cx.notify();
        }
    }

    /// Where the symbol of `which` stands on the island (dock units from its left edge), as `status_geo` places the buttons.
    fn symbol_place(&self, which: Status, cx: &App) -> f32 {
        let widths = self.status_widths(cx);
        let i = self.status_buttons(cx).iter().position(|s| *s == which).unwrap_or(0);
        plan::SIDE_PAD + self.tray_extra + widths[..i].iter().map(|w| w + plan::RIGHT_GAP).sum::<f32>()
    }

    /// The bar over the island's row, and the wheel over it: wherever the pointer is on the island, it goes on turning what it began
    /// with. A click anywhere brings the island back at once, so nobody presses a symbol that cannot be seen.
    fn bar_element(&self, bar: &LevelBar, look: &super::level_bar::Look, icons: (L, L), pal: Palette, k: f32, cx: &mut Context<Self>) -> gpui::AnyElement {
        use super::level_bar::{SYMBOL_LEFT, TRACK_LEFT, TRACK_RIGHT, rows};
        let (network, volume) = icons;
        let kind = bar.kind;
        let height = super::host::side_height_on(self.mon, cx);
        let (ink, track) = (pal.text().hsla(), pal.text().hsla().opacity(0.24));
        let own = self.symbol_place(if kind == Bar::Volume { Status::Volume } else { Status::Network }, cx);
        let symbol = |icon: L, alpha: f32, turn: f32| {
            div().absolute().inset_0().flex().items_center().justify_center().opacity(alpha).child(Icon::new(icon).rotate(radians(turn)).size(px(STATUS_GLYPH * k)).text_color(ink))
        };
        let swap = look.slide.clamp(0.0, 1.0);
        let icon = div()
            .absolute()
            .left(px(look.symbol_x(own) * k))
            .top(px((height - plan::BUTTON) / 2.0 * k))
            .size(px(plan::BUTTON * k))
            .map(|d| match kind {
                Bar::Volume => d.child(symbol(volume, 1.0, 0.0)),
                // the network's symbol turns into the sun on the way
                Bar::Brightness => d.child(symbol(network, 1.0 - (swap * 2.0).min(1.0), 0.0)).child(symbol(L::Sun, (swap * 2.0 - 0.5).clamp(0.0, 1.0), (swap - 1.0) * std::f32::consts::FRAC_PI_2)),
            });
        let (n, row_h) = rows(look.levels.len(), height);
        let (thick, text) = if n == 1 { (6.0, 13.0) } else { (5.0f32.min(row_h * 0.4), 12.0f32.min(row_h * 0.7)) };
        let top = (height - row_h * n as f32) / 2.0;
        // (the bar comes out of the symbol: its left end follows it)
        let left = TRACK_LEFT + (look.symbol_x(own) - SYMBOL_LEFT).max(0.0);
        let mut el = div().id("dock-level-bar").absolute().inset_0().overflow_hidden().child(icon);
        for (i, (fill, level)) in look.levels.iter().take(n).enumerate() {
            let y = top + row_h * i as f32;
            el = el
                .child(
                    div()
                        .absolute()
                        .left(px(left * k))
                        .right(px(TRACK_RIGHT * k))
                        .top(px((y + (row_h - thick) / 2.0) * k))
                        .h(px(thick * k))
                        .rounded_full()
                        .bg(track)
                        .opacity(look.bar)
                        // (muted: the level it has is still told, faintly)
                        .child(div().h_full().w(relative(*fill)).rounded_full().bg(if bar.muted { ink.opacity(0.45) } else { ink })),
                )
                .child(
                    div()
                        .absolute()
                        .right(px(14.0 * k))
                        .top(px(y * k))
                        .h(px(row_h * k))
                        .line_height(px(row_h * k))
                        .text_size(px(text * k))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .font_features(clock_features())
                        .whitespace_nowrap()
                        .opacity(look.bar)
                        .child(format!("{}%", (level * 100.0).round() as u32)),
                );
        }
        // (on its way back it takes nothing: the symbols are themselves again)
        el.when(bar.is_open(), |d| {
            d.occlude()
                .on_scroll(cx.listener(move |me, ev: &ScrollEvent, _, cx| match kind {
                    Bar::Volume => me.volume_scrolled(ev, cx),
                    Bar::Brightness => me.brightness_scrolled(ev, cx),
                }))
                .on_mouse_down(MouseButton::Left, cx.listener(|me, _, _, cx| {
                    cx.stop_propagation();
                    me.close_bar(cx)
                }))
        })
        .into_any_element()
    }
}

/// The clipboard history on the island (`clip_strip.rs`).
#[derive(Default)]
struct Clips {
    strip: Option<ClipStrip<crate::clip_panel::Row>>,
    /// The history is being read, and the notches turned meanwhile.
    loading: bool,
    waiting: i32,
    /// A part of a notch not used yet.
    rest: f32,
    watch: Option<Task<()>>,
    pictures: Option<Task<()>>,
}

/// "5 min ago" for an entry copied at `at_ms`, in the file list's words.
fn copied_ago(at_ms: u64) -> String {
    use rf_core::format::{Relative, ago};
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    let minutes = (now.saturating_sub(at_ms) / 60_000) as i64;
    match minutes {
        0 => ago(Relative::Now, 0),
        1..60 => ago(Relative::Minute, minutes),
        60..1440 => ago(Relative::Hour, minutes / 60),
        _ => ago(Relative::Day, minutes / 1440),
    }
}

/// The displays the wheel over the network symbol turns, while it is used (`brightness_scrolled`).
#[derive(Default)]
struct Bright {
    screens: Option<rf_win::sysstatus::brightness::Screens>,
    /// They have answered.
    read: bool,
    /// Those that can be turned: the place in the list, the reading and the level now.
    levels: Vec<(usize, BrightnessSnapshot, f32)>,
    /// A part of a notch not used yet, and the notches turned before the displays answered.
    rest: f32,
    waiting: i32,
    serial: u64,
}

/// How long the displays are kept after the last turn.
const SCREENS_FOR: Duration = Duration::from_secs(20);

/// The switch "the right island becomes a bar while the volume is turned" (on by default).
fn bar_wanted(cx: &App) -> bool {
    cx.try_global::<crate::settings::Settings>().is_none_or(|s| s.dock_volume_bar)
}

/// The whole notches of this turn of the wheel; what is left of one is kept in `rest`.
fn wheel_notches(rest: &mut f32, ev: &ScrollEvent) -> i32 {
    let lines = match ev.delta {
        ScrollDelta::Lines(p) => if p.y != 0.0 { p.y } else { p.x },
        ScrollDelta::Pixels(p) => f32::from(p.y) / 16.0,
        // (a wheel set to one screen at a time: a page is one notch)
    };
    rf_win::appvolume::take_notches(rest, rf_win::appvolume::notches_of_lines(lines, rf_win::appvolume::wheel_lines()))
}

/// Turns the system's volume by `notches` of the wheel: `step` % a notch (2 unless the user picked another) from the level Windows reports, and an upward turn lifts the mute
/// so the level can grow (issue 3420). The new level and whether it is muted come back for the tip or the icon to show at once (the
/// snapshot may not have it yet); `None` when there is no sound device to turn. The volume symbol of the right island and, with
/// `dock_scroll_volume_overall`, the wheel over a dock icon both turn the system by this one rule (issue 3604).
pub(super) fn turn_system_volume(notches: i32, step: u8, tell: bool) -> Option<(f32, bool)> {
    let now = rf_win::sysstatus::audio::snapshot().filter(|s| s.available)?;
    let after = rf_win::sysstatus::audio::step_towards(now.volume, volume_after_notches(now.volume, notches, step), now.steps);
    let unmute = wheel_unmutes(now.muted, notches, after);
    // (the user's own change: HyperIsland shows it, as it does for the volume keys, unless the dock itself does: `tell`)
    if tell {
        super::hyperisland::sources::note_user_change();
    }
    rf_win::sysstatus::audio::set_volume(after);
    if unmute {
        rf_win::sysstatus::audio::set_muted(false);
    }
    Some((after, now.muted && !unmute))
}

/// The volume symbol's tip: its name and the level ("Ses: 42 %"), or that it is muted.
fn volume_tip(level: Option<(f32, bool)>) -> String {
    let name = super::status_card::name(Status::Volume);
    match level {
        Some((_, true)) => format!("{name}: {}", crate::t!("Sessiz")),
        Some((v, false)) => format!("{name}: {} %", (v * 100.0).round() as u32),
        None => name.to_string(),
    }
}

/// The network symbol's tip: the connection and its state ("Ethernet: Bağlı"), and the speed under it with `dock_network_speed`. Only
/// the symbol's name before the first reading, and when Windows does not tell.
fn network_tip(network: Option<NetworkSnapshot>, speed: Option<&net_speed::Texts>) -> String {
    let connection = match network.filter(|n| n.available) {
        Some(n) => {
            let text = super::cc_model::network_text(&n, super::cc_model::Words::current());
            format!("{}: {}", text.title, text.subtitle)
        }
        None => super::status_card::name(Status::Network).to_string(),
    };
    match speed {
        Some(s) => format!("{connection}\n{}", s.tip()),
        None => connection,
    }
}

/// Whether a wheel turn over the volume symbol lifts the mute: only upward to a level above nothing (issue 3420).
fn wheel_unmutes(muted: bool, notches: i32, after: f32) -> bool {
    muted && notches > 0 && after > 0.0
}

/// What a notch of the wheel turns a volume on the dock by, in hundredths: `dock_scroll_volume_step`, or while that is 0 (the
/// default) each volume's own step: 2 for the system's, as over Windows' own symbol, and [`rf_win::appvolume::STEP`] for an app's.
pub(super) fn wheel_step(settings: Option<&crate::settings::Settings>, system: bool) -> u8 {
    match settings.map_or(0, |s| s.dock_scroll_volume_step) {
        0 if system => 2,
        0 => rf_win::appvolume::STEP as u8,
        step => step.min(100),
    }
}

/// The volume after `notches` wheel notches from `volume` (0.0 to 1.0): `step` % a notch (2 by default, as Windows' own symbol does).
fn volume_after_notches(volume: f32, notches: i32, step: u8) -> f32 {
    // shortcut: a step that doesn't divide 100 (only written by hand) leaves an uneven last step at the top; fine while the
    // dropdown offers divisors of 100 only
    let steps = 100.0 / f32::from(step.max(1));
    ((volume * steps).round() + notches as f32).clamp(0.0, steps) / steps
}

/// What a click on the network or the volume symbol does (the symbols are the primary monitor's).
fn open_controls(cx: &mut App) {
    if own_control_centre(cx) {
        super::panel::toggle_control_centre_on(MonId::HOME, cx);
    } else {
        rf_win::dock::triggers::quick_settings();
    }
}

/// Whether a click on the volume symbol opens our control centre with its mixer open (the setting "Ses simgesi uygulama seslerini
/// açsın"; off by default).
fn volume_opens_mixer(cx: &App) -> bool {
    cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_volume_mixer)
}

/// What a click on the volume symbol does: as the network symbol's, or, with the setting above, the control centre with its mixer
/// open: a user who had EarTrumpet for that wanted it in the one button he already clicks. The wheel over the symbol is the
/// system's volume either way (`RightIsland::volume_scrolled`).
fn open_volume(cx: &mut App) {
    if own_control_centre(cx) && volume_opens_mixer(cx) {
        super::panel::toggle_mixer_on(MonId::HOME, cx);
    } else {
        open_controls(cx);
    }
}

/// Whether a right click on the volume symbol opens its menu: only with the switch "Ses simgesine sağ tık menüyü açsın" on
/// (off by default, so the released right click, the output devices at once, stays).
fn volume_right_click_opens_menu(cx: &App) -> bool {
    volume_right_click_menu(cx.try_global::<crate::settings::Settings>().map(|s| s.dock_volume_right_click_menu))
}

/// The decision itself, apart from where the setting is read: no setting read yet is off, as the default is.
fn volume_right_click_menu(setting: Option<bool>) -> bool {
    setting.unwrap_or(false)
}

/// A right click on the volume symbol with the menu switch off: the output devices, to choose the one Windows plays to (issue 22).
/// Our control centre opens with its list of them open; with Windows' own quick settings in use, it is Windows' sound page.
fn open_output_devices(cx: &mut App) {
    if own_control_centre(cx) {
        super::panel::show_output_devices_on(MonId::HOME, cx);
    } else {
        super::panel_parts::open_uri("ms-settings:sound");
    }
}

impl Render for RightIsland {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // (an island places its clicks, its magnification and its region from its left edge: it is not mirrored for a right-to-left
        // language, as a dock reads the same both ways; `i18n::set`)
        window.keep_left_to_right(true);
        // (a file drag that ended or left the island's window tells the strip nothing)
        if self.desktop_hold.is_some() && !cx.has_active_drag() {
            self.desktop_hold = None;
        }
        let (pal, fallback) = super::host::frame_palette(&self.glass, window);
        // While a panel's glass has grown out of this island (grow_host.rs) the island's own glass is put away and the whole row stays on
        // the panel's glass: the island paints no fill of its own over it (nothing of the row fades, so no frames are asked for).
        let grown = super::grow_host::island_fade(self.mon, Kind::Right, cx);
        let fallback = fallback && grown.is_none();
        // (the row stands on the panel's glass then, and takes the panel's tone; issue 4160)
        let pal = if grown.is_some() { super::panel::palette(cx) } else { pal };
        let (hover, pressed) = (pal.hover_fill().hsla(), pal.press_plate().hsla());
        // every length below is a dock unit (the default size's logical px) times the side islands' size factor
        let k = super::host::side_size_on(self.mon, cx);
        self.sync_clock_measure(window, cx);
        // what the layout says this island holds at this monitor's width: the width is reported again from a task, never from inside this render
        // (also when a setting changed what it holds: the "Show desktop" strip)
        if self.sync_content(cx) || (self.wanted_width(cx) - self.reported).abs() > 0.5 {
            cx.spawn(async move |this, cx| {
                let _ = this.update(cx, |me, cx| {
                    let w = me.wanted_width(cx);
                    if (w - me.reported).abs() > 0.5 {
                        me.reported = w;
                        super::host::set_width(me.mon, Kind::Right, w, cx);
                    }
                });
            })
            .detach();
        }
        let (mon, home) = (self.mon, self.mon.is_home());
        let vertical = super::host::vertical(cx);

        // the bell's badge: the count of notifications, while there are any (issue 1953)
        let badge = super::notif_state::badge(cx);
        let (network_icon, volume_icon) = (super::sysstate::network_icon(cx), super::sysstate::volume_icon(cx));

        // the island's own buttons, in the user's order (none on a secondary monitor's island, and none when the user hid them all)
        let buttons = self.status_buttons(cx);
        // the button of the open panel keeps the plate it has under the pointer, as the logo does while Start is open
        let open = super::panel::open_on(mon, cx);
        let controls_open = open == Some(super::panel::CONTROL_CENTRE_ID);
        if self.controls_open && !controls_open {
            self.controls_from = None;
        }
        self.controls_open = controls_open;
        let lit = lit_status(open, self.controls_from, &buttons);
        // (issue 1932: on the right edge the island is a narrow column, so the clock breaks at its separators into as many centred
        // lines as the column holds — `plan::vertical_lines` — shrunk only when one piece alone is wider than the column; the
        // block takes their height, `vertical_clock_h`)
        let (clock_h, clock_lines): (f32, Vec<gpui::AnyElement>) = if vertical {
            let room = self.clock_room(cx);
            let scale = plan::vertical_scale(&self.lines, room);
            let lines = plan::vertical_lines(&self.lines, room)
                .into_iter()
                .map(|l| {
                    let (size, line, color) = if l.time {
                        (plan::CLOCK_TIME_SIZE * scale, plan::CLOCK_TIME_LINE * scale, pal.text().hsla())
                    } else {
                        (plan::CLOCK_DATE_SIZE * scale, plan::CLOCK_DATE_LINE * scale, pal.text_secondary().hsla())
                    };
                    div().text_size(px(size * k)).line_height(px(line * k)).text_color(color).text_center().child(l.text).into_any_element()
                })
                .collect();
            (self.vertical_clock_h(cx), lines)
        } else {
            (plan::CLOCK_H, vec![])
        };
        // (its plate, the look of the button under the pointer, has the same room on both sides of the text. The block may be wider, for
        // the room kept so that 9:59 -> 10:00 does not move the island: that rest is left empty before the plate, not inside it)
        let clock_w = self.clock_measure.as_ref().map_or_else(|| self.clock_width(), |(_, _, _, w)| *w);
        let clock_rest = self.clock_width() - clock_w;
        let clock_label = if self.lines.date.is_empty() { self.lines.time.clone() } else { format!("{} {}", self.lines.time, self.lines.date) };
        let clock = rf_ui::a11y::toggle_button(v_flex().id("dock-clock"), clock_label, open == Some(super::panel::CALENDAR))
            // (the gap after the separator that follows the buttons; without buttons there is no separator)
            .when(!vertical, |d| d.ml(px((clock_rest + if buttons.is_empty() { 0.0 } else { plan::RIGHT_SEP_GAP }) * k)).w(px(clock_w * k)))
            .when(vertical, |d| d.mt(px(if buttons.is_empty() { 0.0 } else { plan::RIGHT_SEP_GAP } * k)).w_full())
            .h(px(clock_h * k))
            .px(px(if vertical { plan::CLOCK_PAD / 2.0 } else { plan::CLOCK_PAD } * k))
            .when(!vertical, |d| d.items_end()).when(vertical, |d| d.items_center())
            .justify_center()
            .rounded(px(8. * k))
            .cursor_pointer()
            .when(open == Some(super::panel::CALENDAR), |d| d.bg(hover))
            .hover(move |s| s.bg(hover))
            .active(move |s| s.bg(pressed))
            .font_features(clock_features())
            .children(clock_lines)
            .when(!vertical, |d| {
                d.child(div().whitespace_nowrap().text_size(px(plan::CLOCK_TIME_SIZE * k)).line_height(px(plan::CLOCK_TIME_LINE * k)).child(self.lines.time.clone()))
                    .when(!self.lines.date.is_empty(), |d| {
                        d.child(div().whitespace_nowrap().text_size(px(plan::CLOCK_DATE_SIZE * k)).line_height(px(plan::CLOCK_DATE_LINE * k)).text_color(pal.text_secondary().hsla()).child(self.lines.date.clone()))
                    })
            })
            .on_hover(cx.listener(|me, on: &bool, _, cx| me.own_hover(OwnTip::Clock, *on, cx)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| super::tray_tip::press(cx))
            .on_click(move |_, _, cx| open_calendar(mon, cx))
            // the wheel over it, with its switch on: the clipboard history
            .on_scroll(cx.listener(|me, ev: &ScrollEvent, _, cx| me.clock_scrolled(ev, cx)));

        // the island as one bar (`level_bar.rs`): its look now, and another frame while it moves. A panel that grows out of the
        // island, or a dock that went to a side edge, ends it at once
        let bar_now = super::backdrop::now_ms();
        if self.bar.as_ref().is_some_and(|b| b.gone(bar_now) || vertical || grown.is_some()) {
            self.bar = None;
        }
        let bar = self.bar.clone().map(|b| (b.look(bar_now), b));
        if bar.as_ref().is_some_and(|(_, b)| b.moving(bar_now)) {
            window.request_animation_frame();
        }
        let flying = bar.as_ref().map(|(_, b)| if b.kind == Bar::Volume { Status::Volume } else { Status::Network });
        let row_alpha = bar.as_ref().map_or(1.0, |(l, _)| l.row);
        let bar_el = bar.map(|(l, b)| self.bar_element(&b, &l, (network_icon, volume_icon), pal, k, cx));

        // the clipboard history in the row's place (`clip_strip.rs`), ended by the same things
        if self.clips.strip.as_ref().is_some_and(|s| s.gone(bar_now) || vertical || grown.is_some()) {
            self.clips.strip = None;
        }
        // (taken for the drawing and put back: every entry would be copied for every frame otherwise)
        let clips = self.clips.strip.take().map(|s| (s.pages(bar_now), s));
        if clips.as_ref().is_some_and(|(_, s)| s.moving(bar_now)) {
            window.request_animation_frame();
        }
        // (how far the row is up its strip, in island heights, and how opaque it still is)
        let row_at = clips.as_ref().map(|(pages, _)| pages.iter().find(|p| p.page == 0).map_or((-1.0, 0.0), |p| (p.below, p.alpha)));
        let row_alpha = row_alpha * row_at.map_or(1.0, |(_, a)| a);
        let row_top = row_at.map(|(below, _)| below * super::host::side_height_on(self.mon, cx) * k);
        let clips_el = clips.map(|(pages, s)| {
            let el = self.clips_element(&s, &pages, bar_now, pal, k, cx);
            self.clips.strip = Some(s);
            el
        });

        // The island's own buttons with a gap between two of them. One that is being dragged is faint, and a thin mark in the accent
        // colour stands where it would land (as in the tray strip beside them).
        let dragged = self.status_press.as_ref().filter(|p| p.press.dragging).map(|p| (p.which, p.target));
        let status_row = (!buttons.is_empty()).then(|| {
            let mut row = h_flex().relative().flex_shrink_0().items_center().when(vertical, |d| d.flex_col());
            for (i, which) in buttons.iter().copied().enumerate() {
                let button = match which {
                    Status::Eject => icon_button("dock-eject", L::Eject, pal, k).into_any_element(),
                    Status::Security => icon_button("dock-security", L::ShieldCheck, pal, k).into_any_element(),
                    // (as Windows' taskbar: the IME in use by its icon while the window in front types through one, else the language)
                    Status::Language if self.lang.ime_layout => ime_button(self.lang_icon(), pal, k),
                    Status::Language => lang_button("dock-language", &self.lang.code, pal, k),
                    // (nothing to type in: a cross drawn as the other symbols are, as Windows' taskbar draws its own, not the letter)
                    Status::ImeMode if self.ime_off() => icon_button("dock-ime-mode", L::X, pal, k).into_any_element(),
                    Status::ImeMode => lang_button("dock-ime-mode", &self.lang.ime, pal, k),
                    Status::Network => network_button(network_icon, self.speed.as_ref().filter(|_| !vertical), pal, k),
                    Status::Volume => icon_button("dock-volume", volume_icon, pal, k).into_any_element(),
                    Status::Battery => battery_button(cx, pal, k),
                };
                let status_label = match which {
                    Status::ImeMode if self.ime_off() => crate::t!("IME devre dışı").to_string(),
                    Status::ImeMode => self.lang.mode.map_or_else(|| self.lang.ime.clone(), |m| super::island_menu::mode_name(m).to_string()),
                    Status::Language if self.lang.ime_layout => self.lang.tool.as_ref().map_or_else(|| super::status_card::name(which).to_string(), |t| t.name.clone()),
                    _ => super::status_card::name(which).to_string(),
                };
                row = row.child(
                    rf_ui::a11y::toggle_button(div().id(("dock-status", i)), status_label, lit == Some(which))
                        .when(!vertical, |d| d.ml(px(if i == 0 { 0.0 } else { plan::RIGHT_GAP } * k))).when(vertical, |d| d.mt(px(if i == 0 { 0.0 } else { plan::RIGHT_GAP } * k)))
                        .when(dragged.is_some_and(|(w, _)| w == which), |d| d.opacity(0.35))
                        .when(lit == Some(which), |d| d.rounded(px(8. * k)).bg(hover))
                        .on_hover(cx.listener(move |me, on: &bool, _, cx| me.own_hover(OwnTip::Status(which), *on, cx)))
                        .on_mouse_down(MouseButton::Left, cx.listener(move |me, e: &MouseDownEvent, _, cx| {
                            super::tray_tip::press(cx);
                            me.status_down(which, e.click_count, cx)
                        }))
                        // a right click on the volume symbol with its menu switch off: the output devices, to choose from
                        // (Shift+Right-click opens the dock menu instead; switch on, the island menu handles it)
                        .when(which == Status::Volume, |d| {
                            d.on_mouse_up(MouseButton::Right, cx.listener(|me, ev: &MouseUpEvent, _, cx| {
                                if !ev.modifiers.shift && !volume_right_click_opens_menu(cx) {
                                    me.controls_from = Some(Status::Volume);
                                    open_output_devices(cx);
                                }
                            }))
                        })
                        // the wheel over it: the system's volume, as over Windows' own symbol (issue 136)
                        .when(which == Status::Volume, |d| d.on_scroll(cx.listener(|me, ev: &ScrollEvent, _, cx| me.volume_scrolled(ev, cx))))
                        // and over the network symbol, with its switch on, the brightness of every display
                        .when(which == Status::Network, |d| d.on_scroll(cx.listener(|me, ev: &ScrollEvent, _, cx| me.brightness_scrolled(ev, cx))))
                        // (the bar draws the symbol it slides away with)
                        .when(flying == Some(which), |d| d.opacity(0.0))
                        .child(button),
                );
            }
            if let Some((which, Some(insert))) = dragged
                && let Some(at) = buttons.iter().position(|b| *b == which)
                && status_order::drop_moves(at, insert)
            {
                let x = self.status_widths(cx).iter().take(insert).map(|w| w + plan::RIGHT_GAP).sum::<f32>() - plan::RIGHT_GAP / 2.0;
                let accent: Hsla = gpui::rgb(cx.try_global::<super::look::Env>().map_or(0x0078D4, |e| e.accent)).into();
                row = row.child(div().absolute().when(!vertical, |d| d.left(px(x * k - 1.0)).top(px(4. * k)).w(px(2.)).h(px((plan::BUTTON - 8.) * k))).when(vertical, |d| d.top(px(x * k - 1.0)).left(px(4. * k)).h(px(2.)).w(px((plan::BUTTON - 8.) * k))).rounded_full().bg(accent));
            }
            row
        });

        // the other programs' tray icons, with a thin separator after them (nothing at all without a tray source); the primary monitor's
        let tray = if home { super::tray_strip::strip_element(pal, self.tray_turn(window, cx), cx) } else { None };

        // (keys are listened to, and focus tracked, only while a strip is drawn)
        let focus = tray.is_some().then(|| self.focus.get_or_insert_with(|| cx.focus_handle()).clone());
        // the New Year's snow on the island's glass (seasonal.rs; the box is exactly the glass), none while the merged bar has it
        let snow = (grown.is_none() && crate::seasonal::on_dock(cx) && !self.glass.borrow().merged() && !super::snow_strip::covers(self.mon, cx))
            .then(|| crate::seasonal::snow_cap(None, rf_win::dock::layout::radius() * k, pal.mix < 0.5));
        let unified_solid = super::host::unified_solid(cx);
        let box_el = if unified_solid {
            let r = px(rf_win::dock::layout::radius() * k);
            div()
                .size_full()
                .text_size(px(13. * k))
                .text_color(pal.text().hsla())
                .when(fallback, |d| {
                    d.bg(pal.fallback_fill().hsla())
                        .when(!vertical, |d| d.rounded_r(r))
                        .when(vertical, |d| d.rounded_b(r))
                })
        } else {
            super::host::island_box(pal, fallback, k, super::host::bar_line_side(cx))
        };
        box_el
            .when(clips_el.is_some(), |d| d.overflow_hidden())
            .children(snow)
            .child(super::drop_hint::end_lost_drag())
            // a right click: the island's menu for what is under the pointer (`island_menu`; Shift+Right-click always opens the full
            // glass menu; the controls are told from the glass by their boxes, `empty.rs::right_controls`, which mirror the row below
            // in its order and distances: tray strip, the island's own buttons, separator, clock, bell; change one, change both)
            .on_mouse_up(MouseButton::Right, cx.listener(|me, ev: &MouseUpEvent, _, cx| me.right_click(ev.position, ev.modifiers.shift, cx)))
            // a double click there: the desktop (`left_down`)
            .on_mouse_down(MouseButton::Left, cx.listener(|me, ev: &MouseDownEvent, _, cx| me.left_down(ev.position, ev.click_count, cx)))
            .when_some(focus, |d, focus| {
                d.track_focus(&focus).on_key_down(cx.listener(|_, ev: &KeyDownEvent, _, cx| {
                    if super::tray_strip::key_down(ev, cx) {
                        cx.stop_propagation();
                    }
                }))
            })
            .child(
            h_flex()
                .size_full()
                .when(row_alpha < 1.0, |d| d.opacity(row_alpha))
                .when_some(row_top, |d, top| d.relative().top(px(top)))
                .when(!vertical, |d| d.px(px(plan::SIDE_PAD * k))).when(vertical, |d| d.flex_col().py(px(plan::SIDE_PAD * k)))
                .items_center()
                .children(tray)
                // the island's own buttons (`status_row` above), then the separator
                .children(status_row)
                .when(!buttons.is_empty(), |d| {
                    d.child(div().when(!vertical, |d| d.ml(px(plan::RIGHT_SEP_GAP * k)).w(px(rf_win::dock::layout::SEPARATOR_WIDTH * k)).h(px(plan::RIGHT_SEP_HEIGHT * k))).when(vertical, |d| d.mt(px(plan::RIGHT_SEP_GAP * k)).h(px(rf_win::dock::layout::SEPARATOR_WIDTH * k)).w(px(plan::RIGHT_SEP_HEIGHT * k))).bg(pal.separator().hsla()))
                })
                .child(clock)
                .when(self.show_bell(cx), |d| {
                    d.child(
                        div()
                            .id("dock-bell-tip")
                            .when(open == Some(super::panel::NOTIFICATIONS), |d| d.rounded(px(8. * k)).bg(hover))
                            .when(!vertical, |d| d.ml(px(plan::RIGHT_GAP * k))).when(vertical, |d| d.mt(px(plan::RIGHT_GAP * k)))
                            .on_hover(cx.listener(|me, on: &bool, _, cx| me.own_hover(OwnTip::Bell, *on, cx)))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| super::tray_tip::press(cx))
                            .child(bell_button(pal, badge, k, move |cx| open_notifications(mon, cx))),
                    )
                })
                .when(home && show_desktop_on(cx), |d| {
                    d.child(
                        div()
                            .id("dock-show-desktop-tip")
                            .on_hover(cx.listener(|me, on: &bool, _, cx| me.own_hover(OwnTip::ShowDesktop, *on, cx)))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                super::tray_tip::press(cx);
                                cx.stop_propagation();
                            })
                            // (on the strip, not on this box: the strip reaches past it to the island's end, where the pointer goes)
                            .child(show_desktop_strip(pal, k, vertical).on_drag_move::<ExternalPaths>(cx.listener(|me, ev: &DragMoveEvent<ExternalPaths>, _, cx| {
                                me.drag_over_strip(ev.bounds.contains(&ev.event.position), cx)
                            }))),
                    )
                }),
        )
        .children(bar_el)
        .children(clips_el)
    }
}

/// Classifies a hit control index on the home right island into its menu spot.
/// The tray overflow chevron opens the full glass menu on right-click (`for_menu = true`) since it has no right-click action of its
/// own, while returning `None` for left double-clicks (`for_menu = false`) so rapidly toggling the overflow panel never triggers Show desktop.
fn classify_home_hit(hit: usize, visible_tray: usize, has_chevron: bool, buttons: &[Status], bell: bool, for_menu: bool) -> Option<super::island_menu::Spot> {
    use super::island_menu::Spot;
    let cells = visible_tray + usize::from(has_chevron);
    match hit.checked_sub(cells) {
        None => (for_menu && has_chevron && hit == visible_tray).then_some(Spot::Glass),
        Some(i) if i < buttons.len() => Some(Spot::Status(buttons[i])),
        Some(i) if i == buttons.len() => Some(Spot::Clock),
        Some(i) if bell && i == buttons.len() + 1 => Some(Spot::Bell),
        // (the "Show desktop" strip)
        Some(_) => for_menu.then_some(Spot::Glass),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_open_panels_button_is_lit() {
        use super::super::panel::{CALENDAR, CONTROL_CENTRE_ID, EJECT};
        use super::{Status, lit_status};
        let row = [Status::Security, Status::Language, Status::Volume, Status::Network, Status::Battery];
        assert_eq!(lit_status(None, Some(Status::Volume), &row), None, "nothing is open");
        assert_eq!(lit_status(Some(CONTROL_CENTRE_ID), Some(Status::Battery), &row), Some(Status::Battery), "the one that was pressed");
        assert_eq!(lit_status(Some(CONTROL_CENTRE_ID), None, &row), Some(Status::Volume), "opened by a key: the first of the three");
        assert_eq!(lit_status(Some(CONTROL_CENTRE_ID), Some(Status::Eject), &row), Some(Status::Volume));
        assert_eq!(lit_status(Some(CONTROL_CENTRE_ID), None, &[Status::Language]), None, "the user hid all three");
        assert_eq!(lit_status(Some(EJECT), None, &row), Some(Status::Eject));
        assert_eq!(lit_status(Some(CALENDAR), Some(Status::Volume), &row), None, "the clock has a plate of its own");
    }

    #[test]
    fn a_wheel_notch_over_the_volume_symbol_is_two_percent() {
        // a device with few positions: the wheel gets from one end to the other, whatever the step
        for steps in [2_u32, 5, 16, 33, 51, 65, 101] {
            for step in [1_u8, 2, 5] {
                for (notch, end) in [(-1, 0.0_f32), (1, 1.0)] {
                    let mut v = 1.0 - end;
                    for _ in 0..110 {
                        v = rf_win::sysstatus::audio::step_towards(v, super::volume_after_notches(v, notch, step), steps);
                    }
                    assert_eq!(v, end, "{steps} positions, {step} % a notch");
                }
            }
        }
        assert_eq!(super::volume_after_notches(0.40, 1, 2), 0.42);
        assert_eq!(super::volume_after_notches(0.40, -3, 2), 0.34);
        assert_eq!(super::volume_after_notches(0.99, 2, 2), 1.0);
        assert_eq!(super::volume_after_notches(0.01, -1, 2), 0.0);
        // a level between steps comes to the nearest step first
        assert_eq!(super::volume_after_notches(0.411, 1, 2), 0.44, "0.411 is taken as the step 0.42, one notch up");
        // a step the user picked (Settings > Dock)
        assert_eq!(super::volume_after_notches(0.40, 1, 1), 0.41);
        assert_eq!(super::volume_after_notches(0.40, -1, 5), 0.35);
        assert_eq!(super::volume_after_notches(0.97, 1, 10), 1.0);
    }

    #[test]
    fn the_wheel_step_is_each_volumes_own_unless_one_is_picked() {
        use crate::settings::Settings;
        let step = |v: u8| Settings { dock_scroll_volume_step: v, ..Default::default() };
        assert_eq!(super::wheel_step(None, true), 2, "no setting read yet: the default");
        assert_eq!(super::wheel_step(None, false), rf_win::appvolume::STEP as u8);
        assert_eq!(super::wheel_step(Some(&step(0)), true), 2);
        assert_eq!(super::wheel_step(Some(&step(0)), false), rf_win::appvolume::STEP as u8);
        assert_eq!(super::wheel_step(Some(&step(1)), true), 1);
        assert_eq!(super::wheel_step(Some(&step(1)), false), 1);
        assert_eq!(super::wheel_step(Some(&step(250)), true), 100, "a number written by hand above the whole is the whole");
    }

    #[test]
    fn the_network_tip_says_the_connection_and_the_speed_under_it() {
        use super::net_speed::Texts;
        use super::{NetworkSnapshot, network_tip};
        use rf_win::sysstatus::network::{Link, Reach};
        crate::dock_page::while_turkish(|| {
            let cable = NetworkSnapshot { available: true, link: Link::Ethernet, reach: Reach::Internet, ..Default::default() };
            let speed = Texts { down: "1,20 MB/sn".into(), up: "0 KB/sn".into() };
            assert_eq!(network_tip(Some(cable.clone()), None), "Ethernet: Bağlı");
            assert_eq!(network_tip(Some(cable), Some(&speed)), "Ethernet: Bağlı\nİndirme 1,20 MB/sn, yükleme 0 KB/sn");
            assert_eq!(network_tip(Some(NetworkSnapshot { available: true, ..Default::default() }), None), "Ağ: Bağlı değil");
            // not read yet, or Windows does not tell: the name alone, not "not connected"
            assert_eq!(network_tip(None, None), "Ağ");
            assert_eq!(network_tip(Some(NetworkSnapshot::default()), None), "Ağ");
        });
    }

    #[test]
    fn the_volume_right_click_is_the_output_devices_unless_the_menu_is_asked_for() {
        assert!(!super::volume_right_click_menu(None), "no setting read yet: off, as the default is");
        assert!(!super::volume_right_click_menu(Some(false)), "switch off: today's right click");
        assert!(super::volume_right_click_menu(Some(true)), "switch on: the menu");
    }

    #[test]
    fn an_upward_wheel_turn_lifts_the_mute() {
        assert!(super::wheel_unmutes(true, 1, 0.42));
        assert!(!super::wheel_unmutes(true, -1, 0.38), "a downward turn leaves the mute as it is");
        assert!(!super::wheel_unmutes(true, 1, 0.0));
        assert!(!super::wheel_unmutes(false, 1, 0.42));
    }

    #[test]
    fn tray_chevron_opens_glass_menu_on_right_click_but_not_double_click_show_desktop() {
        use super::Status;
        use super::super::island_menu::Spot;
        let buttons = [Status::Network, Status::Volume];
        // 2 visible tray icons (indices 0, 1) + chevron (index 2)
        assert_eq!(super::classify_home_hit(0, 2, true, &buttons, true, true), None, "tray icon keeps its own app menu");
        assert_eq!(super::classify_home_hit(1, 2, true, &buttons, true, true), None, "tray icon keeps its own app menu");
        assert_eq!(super::classify_home_hit(2, 2, true, &buttons, true, true), Some(Spot::Glass), "chevron right-click opens full dock menu");
        assert_eq!(super::classify_home_hit(2, 2, true, &buttons, true, false), None, "chevron double-click must not toggle show desktop");
        assert_eq!(super::classify_home_hit(3, 2, true, &buttons, true, true), Some(Spot::Status(Status::Network)));
        assert_eq!(super::classify_home_hit(4, 2, true, &buttons, true, true), Some(Spot::Status(Status::Volume)));
        assert_eq!(super::classify_home_hit(5, 2, true, &buttons, true, true), Some(Spot::Clock));
        assert_eq!(super::classify_home_hit(6, 2, true, &buttons, true, true), Some(Spot::Bell));
        assert_eq!(super::classify_home_hit(7, 2, true, &buttons, true, true), Some(Spot::Glass), "show desktop strip");
        assert_eq!(super::classify_home_hit(7, 2, true, &buttons, true, false), None, "the strip already toggles on click");
        assert_eq!(super::classify_home_hit(6, 2, true, &buttons, false, true), Some(Spot::Glass), "without bell, slot after clock is show desktop strip");
        assert_eq!(super::classify_home_hit(6, 2, true, &buttons, false, false), None, "without bell, strip already toggles on click");
    }

    #[test]
    fn status_glyphs_fit_within_buttons_and_separator_height() {
        use super::{BELL_BADGE_H, BELL_BADGE_RIGHT, BELL_BADGE_TEXT, BELL_BADGE_TOP, STATUS_GLYPH, plan};
        use rf_win::dock::tray_strip as ts;

        assert!(STATUS_GLYPH >= ts::ICON);
        assert!(STATUS_GLYPH <= plan::RIGHT_SEP_HEIGHT, "status icons should not exceed the separator height");
        assert!(STATUS_GLYPH <= plan::BUTTON - 8.0, "status icons keep breathing room inside the 32-unit button");

        // The bell's badge stays inside the button and sits over the glyph's top-right corner, as macOS' dock badge does (issue 1953).
        let glyph_left = (plan::BUTTON - STATUS_GLYPH) / 2.0;
        let badge_right = plan::BUTTON - BELL_BADGE_RIGHT;
        assert!(badge_right <= plan::BUTTON, "the badge stays inside the button");
        assert!(BELL_BADGE_TOP >= 0.0 && BELL_BADGE_TOP + BELL_BADGE_H <= plan::BUTTON, "the badge stays inside the button");
        assert!(BELL_BADGE_TOP + BELL_BADGE_H > glyph_left, "the badge reaches the bell's own corner");
        assert!(badge_right > glyph_left + STATUS_GLYPH / 2.0, "the badge sits over the glyph's right half, not beside it");
        assert!(BELL_BADGE_H > 8.0, "taller than the dot it replaces");
        assert!(BELL_BADGE_TEXT + 2.0 <= BELL_BADGE_H, "the digits have room inside the pill");
    }

    #[test]
    fn the_bell_badge_shows_the_count_and_99_plus_beyond_it() {
        assert_eq!(super::badge_text(0), "0");
        assert_eq!(super::badge_text(1), "1");
        assert_eq!(super::badge_text(42), "42");
        assert_eq!(super::badge_text(99), "99");
        assert_eq!(super::badge_text(100), "99+");
        assert_eq!(super::badge_text(4000), "99+");
    }

    #[test]
    fn an_unanswered_ime_keeps_its_last_symbol() {
        use super::RightIsland;
        let prev = rf_win::inputlang::Current { code: "CHS".into(), ime: "\u{4e2d}".into(), ime_layout: true, ..Default::default() };
        let busy = rf_win::inputlang::Current { code: "CHS".into(), ime_layout: true, ..Default::default() };
        assert!(RightIsland::ime_mode_kept(&prev, &busy), "the same IME layout with no answer keeps the symbol");
        let answered = rf_win::inputlang::Current { ime: "\u{82f1}".into(), ..busy.clone() };
        assert!(!RightIsland::ime_mode_kept(&prev, &answered), "an answered reading wins");
        let other = rf_win::inputlang::Current { code: "JPN".into(), ..busy.clone() };
        assert!(!RightIsland::ime_mode_kept(&prev, &other), "another language does not borrow the symbol");
        let desktop = rf_win::inputlang::Current { no_window: true, ..busy.clone() };
        assert!(!RightIsland::ime_mode_kept(&prev, &desktop), "the desktop keeps its cross");
        let plain = rf_win::inputlang::Current { code: "ENG".into(), ..Default::default() };
        assert!(!RightIsland::ime_mode_kept(&prev, &plain), "a layout without an IME has no mode button");
    }

    #[test]
    fn elevated_or_busy_ime_and_desktop_readings_do_not_spin_the_language_poller() {
        let prev = rf_win::inputlang::Current { layouts: 2, methods: 2, has_ime: true, code: "CHS".into(), ime: "\u{4e2d}".into(), ime_layout: true, ..Default::default() };
        let elevated = rf_win::inputlang::Current { ime: String::new(), ..prev.clone() };
        assert!(super::language_poll_same(&prev, &elevated), "an elevated foreground window whose IME query fails matches prev");
        let switched_ime = rf_win::inputlang::Current { ime: "\u{82f1}".into(), ..prev.clone() };
        assert!(!super::language_poll_same(&prev, &switched_ime), "a real IME mode change still wakes the UI");
        let switched_lang = rf_win::inputlang::Current { code: "ENG".into(), ime: String::new(), ime_layout: false, ..prev.clone() };
        assert!(!super::language_poll_same(&prev, &switched_lang), "switching layout still wakes the UI");
        let desktop_prev = rf_win::inputlang::Current { no_window: true, ime: String::new(), ..prev.clone() };
        let desktop_now = rf_win::inputlang::Current { no_window: true, code: String::new(), ime: String::new(), ..prev.clone() };
        assert!(super::language_poll_same(&desktop_prev, &desktop_now), "staying on the desktop does not re-trigger");
    }
}
