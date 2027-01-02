//! The switcher's window: a centred glass panel with one card per window. The positions of every card come from
//! `rf_win::switcher::layout` (one source for what GPUI draws and for where DWM draws the live pictures); what each key and click
//! does is `rf_win::switcher::session`. This file draws and forwards.
//!
//! THE PICTURES. DWM draws a live picture on top of everything in the window's client area, so a card is: a box for the picture (a
//! plain wash behind it, which shows at the sides when the window is not as wide as the box), and under it the app's small icon and
//! the title. A minimized window, a suspended app, or one DWM refuses has no live picture: its box shows the app's icon large.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rf_ui::IconName as L;
use gpui::*;
use rf_ui::FluentBuilder as _;
use rf_win::dock::icons::icon_bgra_chain;
use rf_win::dock::panel as geo;
use rf_win::dock::winmove::Screen;
use rf_win::switcher::chord::{Chord, Effect};
use rf_win::switcher::layout::Layout;
use rf_win::switcher::session::{Session, Step};
use rf_win::switcher::thumbs::{Dwm, Picture, ThumbSet};
use rf_win::switcher::watch;

use super::plate::Plate;
use super::{Closing, keys};
use crate::fluent_menu::{self, Item, Menu, MenuIcon};
use crate::glass_watch::{self, PopupGlass};
use crate::t;
use crate::theme::Palette as ThemePalette;

thread_local! {
    /// The icons already drawn once, kept between two openings so that the next one does not wait for the shell again. A few dozen
    /// small bitmaps: memory only, no window, thread or timer. Emptied by [`forget_icons`].
    static ICONS: RefCell<HashMap<String, Arc<RenderImage>>> = RefCell::new(HashMap::new());
}

/// Most icons kept between openings; past this the cache starts over (a machine with this many apps open is not the common case).
const ICON_CACHE_MAX: usize = 96;

/// Lets go of the icons kept between openings.
pub fn forget_icons() {
    ICONS.with(|c| c.borrow_mut().clear());
}

fn cached_icon(key: &str) -> Option<Arc<RenderImage>> {
    ICONS.with(|c| c.borrow().get(key).cloned())
}

fn remember_icon(key: String, img: Arc<RenderImage>) {
    ICONS.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= ICON_CACHE_MAX {
            c.clear();
        }
        c.insert(key, img);
    });
}

/// The picture GPUI draws from the shell's bitmap (straight BGRA, as the dock's icons are).
fn to_image(b: rf_win::thumbs::Bgra) -> Option<Arc<RenderImage>> {
    let buf = image::RgbaImage::from_raw(b.width, b.height, b.data)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

/// How often an open switcher looks at the foreground and the mouse (the same as the dock's panels).
const WATCH_EVERY: std::time::Duration = std::time::Duration::from_millis(50);
/// The longest the switcher waits cloaked for its glass, and how often it looks. After that it comes up with its plain fill.
const REVEAL_WAIT: Duration = Duration::from_millis(200);
const REVEAL_LOOK: Duration = Duration::from_millis(4);
/// How long the glass gets to draw the mark on the chosen card.
const LENS_DRAWN: Duration = Duration::from_millis(12);

/// Whether the switcher waits on for its glass.
fn waits_for_glass(starting: bool, waited: Duration) -> bool {
    starting && waited < REVEAL_WAIT
}

pub struct SwitcherView {
    /// Set when the list holds one monitor's windows only: a window moved off it leaves the list.
    pub(super) only_monitor: Option<isize>,
    hwnd: isize,
    wid: WindowId,
    window_handle: AnyWindowHandle,
    session: Session,
    layout: Layout,
    /// The work area of the monitor the switcher is on: the cards are laid out in it again when a window is closed from here.
    work: rf_win::dock::Rect,
    /// The chord for the keys this window itself receives (the switcher opened by a command has no Alt held: `Sticky`).
    chord: Chord,
    dark: bool,
    /// The window that was in front when the switcher opened.
    previous: isize,
    /// What each card shows, once the pictures are registered (before: `None`, a plain box).
    pictures: Vec<Option<Picture>>,
    thumbs: Option<ThumbSet<Dwm>>,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    /// The look at the foreground and the mouse every 50 ms while the switcher is open (it ends with the window).
    _guard: Option<Task<()>>,
    /// The window stands there cloaked and waits for its glass (`reveal_when_drawn`). It is drawn as if the glass were there already: a
    /// cloaked window is not drawn again, so this first drawing is the one that comes on the screen.
    opening: bool,
    _reveal: Option<Task<()>>,
    /// The keys come from the host's keyboard hook: only a click outside puts the window away on its own.
    hooked: bool,
    /// While a target window is being moved on a background thread, ignore transient deactivation until this deadline.
    moving_until: Option<Instant>,
    /// The side, in px, the icons are asked for (part of their key: another monitor's scale is another bitmap).
    icon_px: u32,
    icons: HashMap<String, Arc<RenderImage>>,
    _tasks: Vec<Task<()>>,
    focus: FocusHandle,
    /// The window has been the active one at least once (losing the activation closes it only after that).
    been_active: bool,
    /// Settings › Dock › "Alt+Tab: the mouse chooses a card" (`dock_switcher_hover_selects`), read when the switcher opens.
    hover_selects: bool,
    /// Settings › Dock › "Alt+Tab: glass background" (`dock_switcher_glass`), read when the switcher opens (issue 1874). Off, no
    /// glass is started at all and the panel paints its own solid fill, fully opaque.
    glass: bool,
    /// Where the pointer rested (screen px) when the switcher opened or when a key last moved the selection, and whether it has
    /// gone away from there since. With `hover_selects` a card is chosen by hovering only once the pointer has really gone
    /// somewhere: Windows tells a window that appears under a still pointer that the mouse moved over it (issue 431), and a hand
    /// resting on the mouse moves it a pixel or two; neither is a choice. Each step by a key starts the measure anew.
    pointer_rest: Option<(i32, i32)>,
    pointer_free: bool,
    /// The mark of the selected card where there is no glass; with glass it is the engine's lens (see `mark`).
    plate: Option<Plate>,
    /// The lens has been put on a card once: from then on it slides.
    lens_placed: bool,
    /// The card the ring is on and since when: it fades in on a card while the lens arrives.
    ring: (isize, Instant),
    opened: Instant,
    /// Closing has been asked for; further keys and clicks do nothing.
    closing: bool,
    _subs: Vec<gpui::Subscription>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CardMenuRow {
    MoveToMonitor { number: u32, primary: bool, current: bool },
    Separator,
    CloseWindow,
}

/// Builds the card context menu items: when 2+ monitors are connected, lists them in stable order with current/primary indicators;
/// with 1 monitor, omits move-to-monitor items.
fn card_menu_plan(screens: &[Screen], current_monitor: Option<isize>) -> Vec<CardMenuRow> {
    let mut rows = Vec::new();
    if screens.len() >= 2 {
        for s in screens {
            rows.push(CardMenuRow::MoveToMonitor {
                number: s.number,
                primary: s.primary,
                current: Some(s.handle) == current_monitor,
            });
        }
        rows.push(CardMenuRow::Separator);
    }
    rows.push(CardMenuRow::CloseWindow);
    rows
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuChordAction {
    /// Alt was released while the context menu is open: drop held mode and keep the switcher open in sticky mode.
    ReleaseToSticky,
    /// Escape was pressed while Alt was held with the context menu open: close the menu and drop held mode.
    CloseMenu,
    /// Ignore navigation/close chord effects while the context menu is open.
    Ignore,
}

fn effect_while_menu_open(effect: Effect) -> MenuChordAction {
    match effect {
        Effect::Choose => MenuChordAction::ReleaseToSticky,
        Effect::Cancel => MenuChordAction::CloseMenu,
        Effect::Open { .. } | Effect::Step { .. } | Effect::Move(_) | Effect::Close => MenuChordAction::Ignore,
    }
}

/// Whether losing window activation should dismiss the switcher: only in non-hooked (command/sticky)
/// mode once the window has been active and is not held open by a context menu or in-flight move.
fn should_dismiss_on_deactivation(hooked: bool, been_active: bool, held_open: bool) -> bool {
    !hooked && been_active && !held_open
}

impl SwitcherView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(session: Session, layout: Layout, work: rf_win::dock::Rect, previous: isize, dark: bool, hooked: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut chord = Chord::new();
        chord.open_by_command();
        // losing the activation (the user clicked another window, an app took the foreground) puts the switcher away, once it has
        // been the active window at least once
        let sub = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.been_active = true;
            } else if should_dismiss_on_deactivation(this.hooked, this.been_active, this.hold_open(cx)) {
                this.finish(Closing::LostForeground, cx);
            }
        });
        // Alt+F4 while it is open cancels; the window is not destroyed by the system
        window.on_window_should_close(cx, |_, cx| {
            cx.defer(|cx| super::close(Closing::Cancelled, cx));
            false
        });
        let count = session.items().len();
        let icon_px = layout.large_icon().max(32) as u32;
        let window_handle = window.window_handle();
        SwitcherView {
            hwnd: crate::look::window::hwnd_of(window),
            wid: window_handle.window_id(),
            window_handle,
            session,
            layout,
            work,
            chord,
            dark,
            previous,
            pictures: vec![None; count],
            thumbs: None,
            popup: None,
            _watch: None,
            _guard: None,
            opening: PopupGlass::dock_panel_gets_glass() && cx.try_global::<crate::settings::Settings>().is_none_or(|s| s.dock_switcher_glass),
            _reveal: None,
            hooked,
            moving_until: None,
            only_monitor: None,
            icon_px,
            icons: HashMap::new(),
            _tasks: Vec::new(),
            focus: cx.focus_handle(),
            been_active: false,
            closing: false,
            hover_selects: cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_switcher_hover_selects),
            glass: cx.try_global::<crate::settings::Settings>().is_none_or(|s| s.dock_switcher_glass),
            pointer_rest: rf_win::dock::panel::cursor(),
            pointer_free: false,
            plate: None,
            lens_placed: false,
            ring: (0, Instant::now()),
            opened: Instant::now(),
            _subs: vec![sub],
        }
    }

    fn hold_open(&self, cx: &App) -> bool {
        fluent_menu::is_open_for(self.wid, cx) || self.moving_until.is_some_and(|t| Instant::now() < t)
    }

    pub fn hwnd(&self) -> isize {
        self.hwnd
    }

    pub fn previous(&self) -> isize {
        self.previous
    }

    /// (cards, live pictures) for the log.
    pub fn counts(&self) -> (usize, usize) {
        (self.session.items().len(), self.pictures.iter().filter(|p| matches!(p, Some(Picture::Live(_)))).count())
    }

    /// The window is on the screen: the glass goes on (unless Settings › Dock › "Alt+Tab: glass background" is off, issue 1874),
    /// then the live pictures (after the glass, so that nothing of the engine can be above them), and the keyboard goes to the
    /// view. The icons are asked for.
    pub fn on_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        // (the Dock panels' way: with the Dock's "Solid background" there is no glass, so no capture exclusion either; with glass on
        // Windows 10 every capture leaves the switcher out, and NVIDIA's desktop recording stopped at each Alt+Tab, issue 2249)
        if self.glass {
            self.popup = Some(PopupGlass::start_dock_panel(self.hwnd, self.dark));
            self._watch = Some(glass_watch::watch(cx, |this: &mut Self| this.popup.as_mut()));
        }
        self.show_pictures();
        if !self.hooked {
            window.focus(&self.focus, cx);
        }
        self.load_icons(cx);
        self.start_guard(cx);
        self.reveal_when_drawn(cx);
        cx.notify();
    }

    /// Puts the switcher, which stands there cloaked, on the screen once its glass has drawn, with the lens on the chosen card. WHY: it
    /// came up as an empty panel with its plain fill; the pictures of the windows and then the glass came one after the other, up to a
    /// tenth of a second later (the popups' glass is looked at every 50 ms).
    fn reveal_when_drawn(&mut self, cx: &mut Context<Self>) {
        let since = Instant::now();
        self._reveal = Some(cx.spawn(async move |this, cx| {
            while this.update(cx, |this, _| waits_for_glass(this.popup.as_mut().is_some_and(|g| g.starting()), since.elapsed())).unwrap_or(false) {
                cx.background_executor().timer(REVEAL_LOOK).await;
            }
            // (the card may have been chosen, or another one, before the glass knew the window; the glass needs a moment to draw it)
            let marked = this.update(cx, |this, _| rf_win::glass::set_lens(this.hwnd, 0, this.lens().filter(|_| this.on_glass()), false));
            if marked.is_ok() {
                cx.background_executor().timer(LENS_DRAWN).await;
            }
            let _ = this.update(cx, |this, cx| {
                this.opening = false;
                rf_win::window::set_cloaked(this.hwnd, false);
                rf_win::glass::set_opening(this.hwnd, false);
                log::info!("switcher: on the screen, complete, {:?} after it was asked for", this.opened.elapsed());
                cx.notify();
            });
        }));
    }

    /// The live pictures of the session's windows, at the layout's places (the registrations of an earlier set go with it).
    fn show_pictures(&mut self) {
        self.thumbs = None;
        let cards: Vec<(isize, bool, rf_win::dock::Rect)> =
            self.session.items().iter().enumerate().map(|(i, it)| (it.hwnd, it.no_live_picture(), self.layout.picture(i))).collect();
        let mut set = ThumbSet::new(Dwm, self.hwnd);
        self.pictures = set.show(&cards).into_iter().map(Some).collect();
        self.thumbs = Some(set);
    }

    /// While the window is open: a look at the foreground and the mouse every 50 ms. A click outside puts it away; a window that
    /// the foreground was refused (or that lost it) goes after the same grace the dock's panels have, which is what keeps a
    /// switcher that never got the keyboard from sitting over the monitor for ever. (The decision is `watch::should_dismiss`.)
    fn start_guard(&mut self, cx: &mut Context<Self>) {
        let mut grace_since = std::time::Instant::now();
        let (hwnd, rect) = (self.hwnd, self.layout.window);
        self._guard = Some(cx.spawn(async move |this, cx| {
            let mut was_down = geo::any_button_down();
            let mut been_front = false;
            loop {
                cx.background_executor().timer(WATCH_EVERY).await;
                let Ok((hooked, held)) = this.update(cx, |this, cx| (this.hooked, this.hold_open(cx))) else {
                    break;
                };
                if held {
                    been_front = false;
                    grace_since = std::time::Instant::now();
                }
                let foreground = rf_win::dock::foreground_root();
                been_front |= !held && foreground == hwnd;
                let down = geo::any_button_down();
                let look = watch::Look {
                    hwnd,
                    foreground,
                    been_front,
                    since_open_ms: grace_since.elapsed().as_millis() as u64,
                    was_down,
                    down,
                    cursor: geo::cursor(),
                    rect,
                };
                was_down = down;
                if watch::should_dismiss_for(&look, hooked, held) {
                    let _ = this.update(cx, |this, cx| this.finish(Closing::LostForeground, cx));
                    break;
                }
            }
        }));
    }

    /// Asks for the icon of every distinct app that is not known yet, on worker threads (the shell answers them one at a time).
    fn load_icons(&mut self, cx: &mut Context<Self>) {
        let side = self.icon_px;
        let mut wanted: Vec<(String, bool, Vec<rf_win::dock::IconSource>)> = Vec::new();
        for item in self.session.items() {
            let key = item.icon_key(side);
            if self.icons.contains_key(&key) || wanted.iter().any(|(k, _, _)| *k == key) {
                continue;
            }
            // (a key that is a window's handle may mean another window at the next opening: those are not kept between openings)
            let stable = item.icon_key_is_stable();
            if let Some(img) = stable.then(|| cached_icon(&key)).flatten() {
                self.icons.insert(key, img);
                continue;
            }
            wanted.push((key, stable, item.icon_chain()));
        }
        for (key, stable, chain) in wanted {
            let task = cx.spawn(async move |this, cx| {
                let bgra = cx.background_executor().spawn(async move { icon_bgra_chain(&chain, side).ok() }).await;
                if let Some(img) = bgra.and_then(to_image) {
                    if stable {
                        remember_icon(key.clone(), img.clone());
                    }
                    let _ = this.update(cx, |this, cx| {
                        this.icons.insert(key, img);
                        cx.notify();
                    });
                }
            });
            self._tasks.push(task);
        }
    }

    /// Takes everything the switcher made off the screen and out of the system: the pictures are unregistered, the glass is let go,
    /// the mark is taken off the window. After this the window may be removed.
    pub fn teardown(&mut self, _cx: &mut Context<Self>) {
        self.thumbs = None;
        self.popup = None;
        self._watch = None;
        self._guard = None;
        self._reveal = None;
        rf_win::glass::set_opening(self.hwnd, false);
        self._tasks.clear();
        rf_win::switcher::unmark_shell_window(self.hwnd);
    }

    // ---------------------------------------------------------------- what happens

    /// An effect of the chord (from this window's own keys, or from the host's keyboard hook).
    pub fn apply(&mut self, effect: Effect, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        if fluent_menu::is_open_for(self.wid, cx) {
            match effect_while_menu_open(effect) {
                MenuChordAction::ReleaseToSticky => self.hooked = false,
                MenuChordAction::CloseMenu => {
                    self.hooked = false;
                    let wh = self.window_handle;
                    cx.defer(move |cx| {
                        let _ = wh.update(cx, |_, window, cx| fluent_menu::close(window, cx));
                    });
                }
                MenuChordAction::Ignore => {}
            }
            return;
        }
        match self.session.apply(effect) {
            Step::Nothing => {}
            Step::Redraw => {
                // a key moved the selection: the pointer has to go somewhere again before hovering takes it back
                self.pointer_rest = rf_win::dock::panel::cursor();
                self.pointer_free = false;
                cx.notify();
            }
            Step::Choose(hwnd) => self.finish(Closing::Chosen(hwnd), cx),
            Step::Cancel => self.finish(Closing::Cancelled, cx),
            Step::Close(hwnd, pid) => self.after_close(hwnd, pid, cx),
        }
    }

    /// The middle button on a card: that window is asked to close (issue 29: "CTRL + W closes the tab or middle click").
    fn close_card(&mut self, i: usize, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        if let Step::Close(hwnd, pid) = self.session.close_at(i) {
            self.after_close(hwnd, pid, cx);
        }
    }

    fn close_hwnd(&mut self, hwnd: isize, cx: &mut Context<Self>) {
        if let Some(i) = self.session.items().iter().position(|it| it.hwnd == hwnd) {
            self.close_card(i, cx);
        }
    }

    fn move_window_to_monitor(&mut self, hwnd: isize, number: u32, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        let Some(win) = rf_win::dock::winops::WinRef::of(hwnd) else { return };
        let me = self.hwnd;
        self.moving_until = Some(Instant::now() + Duration::from_millis(600));
        let task = cx.spawn(async move |this, cx| {
            let moved = cx.background_executor().spawn(async move { rf_win::dock::winmove::move_to_screen(win, number) }).await;
            let _ = this.update(cx, |this, cx| {
                this.moving_until = None;
                if this.closing {
                    return;
                }
                if !this.hooked {
                    rf_win::window::bring_to_front_quietly(me);
                } else {
                    rf_win::dock::panel::show_at(me, this.layout.window);
                }
                if moved {
                    let left = this.only_monitor.is_some_and(|m| rf_win::dock::monitors::monitor_of_window(hwnd).is_some_and(|now| now != m));
                    match left.then(|| this.session.items().iter().position(|it| it.hwnd == hwnd)).flatten() {
                        Some(i) => {
                            if matches!(this.session.close_at(i), Step::Close(..)) {
                                this.refit(cx);
                            }
                        }
                        None => {
                            this.show_pictures();
                            cx.notify();
                        }
                    }
                } else {
                    log::info!("switcher: could not move window {hwnd:#x} to display {number}");
                }
            });
        });
        self._tasks.push(task);
    }

    fn right_click(&mut self, i: usize, pos: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        let Some(hwnd) = self.session.items().get(i).map(|it| it.hwnd) else { return };
        let screens = rf_win::dock::winmove::screens();
        let current = rf_win::dock::monitors::monitor_of_window(hwnd);
        let me = cx.entity().downgrade();
        let items: Vec<Item> = card_menu_plan(&screens, current)
            .into_iter()
            .map(|row| match row {
                CardMenuRow::MoveToMonitor { number, primary, current } => {
                    let me2 = me.clone();
                    let label = t!("{n}. ekrana taşı").replace("{n}", &number.to_string());
                    let item = Item::action(label, MenuIcon::Lucide(L::Monitor), move |_, cx| {
                        let _ = me2.update(cx, |this, cx| this.move_window_to_monitor(hwnd, number, cx));
                    })
                    .checked(current)
                    .enabled(!current);
                    if primary { item.hint(t!("Ana ekran")) } else { item }
                }
                CardMenuRow::Separator => Item::Separator,
                CardMenuRow::CloseWindow => {
                    let me2 = me.clone();
                    Item::action(t!("Pencereyi kapat"), MenuIcon::Lucide(L::X), move |_, cx| {
                        let _ = me2.update(cx, |this, cx| this.close_hwnd(hwnd, cx));
                    })
                }
            })
            .collect();
        // While Alt is held the switcher never takes the foreground (the keys come from the
        // hook); a focused menu would take it instead, and a full-screen program behind would
        // lose focus and leave full screen just to show the menu. Once Alt is released
        // (sticky), the menu may focus as usual.
        if self.hooked {
            fluent_menu::show_on_glass_passive(Menu { quick: Vec::new(), items }, pos, window, cx);
        } else {
            fluent_menu::show_on_glass(Menu { quick: Vec::new(), items }, pos, window, cx);
        }
        let me2 = me;
        fluent_menu::on_dismiss_for(
            self.wid,
            move |cx| {
                let _ = me2.update(cx, |this, cx| this.finish(Closing::LostForeground, cx));
            },
            cx,
        );
    }

    /// A card went out of the session: its window is asked to close the way its own close button asks (the program may still ask
    /// about unsaved work, behind the switcher), and the cards that are left are laid out anew in the same window, which takes the
    /// new layout's place and size. With no card left the switcher goes. `RUSTYFILES_SWITCHER_DRY_CLOSE` (any value) leaves the
    /// window alone: for a look at the new layout without closing anybody's window.
    fn after_close(&mut self, hwnd: isize, pid: u32, cx: &mut Context<Self>) {
        if std::env::var_os("RUSTYFILES_SWITCHER_DRY_CLOSE").is_none() {
            rf_win::dock::winops::close_window(rf_win::dock::winops::WinRef { hwnd, pid });
        }
        self.refit(cx);
    }

    /// Lays the cards out again after one has left the list; closes the switcher when none is left.
    fn refit(&mut self, cx: &mut Context<Self>) {
        if self.session.is_empty() {
            return self.finish(Closing::Cancelled, cx);
        }
        let plan = rf_win::switcher::layout::plan(self.session.items().len(), self.work, self.layout.scale);
        self.session.fit(&plan);
        self.layout = plan;
        self.show_pictures();
        // (moving a window sends it messages: from a task, with nothing borrowed, as at the opening)
        let me = self.hwnd;
        cx.spawn(async move |_, _| {
            geo::show_at(me, plan.window);
        })
        .detach();
        cx.notify();
    }

    /// Whether the panel is drawn for a glass behind it.
    fn on_glass(&self) -> bool {
        self.opening || self.popup.as_ref().is_some_and(|g| !g.fallback())
    }

    /// The lens on the selected card.
    fn lens(&self) -> Option<rf_win::glass::LensSpec> {
        let i = self.session.selected()?;
        let (key, card) = (self.session.items().get(i)?.hwnd, self.layout.card(i));
        Some(rf_win::glass::LensSpec {
            key: key as u64,
            rect: [card.left as f32, card.top as f32, card.width() as f32, card.height() as f32],
            clip: [0.0, 0.0, self.layout.window.width() as f32, self.layout.window.height() as f32],
            radius: CARD_RADIUS * self.layout.scale,
        })
    }

    /// Puts the mark on the selected card. With glass behind the panel it is a lens, a clear piece of glass that the engine slides from
    /// card to card with its own springs and at the display's own rate; the live pictures are above it. Without glass it is a plate the
    /// view paints, moving the same way. Returns the plate's place (device px) and how far the ring on the card has faded in.
    fn mark(&mut self, window: &mut Window) -> (Option<[f32; 4]>, f32) {
        let Some((key, card)) = self.session.selected().and_then(|i| self.session.items().get(i).map(|it| (it.hwnd, self.layout.card(i)))) else {
            self.plate = None;
            rf_win::glass::set_lens(self.hwnd, 0, None, false);
            return (None, 0.0);
        };
        let animate = crate::settings::animations();
        if self.on_glass() {
            self.plate = None;
            rf_win::glass::set_lens(self.hwnd, 0, self.lens(), animate && self.lens_placed);
            // (the first card is marked at once: a quick Alt+Tab is over before a lens could have faded in)
            let first = !std::mem::replace(&mut self.lens_placed, true);
            if self.ring.0 != key {
                let since = if first || !animate { None } else { Some(Instant::now()) };
                self.ring = (key, since.unwrap_or_else(|| Instant::now().checked_sub(RING_IN).unwrap_or_else(Instant::now)));
            }
            let t = (self.ring.1.elapsed().as_secs_f32() / RING_IN.as_secs_f32()).min(1.0);
            if t < 1.0 {
                window.request_animation_frame();
            }
            return (None, t * t * (3.0 - 2.0 * t));
        }
        self.lens_placed = false;
        let now = self.opened.elapsed().as_secs_f32() * 1000.0;
        let plate = self.plate.get_or_insert_with(|| Plate::at(key, card));
        plate.go(key, card, now, animate);
        let (place, moving) = plate.place(now);
        if moving {
            window.request_animation_frame();
        }
        (Some(place), 0.0)
    }

    fn finish(&mut self, how: Closing, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.closing = true;
        self.chord.closed_elsewhere();
        cx.defer(move |cx| super::close(how, cx));
    }

    fn key_down(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let m = &ev.keystroke.modifiers;
        let reaction = self.chord.feed(keys::key_down(ev.keystroke.key.as_str(), m.shift, m.alt));
        if let Some(effect) = reaction.effect {
            self.apply(effect, cx);
        }
        if reaction.swallow {
            cx.stop_propagation();
        }
    }

    /// The pointer moved over card `i`: with `hover_selects` it becomes the selection once the pointer has left where it rested.
    fn hover(&mut self, i: usize, cx: &mut Context<Self>) {
        if !self.hover_selects || self.closing {
            return;
        }
        if !self.pointer_free {
            let slack = (POINTER_SLACK * self.layout.scale).round() as i32;
            if pointer_rests(self.pointer_rest, rf_win::dock::panel::cursor(), slack) {
                return;
            }
            self.pointer_free = true;
        }
        if self.session.hover(i) == Step::Redraw {
            cx.notify();
        }
    }

    fn click(&mut self, i: usize, cx: &mut Context<Self>) {
        if self.closing || fluent_menu::is_open_for(self.wid, cx) {
            return;
        }
        if let Step::Choose(hwnd) = self.session.click(i) {
            self.finish(Closing::Chosen(hwnd), cx);
        }
    }
}

/// How round a card, and the mark on the selected one, is (logical px).
const CARD_RADIUS: f32 = 12.0;
/// How long the ring on a card takes to fade in: the lens is on the card by then.
const RING_IN: Duration = Duration::from_millis(220);

fn with_alpha(mut c: Hsla, a: f32) -> Hsla {
    c.a = a;
    c
}

impl Render for SwitcherView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = if self.dark { ThemePalette::dark() } else { ThemePalette::light() };
        // with the glass off (issue 1874) the plain fill is the whole panel, so it is opaque, not the see-through fallback
        let fill = if self.glass {
            glass_watch::panel_fill(self.dark, !self.on_glass())
        } else {
            with_alpha(glass_watch::panel_fill(self.dark, true), 1.0)
        };
        let scale = self.layout.scale;
        let lg = move |v: i32| px(v as f32 / scale);
        let wash = if self.dark { with_alpha(rgb(0xFFFFFF).into(), 0.07) } else { with_alpha(rgb(0x000000).into(), 0.06) };
        let letterbox = if self.dark { with_alpha(rgb(0x000000).into(), 0.28) } else { with_alpha(rgb(0x000000).into(), 0.10) };
        let selected = self.session.selected();
        let font = (12.0 * self.layout.factor).max(10.0);

        let mut root = div()
            .id("switcher")
            .relative()
            .size_full()
            .bg(fill)
            .text_color(theme.text)
            .text_size(px(13.))
            .track_focus(&self.focus)
            .key_context("Switcher")
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| this.key_down(ev, cx)));

        if self.session.is_empty() {
            return root
                .flex()
                .items_center()
                .justify_center()
                .child(div().text_color(theme.text_secondary).child(t!("Açık pencere yok")))
                .into_any_element();
        }

        let (plate, ring) = self.mark(window);
        if let Some([l, t, r, b]) = plate {
            // (under the cards, so that the titles and the pictures stay above it)
            root = root.child(
                div()
                    .absolute()
                    .left(px(l / scale))
                    .top(px(t / scale))
                    .w(px((r - l) / scale))
                    .h(px((b - t) / scale))
                    .rounded(px(CARD_RADIUS))
                    .bg(with_alpha(theme.accent, 0.22))
                    .border_2()
                    .border_color(theme.accent),
            );
        }
        for (i, item) in self.session.items().iter().enumerate() {
            let card = self.layout.card(i);
            let pic = self.layout.picture(i);
            let label = self.layout.label(i);
            let is_selected = selected == Some(i);
            let icon = self.icons.get(&item.icon_key(self.icon_px)).cloned();
            let live = matches!(self.pictures.get(i), Some(Some(Picture::Live(_))));
            let icon_side = self.layout.small_icon();
            let big = self.layout.large_icon();
            let title: SharedString = item.shown_title().map_or_else(|| t!("(adsız)").into(), SharedString::from);
            let close_label = format!("{}: {}", t!("Pencereyi kapat"), title);
            let card_label = title.clone();
            let picture_box = div()
                .absolute()
                .left(lg(pic.left - card.left))
                .top(lg(pic.top - card.top))
                .w(lg(pic.width()))
                .h(lg(pic.height()))
                .rounded(px(6.))
                .bg(letterbox)
                .flex()
                .items_center()
                .justify_center()
                // (a live picture is drawn over this box by DWM; the large icon is for the windows that have none)
                .when(!live, |d| d.when_some(icon.clone(), |d, img| d.child(gpui::img(img).size(lg(big)))));
            let row = div()
                .absolute()
                .left(lg(label.left - card.left))
                .top(lg(label.top - card.top))
                .w(lg(label.width()))
                .h(lg(label.height()))
                .flex()
                .items_center()
                .gap(px(6.))
                .child(div().size(lg(icon_side)).flex_shrink_0().when_some(icon, |d, img| d.child(gpui::img(img).size(lg(icon_side)))))
                .child(div().flex_1().min_w_0().truncate().text_size(px(font)).child(title))
                // The close button, in the card's upper right corner, on the selected card and on the card under the pointer.
                // Its room is kept on every card, so that a title does not move when the selection does.
                .child(
                    rf_ui::a11y::button(div().id(("switcher-x", i)), close_label)
                        .size(lg(icon_side))
                        .flex_shrink_0()
                        .rounded(px(4.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .opacity(if is_selected { 1.0 } else { 0.0 })
                        .group_hover("switcher-card", |s| s.opacity(1.0))
                        .text_color(theme.text_secondary)
                        .hover(|s| s.bg(theme.danger).text_color(gpui::white()))
                        .child(rf_ui::Icon::new(L::X).size(lg((icon_side * 7 / 10).max(8))))
                        // (the card's own click chooses the window: the press and the click end here)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.close_card(i, cx);
                        })),
                );
            root = root.child(
                rf_ui::a11y::option(div().id(("switcher-card", i)), card_label, is_selected)
                    .absolute()
                    .left(lg(card.left))
                    .top(lg(card.top))
                    .w(lg(card.width()))
                    .h(lg(card.height()))
                    .rounded(px(CARD_RADIUS))
                    .bg(if is_selected { transparent_black() } else { wash })
                    .group("switcher-card")
                    // by default the pointer only lights a card up; the selection is the keys' (Discord, 2026-12-06: "while switching it
                    // keeps interrupted by the mouse, while default explorer don't do that"), a click chooses. With `hover_selects` the
                    // card under the pointer becomes the selection (Discord, 2026-12-07: pointing at a card and letting go of Alt).
                    .when(!is_selected, |d| d.hover(|s| s.bg(with_alpha(theme.accent, 0.10))))
                    .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _, cx| this.hover(i, cx)))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.click(i, cx)))
                    .on_mouse_down(MouseButton::Middle, cx.listener(move |this, _, _, cx| this.close_card(i, cx)))
                    .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.right_click(i, ev.position, window, cx);
                    }))
                    .child(picture_box)
                    .child(row)
                    // (the ring is a layer of its own: a border on the card would move its children, and the live pictures sit at
                    // the layout's positions)
                    .when(is_selected && ring > 0.0, |d| {
                        d.child(div().absolute().top_0().left_0().size_full().rounded(px(CARD_RADIUS)).border_2().border_color(with_alpha(theme.accent, 0.8 * ring)))
                    }),
            );
        }
        root.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use rf_win::dock::Rect;
    use rf_win::dock::winmove::Screen;
    use rf_win::switcher::chord::{Dir, Effect, Scope};

    use super::{CardMenuRow, MenuChordAction, card_menu_plan, effect_while_menu_open, should_dismiss_on_deactivation};

    #[test]
    fn card_menu_lists_monitors_only_with_two_or_more_and_marks_current() {
        let s = |number, handle, primary| Screen {
            number,
            handle,
            rect: Rect::new(0, 0, 1920, 1080),
            work: Rect::new(0, 0, 1920, 1032),
            primary,
        };
        assert_eq!(card_menu_plan(&[s(1, 10, true)], Some(10)), vec![CardMenuRow::CloseWindow]);
        assert_eq!(
            card_menu_plan(&[s(1, 10, true), s(2, 20, false)], Some(20)),
            vec![
                CardMenuRow::MoveToMonitor { number: 1, primary: true, current: false },
                CardMenuRow::MoveToMonitor { number: 2, primary: false, current: true },
                CardMenuRow::Separator,
                CardMenuRow::CloseWindow,
            ]
        );
    }

    #[test]
    fn releasing_alt_while_menu_is_open_transitions_to_sticky_without_choosing() {
        assert_eq!(effect_while_menu_open(Effect::Choose), MenuChordAction::ReleaseToSticky);
        assert_eq!(effect_while_menu_open(Effect::Cancel), MenuChordAction::CloseMenu);
        assert_eq!(effect_while_menu_open(Effect::Step { backwards: false }), MenuChordAction::Ignore);
        assert_eq!(effect_while_menu_open(Effect::Move(Dir::Right)), MenuChordAction::Ignore);
        assert_eq!(effect_while_menu_open(Effect::Close), MenuChordAction::Ignore);
        assert_eq!(effect_while_menu_open(Effect::Open { scope: Scope::AllWindows, backwards: false }), MenuChordAction::Ignore);
    }

    #[test]
    fn the_switcher_waits_for_its_glass_but_not_for_ever() {
        assert!(super::waits_for_glass(true, std::time::Duration::from_millis(30)));
        assert!(!super::waits_for_glass(false, std::time::Duration::from_millis(30)), "drawn, given up, or no glass at all");
        assert!(!super::waits_for_glass(true, super::REVEAL_WAIT), "it comes up with its plain fill");
    }

    #[test]
    fn deactivation_does_not_dismiss_a_hooked_switcher() {
        assert!(!should_dismiss_on_deactivation(true, true, false));
        assert!(!should_dismiss_on_deactivation(true, false, false));
        assert!(should_dismiss_on_deactivation(false, true, false));
        assert!(!should_dismiss_on_deactivation(false, false, false));
        assert!(!should_dismiss_on_deactivation(false, true, true));
    }
}

/// How far (px at 100 % scale, along either axis) the pointer may drift from where it rested and still count as resting: more than
/// a hand lying on the mouse moves it, far less than the way to another card.
const POINTER_SLACK: f32 = 12.0;

/// Whether the pointer still rests where it did (`None` for either: it cannot be told, so it counts as moved).
fn pointer_rests(rest: Option<(i32, i32)>, now: Option<(i32, i32)>, slack: i32) -> bool {
    matches!((rest, now), (Some(a), Some(b)) if (a.0 - b.0).abs() <= slack && (a.1 - b.1).abs() <= slack)
}

#[cfg(test)]
mod pointer_tests {
    use super::pointer_rests;

    #[test]
    fn a_card_under_a_pointer_that_never_moved_is_not_chosen_by_hovering() {
        assert!(pointer_rests(Some((800, 500)), Some((800, 500)), 12), "the window appeared under a still pointer");
        assert!(!pointer_rests(None, Some((800, 500)), 12), "unknown at the start: hovering works as before");
        assert!(!pointer_rests(Some((800, 500)), None, 12));
    }

    /// A hand lying on the mouse moves the pointer a little: that is not a choice. Going on towards a card is.
    #[test]
    fn a_pointer_that_only_trembles_is_resting_and_one_that_goes_somewhere_is_not() {
        assert!(pointer_rests(Some((800, 500)), Some((803, 498)), 12), "a pixel or two");
        assert!(pointer_rests(Some((800, 500)), Some((788, 512)), 12), "up to the slack, either way");
        assert!(!pointer_rests(Some((800, 500)), Some((813, 500)), 12), "past the slack, across");
        assert!(!pointer_rests(Some((800, 500)), Some((800, 487)), 12), "past the slack, up");
        assert!(!pointer_rests(Some((800, 500)), Some((801, 500)), 0), "with no slack any move counts");
    }
}
