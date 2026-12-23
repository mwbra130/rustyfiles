//! The middle island, the dock itself: the apps pinned to the Windows taskbar in the taskbar's order, then the other running apps,
//! a thin separator, the Recycle Bin and the Downloads folder. Icons are 44 px at rest. With the pointer over the dock they grow like
//! the Mac's dock (`rf_win::dock::magnify`): by a smooth bell of the distance from the pointer to each icon's rest centre, up to 1.55
//! times for the one under it (a setting: off / subtle 1.25 / full 1.55), standing on one baseline so they grow UP, over the glass's top
//! edge, into the window's headroom, and pushing their neighbours apart. The glass widens with them, symmetrically around the island's
//! centre (its height never changes); coming in and going out are eased over about 160 ms, instantly when the app's animations are off.
//!
//! THE WINDOW IS BIGGER THAN THE GLASS (`layout::placements`): this view lays everything out in the whole window, from the margins the
//! host gives it (`host::insets`), and for every frame tells the glass engine where the glass is and the system which parts of the
//! window take the pointer (`host::set_middle_frame`): the glass, icons that stand out of it, and item-aligned strips from their marks
//! to the window edge.
//!
//! THE SIZE. All the arithmetic here (the rest layout, the magnification, the picture, the boxes) is in dock units, the default size's
//! logical px; only where something is drawn or measured on the window is a length multiplied by the dock's size factor (`k`), and the
//! device conversions use the dock unit (the monitor's scale times `k`).
//!
//! At rest there are no timers and no frames. While the pointer moves over the dock: one layout, one shape for the engine, one region
//! for the system per frame; the icons are never loaded again for it.
//!
//! Left click: start the app / bring its last used window forward / minimise it when it is in front. Middle click: another instance.
//! A click is answered by the icon (`feedback.rs`): a start bounces it and shows a pulsing mark under it until the app has a window, a
//! window brought forward gives it a pulse, a minimise a dip, a failed start a shake. Pressing an icon and moving sideways picks it up
//! (`reorder.rs`): it follows the pointer, the others make room, and on release the pin list (a pinned app) or the island's remembered
//! order (a running one) is rewritten; a running app dropped among the pinned ones is pinned there.
//! Right click on an icon: the dock's own app menu (`app_menu.rs`); on the empty glass between and around the icons: Windows' Task Manager
//! (`empty.rs`). The pointer resting on a running app's icon: a preview of its windows
//! (`hover_preview.rs`). Both are anchored on the icon's centre AT REST (it does not move while the icons grow). The pins are the
//! Windows taskbar's until the user pins or unpins from the menu, then the dock's own list (`own_pins.rs`).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rf_ui::{Icon, IconName as L};
use gpui::*;
use rf_ui::FluentBuilder as _;
use rf_win::dock::hover::Slot;
use rf_win::dock::layout::{ICON_REST, MIDDLE_HEIGHT, radius};
use rf_win::dock::magnify::{self, Frame, Presence};
use rf_win::dock::{DockItem, IconSource, PinnedApp, Place, hit, model};
use rf_win::tasklist::Task;

use super::backdrop::IslandGlass;
use super::host::{self, Kind, MonId};
use super::reorder::{self, Landing};
use super::{app_menu, feedback, hover_preview};
use super::icon_levels::{self, LevelStore};
use super::icons::{self, IconCache};
use super::look;
use super::plan;
use crate::settings::Settings;
use crate::t;

/// How far the icons' bottom edge is above the island's bottom edge (logical px): every icon, grown or not, stands on this line, so
/// the running marks below them do not move. Half of what the island leaves around a resting icon, so the icon sits in its middle
/// (it was 12, two px low: 16 above, 12 below; Discord, 2026-12-15, a designer's measure of "14 px over, 10 px under").
const BASELINE: f32 = (rf_win::dock::layout::MIDDLE_HEIGHT - ICON_REST) / 2.0;
/// The room an app's name takes under its icon when the names are on (`Settings::dock_labels`): the icons stand this much higher.
const LABEL_H: f32 = 13.0;
/// The running mark's distance below the icons.
const DOT_DROP: f32 = 7.0;
/// A pointer move of less than this many logical px while the bell is settled does not draw a frame.
const MIN_MOVE: f32 = 0.25;
/// How often the taskbar's pins are read again (they change when the user pins or unpins in Windows).
const PINS_EVERY: Duration = Duration::from_secs(20);

/// How much of an icon's width is taken off each side while a button is down on it, and how opaque it is then.
const PRESS_DIP: f32 = 0.07;
const PRESS_DIM: f32 = 0.78;
/// How long an app's sound level stays on its icon after the wheel was turned over it.
const VOL_HUD_FOR: Duration = Duration::from_millis(1300);
/// A wheel event that comes in pixels (a touchpad): this many are a line.
const WHEEL_PX_PER_LINE: f32 = 16.0;

/// A sound level shown on an app's icon: the app, its level after the wheel (`None`: it has no sound to turn), and which showing it is.
#[derive(Clone, Debug, PartialEq)]
struct VolHud {
    key: String,
    level: Option<rf_win::appvolume::Level>,
    serial: u64,
}

/// What the icon shows for a level: the symbol, the number, and how much of the bar is filled. An app without a sound session gets the
/// crossed-out speaker and a dash: the wheel was heard, and there is nothing to turn.
fn vol_hud_look(level: Option<rf_win::appvolume::Level>) -> (L, String, f32) {
    match level {
        None => (L::VolumeOff, "\u{2013}".to_string(), 0.0),
        Some(l) => {
            let p = l.percent();
            let glyph = match (l.muted, p) {
                (true, _) => L::VolumeX,
                (false, 0) => L::Volume,
                (false, 1..=49) => L::Volume1,
                _ => L::Volume2,
            };
            (glyph, p.to_string(), if l.muted { 0.0 } else { p as f32 / 100.0 })
        }
    }
}

/// What the wheel over a dock app's icon turns (issue 3604).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WheelTarget {
    /// Nothing: the wheel turns no volume here.
    None,
    /// The app's own level, as Windows' volume mixer shows it (issue 21).
    App,
    /// The system's overall volume, as over the volume symbol of the right island.
    Overall,
}

/// What the wheel over an app's icon turns with these settings: the overall volume when `dock_scroll_volume_overall` is on (it wins
/// when the app's own switch is on too), the app's own level when `dock_scroll_volume` is on and the app is running (an app that has
/// played nothing has no level to turn, and the icon says so), and nothing otherwise. The overall volume is no app's: it turns over a
/// pinned app's icon too. Without a Settings global the wheel turns the app's level, as it always did.
fn wheel_target(s: Option<&Settings>, running: bool) -> WheelTarget {
    let (app, overall) = match s {
        Some(s) => (s.dock_scroll_volume, s.dock_scroll_volume_overall),
        None => (true, false),
    };
    if overall {
        WheelTarget::Overall
    } else if app && running {
        WheelTarget::App
    } else {
        WheelTarget::None
    }
}

pub struct MiddleIsland {
    glass: Rc<RefCell<IslandGlass>>,
    /// The monitor whose dock this island is on: its scale and size, its apps (`rf_win::dock::monitors`) and its thin state are its own.
    mon: MonId,
    pins: Vec<PinnedApp>,
    pins_loaded: bool,
    /// The left island's own launchers (apps dropped on that island, `ownpins::PinFile::left`), read with the pins. Their apps,
    /// running or not, stand on the left island and are not among this island's items.
    left_own: Vec<PinnedApp>,
    /// The running apps' group keys in the order they were first seen: an icon keeps its place when its app is clicked.
    seen_order: Vec<String>,
    items: Vec<DockItem>,
    slots: Vec<Slot>,
    /// Per item: the key its icon is cached under and where the icon can come from, best first (worked out once per refresh, not per frame).
    icon_srcs: Vec<Option<(String, Vec<IconSource>)>>,
    /// The Recycle Bin turned while its icon was loading: that load may bring the old state's picture, so it is asked again after.
    bin_again: bool,
    icons: IconCache,
    /// The same icons at every size they are drawn at (the rest size, the peak and the steps between, see `icon_levels`): what is
    /// drawn comes from here, `icons` keeps the largest picture of each for the menus and the state of the loads.
    levels: LevelStore,
    /// The dock unit (the display scale times the dock's size) the cached icons were asked for.
    icon_scale: f32,
    /// The magnification's peak factor the sizes of the cached icons were worked out for; a stronger setting asks again.
    levels_peak: f32,
    /// Counts the times the icons were asked for again (a new unit or peak): a load that ends under an older number is dropped.
    icon_gen: u32,
    /// Where the pointer last was over the dock (logical px from the REST island's left edge); `None` before it first came. It stays
    /// where it was when the pointer leaves, so the bell shrinks away in place.
    pointer_x: Option<f32>,
    /// The x the last frame was drawn with (a press holds that one).
    bell_x: Option<f32>,
    /// Files from another program are being dragged over the island: the magnification follows them (their moves come as drag moves,
    /// not as mouse moves), and it goes when the drag ends or leaves.
    drag_over: bool,
    /// The app icon files are being held over, and the wait after which its window comes forward (as the Windows taskbar does: the
    /// files can then be let go in the window). `None`: not over a running app.
    drag_raise: Option<(usize, gpui::Task<()>)>,
    /// The height of the bell over time (0 away, 1 over the dock).
    presence: Presence,
    /// Clock of the animation.
    t0: Instant,
    reported: f32,
    /// While a mouse button is down on the dock: where the pointer and the bell were when it went down. The icons stand still until it
    /// goes up, so the icon that was pressed is still under the pointer when the press ends and the click is not lost to the bell
    /// moving the icons about (a click is a press and a release on the same icon).
    frozen: Option<(f32, f32)>,
    /// The icon a button is down on: it is drawn a little smaller and dimmer until the button is up, so a press can be seen.
    pressed_ix: Option<usize>,
    /// A refresh is running; a change that arrives meanwhile makes it run once more.
    refreshing: bool,
    dirty: bool,
    /// The icon the pointer is on (for the hover preview), and where the items lie AT REST (logical px from the island's left edge): a
    /// preview or a menu is anchored on the icon's rest centre, which does not move while the icons grow and shrink under the pointer
    /// (a preview opens 400 ms after the pointer came, when the bell is still easing in, and the pointer then goes into the preview, so
    /// the bell shrinks away).
    hover_ix: Option<usize>,
    /// The sound level the wheel last set for an app, drawn on its icon for a moment.
    vol_hud: Option<VolHud>,
    /// The part of a notch the wheel has turned so far, and the app it was turned over (a fine wheel gives parts of a notch).
    vol_rest: (String, f32),
    /// Counts the showings of a level: the timer that ends one ends only its own.
    vol_serial: u64,
    rest_items: Vec<(f32, f32)>,
    /// What the minimize targets were last told for (see `tell_min_targets`): the glass's place, the unit and whether the dock is
    /// away; `None` asks for a telling.
    min_told: Option<(i32, i32, i32, u32, bool, bool)>,
    /// The glass and the icons' boxes as they were drawn last (dock units, the window's coordinates): what a right click is told
    /// "empty glass" or "an icon" by, and where an edge click is routed.
    last_glass: [f32; 4],
    last_icons: Vec<super::empty::IconBox>,
    /// Inward coordinate of the window edge the dock stands at (the item hit regions end here).
    last_edge: f32,
    edge_pressed_ix: Option<usize>,
    /// What the icons do after a click: the bounce of a start with its pulsing mark, the pulse of a window brought forward, the dip of a
    /// minimise, the shake of a failed start (`feedback.rs`).
    feedback: feedback::Feedback,
    /// Per item: the identity its feedback is kept under (`feedback::key_of`; empty for the separator and the places). Worked out when
    /// the items change.
    feel_keys: Vec<String>,
    /// The task list as the last refresh saw it, with the window in front: what the island is rebuilt from at once when a drop changes
    /// the order.
    last_groups: Vec<(String, Vec<Task>)>,
    /// The Settings › Dock choices the items were last shaped with (see `model::shape`).
    last_shape: Option<(bool, bool, bool, String, bool, bool)>,
    /// The keys of every running app, on whichever monitor (this island may show only its own monitor's): what the recent apps
    /// leave out (`recent_apps::with_recents`).
    running_everywhere: Vec<String>,
    last_foreground: isize,
    /// The item a button went down on and where (window units): it becomes a drag when the pointer moves sideways far enough.
    press_at: Option<(usize, f32, f32)>,
    /// The drag in progress (`reorder.rs`).
    drag: Option<reorder::Drag>,
    /// After a drop: the slides that carry the icons into their final slots (by the new item index), until when (ms), and over how long.
    settle: Option<(Vec<reorder::Slide>, u64, u32)>,
    /// The mouse-up that ends a drag also ends a "click" on the icon it was let go over: that click is not one.
    swallow_click: bool,
    /// The right button that cancelled a drag is not a request for a menu (see `reorder::RightGuard`).
    right: reorder::RightGuard,
    /// Every slot as it was drawn last (x, width; the window's units): what a drag measures the pointer against.
    last_slots: Vec<(f32, f32)>,
    /// The look at Escape and the buttons while an icon is in the hand.
    drag_watch: Option<gpui::Task<()>>,
    /// The icon in the hand as a picture under the pointer, while the pointer is off this island (on its way to the left one): the
    /// island cannot draw outside its own window (`rf_win::dock::ghost`).
    ghost: Option<rf_win::dock::ghost::Ghost>,
    /// The apps (keys) that have a window asking for attention: their icon carries a dot (`rf_win::dock::attention`).
    wanting: Vec<String>,
    /// `iconwatch::generation` of each lone window when its app's icon was last asked for.
    icon_seen: std::collections::HashMap<isize, u64>,
    /// The apps with a badge on one of their windows (`rf_win::dock::badges`), each with its pictures.
    badges: Vec<BadgePics>,
    /// With the pinned apps that are not running in the left island (`Settings::dock_pins_left`): those apps, with their icon's key and
    /// sources. This dock's middle island holds them and loads their pictures; its left island draws them (`left.rs`).
    left_pins: Vec<(rf_win::dock::DockApp, String, Vec<IconSource>)>,
}

impl MiddleIsland {
    pub fn new(glass: Rc<RefCell<IslandGlass>>, mon: MonId, cx: &mut Context<Self>) -> Self {
        // task windows opening, closing or being activated: ask for a refresh. The watch itself is the process's one (`task_feed.rs`): a
        // dock on every monitor does not watch the windows once for each.
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
        super::task_feed::subscribe(tx);
        cx.spawn(async move |this, cx| {
            use futures::StreamExt;
            while rx.next().await.is_some() {
                if this.update(cx, |me, cx| me.refresh(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        // the taskbar's pins: read now and then again, off the UI thread - by the home dock's island only, which hands the list to the
        // islands of the other docks (the list is the same on every monitor and is read once)
        let (pins, pins_loaded) = if mon.is_home() {
            cx.spawn(async move |this, cx| {
                loop {
                    let (pins, left) = cx.background_executor().spawn(async { (super::own_pins::effective_pins(), super::own_pins::left_launchers()) }).await;
                    let alive = this.update(cx, |me, cx| me.take_pins(pins, left, cx));
                    if alive.is_err() {
                        break;
                    }
                    cx.background_executor().timer(PINS_EVERY).await;
                }
            })
            .detach();
            (Vec::new(), false)
        } else {
            // (a dock opened later starts with the list the home dock has)
            host::middle_island_on(MonId::HOME, cx).map(|home| home.read(cx).pins_shared()).unwrap_or_default()
        };
        let left_own = if mon.is_home() { Vec::new() } else { host::middle_island_on(MonId::HOME, cx).map(|home| home.read(cx).left_own.clone()).unwrap_or_default() };
        let mut me = MiddleIsland {
            glass,
            mon,
            pins,
            pins_loaded,
            left_own,
            items: Vec::new(),
            slots: Vec::new(),
            icon_srcs: Vec::new(),
            bin_again: false,
            icons: IconCache::default(),
            levels: LevelStore::default(),
            // (the dock is not in the host's list yet while its islands are made: a secondary dock's unit is asked for at its first load)
            icon_scale: if mon.is_home() { host::env_on(mon, cx).unit() } else { 0.0 },
            levels_peak: 0.0,
            icon_gen: 0,
            pointer_x: None,
            bell_x: None,
            drag_over: false,
            drag_raise: None,
            presence: Presence::new(plan::hover_duration(crate::settings::animations())),
            t0: Instant::now(),
            reported: 0.0,
            frozen: None,
            pressed_ix: None,
            seen_order: Vec::new(),
            refreshing: false,
            dirty: false,
            hover_ix: None,
            vol_hud: None,
            vol_rest: (String::new(), 0.0),
            vol_serial: 0,
            rest_items: Vec::new(),
            min_told: None,
            last_glass: [0.0; 4],
            last_icons: Vec::new(),
            last_edge: 0.0,
            edge_pressed_ix: None,
            feedback: feedback::Feedback::default(),
            feel_keys: Vec::new(),
            last_groups: Vec::new(),
            last_shape: None,
            running_everywhere: Vec::new(),
            last_foreground: 0,
            press_at: None,
            drag: None,
            settle: None,
            swallow_click: false,
            right: reorder::RightGuard::default(),
            last_slots: Vec::new(),
            drag_watch: None,
            ghost: None,
            wanting: Vec::new(),
            icon_seen: std::collections::HashMap::new(),
            badges: Vec::new(),
            left_pins: Vec::new(),
        };
        // (the app menu tells it when the dock's own pin list changed)
        super::own_pins::register(cx.entity().downgrade(), cx);
        // the island's shape follows Settings › Dock (places, ignored apps, the line) at once, not at the next change of the windows
        cx.observe_global::<Settings>(|me: &mut Self, cx| {
            let shape = cx.try_global::<Settings>().map(|s| (s.dock_hide_recycle_bin, s.dock_hide_downloads, s.dock_running_divider, s.dock_ignored_apps.clone(), s.dock_show_task_manager, s.dock_recent_apps));
            if shape != me.last_shape {
                me.last_shape = shape;
                let (groups, foreground) = (me.last_groups.clone(), me.last_foreground);
                me.apply(groups, foreground, cx);
            }
        })
        .detach();
        // the Recycle Bin filled or emptied (issue 887): only the bin's icon is asked for again, and its old picture stays until then
        cx.observe_global::<super::bin_feed::BinState>(|me: &mut Self, cx| {
            if me.icons.mark_stale_key(&super::bin_feed::icon_key()) {
                me.load_icons(cx);
            } else {
                me.bin_again = true;
            }
        })
        .detach();
        // until the first refresh is done the dock shows the unhidden places so a hidden one does not flash at start-up
        let mut initial = model::merge(&[], Vec::new(), 0);
        if let Some(s) = cx.try_global::<Settings>() {
            let hidden = model::HiddenPlaces { recycle_bin: s.dock_hide_recycle_bin, downloads: s.dock_hide_downloads };
            initial = model::shape(initial, hidden, &s.dock_ignored_apps, s.dock_running_divider, s.dock_show_task_manager);
        }
        me.items = initial;
        me.feel_keys = feel_keys(&me.items);
        me.slots = model::slots(&me.items);
        me.icon_srcs = icon_sources(&me.items);
        me.reported = me.width();
        me
    }

    fn now_ms(&self) -> u64 {
        self.t0.elapsed().as_millis() as u64
    }

    /// The island's width at rest (logical px).
    pub fn width(&self) -> f32 {
        if super::thin::window_titles() {
            return plan::task_width_at_rest(&self.slots, &self.running_flags());
        }
        plan::middle_width_at_rest(icon_count(&self.slots), self.slots.iter().filter(|s| **s == Slot::Separator).count())
    }

    /// Which slots hold a running app (the items and the slots go together, a separator for a separator).
    fn running_flags(&self) -> Vec<bool> {
        self.items.iter().map(|it| matches!(it, DockItem::App(a) if a.running())).collect()
    }

    /// Looks at the running windows again and rebuilds the items. The windows are listed on a worker thread; several requests that
    /// come close together run as one more round.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.refreshing {
            self.dirty = true;
            return;
        }
        self.refreshing = true;
        cx.spawn(async move |this, cx| {
            loop {
                // which apps this monitor's dock shows (every app, unless apps are shown where their windows are: then only the windows
                // on this monitor count, and the question is asked here, off the UI thread, of each window)
                let (rule, this_monitor, shared, recent) = this
                    .update(cx, |me, cx| {
                        let (rule, monitor) = host::apps_rule(me.mon, cx);
                        (rule, monitor, host::dock_count(cx) > 1, cx.try_global::<Settings>().is_some_and(|s| s.dock_recent_apps))
                    })
                    .unwrap_or((rf_win::dock::monitors::AppsWhere::Everywhere, 0, false, false));
                // the windows of a packaged app are given their process's package id first, so they meet the app's pin; the listing is the
                // docks' one (`task_feed.rs`), this island only applies its own monitor's rule to it
                let (groups, everywhere) = cx
                    .background_executor()
                    .spawn(async move {
                        let groups = super::task_feed::running_groups(shared);
                        // the recent apps: their file is read here the first time, and every running app's key is kept before this
                        // monitor's rule leaves some out (an app running on another dock is not a recent one)
                        let everywhere: Vec<String> = if recent {
                            super::recent_apps::ensure_loaded();
                            groups.iter().map(|(key, _)| key.clone()).collect()
                        } else {
                            Vec::new()
                        };
                        (rf_win::dock::monitors::filter_groups(rule, this_monitor, groups, |t: &Task| rf_win::dock::monitors::monitor_of_window(t.hwnd)), everywhere)
                    })
                    .await;
                let foreground = rf_win::dock::foreground_root();
                let again = this.update(cx, |me, cx| {
                    me.running_everywhere = everywhere;
                    me.apply(groups, foreground, cx);
                    let again = me.dirty;
                    me.dirty = false;
                    me.refreshing = again;
                    again
                });
                if !matches!(again, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn apply(&mut self, groups: Vec<(String, Vec<Task>)>, foreground: isize, cx: &mut Context<Self>) {
        // (kept so that a drop can rebuild the island at once, see `commit_drop`)
        self.last_groups.clone_from(&groups);
        self.last_foreground = foreground;
        // (the task list comes in Z order; the island's order must not follow the clicks)
        let groups = model::keep_order(&mut self.seen_order, groups);
        let (pins_left, pins_main_only) = cx.try_global::<Settings>().map_or((false, false), |s| (s.dock_pins_left, s.dock_pins_main_only));
        // The left island's own launchers (apps dropped on it) are merged in front as pins of their own, so that each takes its
        // running windows by the pins' rules, and are then taken out again: running or not they stand on the left island and are not
        // this island's. Not on another monitor's dock while the pins are the main dock's only (`dock_pins_main_only`): there their
        // windows show as any running app's.
        let own_n = if !self.mon.is_home() && pins_main_only { 0 } else { self.left_own.len() };
        let (mut items, mut left) = if own_n == 0 {
            (model::merge(&self.pins, groups, foreground), Vec::new())
        } else {
            let all: Vec<PinnedApp> = self.left_own.iter().chain(&self.pins).cloned().collect();
            split_own_left(model::merge(&all, groups, foreground), own_n)
        };
        // what the user left out of the island or wants a line in (Settings › Dock)
        if let Some(s) = cx.try_global::<Settings>() {
            let hidden = model::HiddenPlaces { recycle_bin: s.dock_hide_recycle_bin, downloads: s.dock_hide_downloads };
            items = model::shape(items, hidden, &s.dock_ignored_apps, s.dock_running_divider, s.dock_show_task_manager);
        }
        // the apps used last that are neither pinned nor running, behind a line of their own (Settings › Dock, off by default)
        if cx.try_global::<Settings>().is_some_and(|s| s.dock_recent_apps) {
            items = super::recent_apps::with_recents(items, &self.running_everywhere, cx);
        }
        // the pinned apps that are not running go to the left island when the setting says so, on every dock (issue 3072: the other
        // docks kept them in the middle island, so the setting worked on the main monitor only)
        // On the other monitors' docks they are dropped instead when `dock_pins_main_only` is on (issue 1644).
        // (an app that stands on the left island is not offered a second time as a recent one)
        if !left.is_empty() {
            items.retain(|i| !matches!(i, DockItem::App(a) if !a.pinned && !a.running() && left.iter().any(|l| l.key == a.key || l.launch == a.launch)));
        }
        left.extend(split_idle_pins(&mut items, self.mon.is_home(), pins_left, pins_main_only));
        self.set_left_pins(left, cx);
        let wanting = wanting_attention(&items);
        let attention_changed = wanting != self.wanting;
        if attention_changed {
            let bounce = cx.try_global::<Settings>().is_some_and(|s| s.dock_attention_bounce) && crate::settings::animations();
            let before = wanting_feel_keys(&self.items, &self.wanting);
            let after = wanting_feel_keys(&items, &wanting);
            self.feedback.attention(&before, &after, self.now_ms(), bounce);
        }
        self.wanting = wanting;
        let badges_changed = self.take_badges(&items, cx);
        if self.take_window_icons(&items) && items == self.items {
            self.load_icons(cx);
        }
        if (attention_changed || badges_changed) && items == self.items {
            cx.notify();
            return;
        }
        if items == self.items {
            // Most task-list events change nothing the island shows (a window that only moved, was shown again, took the focus within
            // the same app: 26 of 28 refreshes in a minute of ordinary use). Every `notify` asks for a frame, and a frame keeps the
            // vsync thread following the display for a second, so repainting for nothing means dozens of wake-ups a second in a
            // process that should be idle. `DockItem` holds everything the island draws (windows, which one is in front), so equal
            // items are an equal picture. Only a new display scale still needs the icons asked for again.
            if self.scale_changed(cx) {
                self.load_icons(cx);
                cx.notify();
            }
            return;
        }
        // the same apps in the same places (another window came to the front, a pin was read again from its own copy): an icon in the hand,
        // the slides after a drop and a press stay as they are; apps that came or went change the indices they go by
        let same_shape = items.len() == self.items.len() && items.iter().zip(&self.items).all(|(a, b)| item_name(a) == item_name(b));
        self.items = items;
        // (other windows, or the same ones under other icons)
        self.min_told = None;
        if !same_shape {
            // (an icon in the hand is put down where it was)
            if self.drag.take().is_some() {
                self.drag_watch = None;
                self.frozen = None;
            }
            self.settle = None;
            self.press_at = None;
        }
        self.feel_keys = feel_keys(&self.items);
        // an app that has a window now is no longer starting
        if self.feedback.has_pending_start() {
            for (item, key) in self.items.iter().zip(&self.feel_keys) {
                if matches!(item, DockItem::App(a) if a.running()) {
                    self.feedback.window_seen(key);
                }
            }
        }
        self.slots = model::slots(&self.items);
        let icon_srcs = icon_sources(&self.items);
        // An app whose chain changed what the icon can come from (a lone window became a group, a pin's picture gave way to the
        // running program) is asked for again. The key is the app's own and does not change with that, so the change is noticed here;
        // the old picture stays on show until the new one arrives (the icon cache keeps a stale picture).
        let shapes: std::collections::HashMap<&str, (Option<&IconSource>, usize, isize)> =
            self.icon_srcs.iter().flatten().map(|(k, s)| (k.as_str(), icon_shape(s))).collect();
        for (key, srcs) in icon_srcs.iter().flatten() {
            if shapes.get(key.as_str()).is_some_and(|shape| *shape != icon_shape(srcs)) {
                super::icons::forget_shared(key);
                self.icons.mark_stale_key(key);
            }
        }
        self.icon_srcs = icon_srcs;
        self.prune_icons(cx);
        self.load_icons(cx);
        let w = self.width();
        if (w - self.reported).abs() > 0.5 {
            self.reported = w;
            super::host::set_width(self.mon, Kind::Middle, w, cx);
        }
        cx.notify();
    }

    /// The dock unit (the display scale times the dock's size) is not the one the cached icons were asked for. Not while the Dock page's
    /// size slider is being dragged: the icons are asked for once, at the size the drag ends at (`Step::Icons`), and a task-list refresh
    /// in the middle of it must not ask the shell and the packages for every icon at a size that is gone by the time they arrive.
    fn scale_changed(&self, cx: &Context<Self>) -> bool {
        (host::env_on(self.mon, cx).unit() - self.icon_scale).abs() > 0.001 && !super::host::size_drag_active(cx)
    }

    /// The dock's size was changed in the settings: the icons are asked for again at the size the new unit draws them (the old pictures
    /// stay on show until they arrive, so nothing goes back to a letter), and the next frame is drawn at the new size.
    pub fn size_changed(&mut self, cx: &mut Context<Self>) {
        self.load_icons(cx);
        cx.notify();
    }

    /// The dock came back up or went away (auto-hide or a full-screen program): the minimize targets follow at once, without waiting
    /// for a frame the hidden island may never draw (issue 2759).
    pub fn visibility_changed(&mut self, cx: &mut Context<Self>) {
        self.min_told = None;
        self.tell_min_targets(0.0, &rf_win::dock::thin::Squeeze::at(0.0), false, cx);
    }

    /// Lets go of the icons of apps that are not in the dock any more once there are many (a long session sees many apps come and go):
    /// the sets are given back to the toolkit, the states forgotten. The icons of the items now in the dock are never touched.
    fn prune_icons(&mut self, cx: &mut Context<Self>) {
        let live: std::collections::HashSet<String> = self.icon_srcs.iter().flatten().map(|(k, _)| k.clone()).collect();
        let dropped = self.levels.prune(&live, icon_levels::LIMIT);
        if !dropped.is_empty() {
            self.icons.retain(|k| live.contains(k));
            icon_levels::retire(dropped, cx);
        }
    }

    /// Asks for every icon not yet asked for (and every one that failed a while ago), on worker threads.
    fn load_icons(&mut self, cx: &mut Context<Self>) {
        let env = host::env_on(self.mon, cx);
        let scale = env.unit();
        // the sizes the icons are kept at: the rest size, the peak of the magnification in force, the steps between
        let peak = cx.global::<Settings>().dock_magnify.strength().peak();
        if self.scale_changed(cx) || peak > self.levels_peak + 0.001 {
            // the bitmaps were made for another unit (the monitor's scale or the dock's size changed) or for a weaker magnification:
            // ask again for all of them, and keep drawing the old ones until the new arrive
            self.icon_scale = scale;
            self.levels_peak = peak;
            self.icon_gen = self.icon_gen.wrapping_add(1);
            self.icons.mark_stale();
        }
        let gen_now = self.icon_gen;
        let sizes = plan::icon_sizes_with_small(scale, self.levels_peak, env.scale);
        // (docks of several monitors ask for the same icons: with the same sizes they share one load, see `icons::load_levels_shared`)
        let shared = host::dock_count(cx) > 1;
        let mut wanted: Vec<(String, Vec<IconSource>)> = self.icon_srcs.iter().flatten().cloned().collect();
        // (the Recycle Bin, its state known: the picture of that state first, the shell's after it, see `recycle_bin_icon`)
        if let Some(full) = cx.try_global::<super::bin_feed::BinState>().and_then(|s| s.full) {
            let bin = super::bin_feed::icon_key();
            for (_, srcs) in wanted.iter_mut().filter(|(k, _)| *k == bin) {
                if let Some(own) = rf_win::dock::model::recycle_bin_icon(full) {
                    srcs.insert(0, own);
                }
            }
        }
        // (and the pictures of the pinned apps the left island shows)
        wanted.extend(self.left_pins.iter().map(|(_, key, srcs)| (key.clone(), srcs.clone())));
        for (key, src) in wanted {
            if !self.icons.start_loading(&key, Instant::now()) {
                continue;
            }
            let sizes = sizes.clone();
            cx.spawn(async move |this, cx| {
                let asked = src.clone();
                let ask_key = key.clone();
                let (made, kept) = cx.background_executor().spawn(async move { icons::load_levels_shared(&ask_key, &asked, &sizes, shared) }).await;
                let retry = this.update(cx, |me, cx| {
                    // a load asked for at a unit or a peak that is not the current one (the size changed meanwhile) is dropped: the ask
                    // at the new one is on its way
                    if me.icon_gen != gen_now {
                        return false;
                    }
                    let set = made.and_then(icons::to_levels);
                    let top = set.as_ref().map(|s| s.top().clone());
                    if let Some(set) = set
                        && let Some(old) = me.levels.insert(key.clone(), set)
                    {
                        icon_levels::retire(vec![old], cx);
                    }
                    let retry = me.icons.finish(&key, top, Instant::now());
                    if me.bin_again && key == super::bin_feed::icon_key() {
                        me.bin_again = false;
                        if me.icons.mark_stale_key(&key) {
                            me.load_icons(cx);
                        }
                    }
                    cx.notify();
                    // a picture for the left island's launchers: it draws again
                    if me.left_pins.iter().any(|(_, k, _)| *k == key)
                        && let Some(left) = host::left_island_on(me.mon, cx)
                    {
                        left.update(cx, |_, cx| cx.notify());
                    }
                    retry
                });
                if kept.is_some() {
                    // (the load stays for the other docks for a moment, then its pictures are freed)
                    cx.background_executor().timer(icons::SHARE_LINGER).await;
                }
                drop(kept);
                if matches!(retry, Ok(true)) {
                    // the shell may just not have been ready: look again after a while
                    cx.background_executor().timer(icons::RETRY_AFTER).await;
                    let _ = this.update(cx, |me, cx| me.load_icons(cx));
                }
            })
            .detach();
        }
    }

    /// The pointer is over the dock at `x`, logical px from the REST island's left edge: the bell follows it directly. `strength` is the
    /// setting; `button_down` whether a mouse button is held.
    fn pointer_moved(&mut self, x: f32, strength: magnify::Strength, button_down: bool, cx: &mut Context<Self>) {
        // a move with no button held ends a press whose release this view never saw (it happened outside the window)
        if !button_down && self.frozen.take().is_some() {
            cx.notify();
        }
        // With the magnification off nothing here changes what is drawn: no frame, no animation, no look at the animations setting.
        // A bell left in from before the setting changed still needs one frame at rest (issue 2431).
        if strength == magnify::Strength::Off {
            if self.presence.is_in() {
                self.presence.leave(self.now_ms());
                cx.notify();
            }
            return;
        }
        // The magnification was made stronger since the icons were asked for (the setting is read here, not watched): their biggest
        // pictures are too small for it, ask again (the old ones stay on show until the new arrive).
        if strength.peak() > self.levels_peak + 0.001 {
            self.load_icons(cx);
        }
        let now = self.now_ms();
        let entering = !self.presence.is_in();
        let delta = self.pointer_x.map_or(f32::INFINITY, |old| (old - x).abs());
        self.pointer_x = Some(x);
        if entering {
            // the setting is looked at when the bell starts, not on every mouse event (it is a system call)
            self.presence.set_duration(plan::hover_duration(crate::settings::animations()));
            self.presence.set_bounce(plan::lively_bounce(cx.try_global::<crate::settings::Settings>()), now);
            self.presence.enter(now);
        }
        // a hair of movement while the bell is settled is not worth a frame: the sizes would not differ by a pixel
        if move_needs_frame(strength, entering, delta, self.presence.settled(now)) {
            cx.notify();
        }
    }

    fn pointer_left(&mut self, cx: &mut Context<Self>) {
        // (an icon in the hand keeps the bell where it was held: the pointer is captured, and the drag ends with the button)
        if self.drag.is_some() {
            return;
        }
        self.frozen = None;
        if self.presence.is_in() {
            let now = self.now_ms();
            self.presence.set_duration(plan::hover_duration(crate::settings::animations()));
            self.presence.leave(now);
            cx.notify();
        }
    }

    /// A button went down on the dock: the icons stand still until it is up.
    fn pressed(&mut self) {
        let now = self.now_ms();
        self.frozen = self.bell_x.or(self.pointer_x).map(|x| (x, self.presence.value(now)));
    }

    /// A left button went down at `at` (the window's logical px), either on the empty glass or on an item-aligned strip at the screen edge.
    /// The second click on the empty glass shows the desktop; an edge strip is routed to its item. The icons stand still either way.
    fn pressed_at(&mut self, at: Point<Pixels>, clicks: usize, cx: &mut Context<Self>) {
        let raw_at = at;
        let at = if host::vertical(cx) { point(at.y, at.x) } else { at };
        let k = host::size_on(self.mon, cx);
        let point = (f32::from(at.x) / k, f32::from(at.y) / k);
        let edge_ix = super::empty::edge_owner(&self.last_icons, point, self.last_edge);
        self.edge_pressed_ix = edge_ix;
        if let Some(ix) = edge_ix {
            self.item_pressed(ix, raw_at, cx);
        } else if shows_desktop(clicks, self.last_glass, &self.last_icons, point) {
            // While HyperIsland has something (shown, or closed by the user), the double click on the island's empty glass is
            // HyperIsland's: it goes round what is there, closed included (user, 2026-12-13). With nothing there it shows the desktop,
            // as it always did (issue 1835).
            if super::hyperisland::takes_double_click(cx) {
                cx.defer(|cx| super::hyperisland::apply(super::hyperisland::Event::Cycle, cx));
            } else {
                crate::shell::keylayer::toggle_show_desktop();
            }
        }
        self.pressed();
    }

    /// The left button came up at `at` (the window's logical px; also when that is outside the window, where the pointer was captured). An
    /// icon in the hand is first moved to where the button came up, so that a release well outside the dock (the moves out there are not
    /// delivered) puts it back instead of dropping it at the last place it was seen.
    fn released_at(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        let at = if host::vertical(cx) { point(at.y, at.x) } else { at };
        let k = host::size_on(self.mon, cx);
        let point = (f32::from(at.x) / k, f32::from(at.y) / k);
        let edge_release = super::empty::edge_owner(&self.last_icons, point, self.last_edge);
        let edge_down = self.edge_pressed_ix.take().or_else(|| {
            edge_release.filter(|ix| self.press_at.is_some_and(|(pressed_ix, _, _)| pressed_ix == *ix))
        });
        let edge_click = edge_down.filter(|ix| super::empty::item_at_edge(&self.last_icons, point, self.last_edge) == Some(*ix));
        let now = self.now_ms();
        if let Some(d) = self.drag.as_mut() {
            d.moved(f32::from(at.x) / k, f32::from(at.y) / k, self.last_glass, &self.last_slots, now);
        }
        self.released(cx);
        if let Some(ix) = edge_click {
            self.click(ix, cx);
        }
    }

    fn released(&mut self, cx: &mut Context<Self>) {
        self.press_at = None;
        self.edge_pressed_ix = None;
        if self.drag.is_some() {
            self.end_drag(true, cx);
        }
        let was_pressed = self.pressed_ix.take().is_some();
        if self.frozen.take().is_some() || was_pressed {
            cx.notify();
        }
    }

    /// A button went down on the icon `ix`: it dips until the button is up (`released`).
    fn item_pressed(&mut self, ix: usize, at: Point<Pixels>, cx: &mut Context<Self>) {
        let at = if host::vertical(cx) { point(at.y, at.x) } else { at };
        let k = host::size_on(self.mon, cx);
        self.press_at = Some((ix, f32::from(at.x) / k, f32::from(at.y) / k));
        self.swallow_click = false;
        self.right.press(false);
        if self.pressed_ix != Some(ix) {
            self.pressed_ix = Some(ix);
            cx.notify();
        }
    }

    /// Reads the pins again now (the dock's own list was just changed from the app menu), off the UI thread. The home dock's island
    /// reads and hands the list to the others; asked of another island it does nothing.
    pub fn reload_pins(&mut self, cx: &mut Context<Self>) {
        if !self.mon.is_home() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let (pins, left) = cx.background_executor().spawn(async { (super::own_pins::effective_pins(), super::own_pins::left_launchers()) }).await;
            let _ = this.update(cx, |me, cx| me.take_pins(pins, left, cx));
        })
        .detach();
    }

    /// The pin list just read (by the home dock's island): shown, and handed to the islands of the other docks.
    fn take_pins(&mut self, pins: Vec<PinnedApp>, left: Vec<PinnedApp>, cx: &mut Context<Self>) {
        for (id, other) in host::middle_islands(cx) {
            if id != self.mon {
                let (list, own) = (pins.clone(), left.clone());
                other.update(cx, |o, cx| o.set_pins(list, own, cx));
            }
        }
        self.set_pins(pins, left, cx);
    }

    /// A new pin list: the island is rebuilt when it differs from the one it has (or it has none yet).
    fn set_pins(&mut self, pins: Vec<PinnedApp>, left: Vec<PinnedApp>, cx: &mut Context<Self>) {
        if !self.pins_loaded || self.pins != pins || self.left_own != left {
            self.pins = pins;
            self.left_own = left;
            self.pins_loaded = true;
            self.refresh(cx);
        }
    }

    /// The pin list and whether one was read yet: what an island opened later starts with.
    fn pins_shared(&self) -> (Vec<PinnedApp>, bool) {
        (self.pins.clone(), self.pins_loaded)
    }

    /// The icon of item `ix` for a picture `logical_px` wide in a window at the monitor's scale (the preview and the menu draw it at
    /// their own sizes), if it has been loaded: the kept picture nearest above that size, so it is not reduced by much.
    /// Reads the badges of the apps' windows and makes a picture of each new one; `true` when a badge came, changed or went. The
    /// pictures no longer drawn go back to the toolkit after this update (as the tray strip's do).
    fn take_badges(&mut self, items: &[DockItem], cx: &mut Context<Self>) -> bool {
        let mut next = Vec::new();
        for item in items {
            let DockItem::App(a) = item else { continue };
            let Some(b) = rf_win::dock::badges::of(&a.windows) else { continue };
            let kept = self.badges.iter().find(|p| p.key == a.key && p.generation == b.generation).map(|p| (p.src, p.images.clone()));
            if let Some((src, images)) = kept.or_else(|| badge_images(&b.picture)) {
                next.push(BadgePics { key: a.key.clone(), generation: b.generation, src, images });
            }
        }
        let same = next.len() == self.badges.len() && next.iter().zip(&self.badges).all(|(n, o)| n.key == o.key && n.generation == o.generation);
        let old = std::mem::replace(&mut self.badges, next);
        let retired: Vec<_> = old
            .into_iter()
            .flat_map(|p| p.images)
            .filter(|img| !self.badges.iter().any(|p| p.images.iter().any(|n| std::sync::Arc::ptr_eq(img, n))))
            .collect();
        if !retired.is_empty() {
            cx.defer(move |cx| {
                for img in retired {
                    cx.drop_image(img, None);
                }
            });
        }
        !same
    }

    /// Marks the icons of the apps whose lone window has another icon than the one that was read (a group is pictured after its app, see
    /// `iconload`); the old picture stays until the new one is there. Whether there are any.
    fn take_window_icons(&mut self, items: &[DockItem]) -> bool {
        let mut any = false;
        let mut seen = std::collections::HashMap::new();
        for item in items {
            let DockItem::App(a) = item else { continue };
            let [hwnd] = a.windows[..] else { continue };
            let (now, before) = (rf_win::dock::iconwatch::generation(hwnd), self.icon_seen.get(&hwnd).copied().unwrap_or(0));
            let mut known = now;
            if now != before {
                let key = format!("app:{}", a.key);
                super::icons::forget_shared(&key);
                if self.icons.mark_stale_key(&key) {
                    any = true;
                } else {
                    // (its first picture is still on its way: the next change of the list looks again)
                    known = before;
                }
            }
            seen.insert(hwnd, known);
        }
        self.icon_seen = seen;
        any
    }

    fn icon_for(&self, ix: usize, logical_px: f32, cx: &App) -> Option<std::sync::Arc<RenderImage>> {
        let (key, _) = self.icon_srcs.get(ix)?.as_ref()?;
        match self.levels.get(key) {
            Some(set) => Some(set.pick(logical_px * host::env_on(self.mon, cx).scale).clone()),
            None => self.icons.get(key),
        }
    }

    /// Tells the shell hook where each window of this island's apps goes when it is minimized: its app's icon at rest, on the screen
    /// (`rf_win::shellhost::shellhook::set_min_targets`: with no Explorer, Windows asks the shell for that place and animates the
    /// window to it). While the dock itself is away (auto-hide tucked, or a full-screen program in front) the icon it would fly to is
    /// not on screen, so the told place is empty: Windows drops the flight and fades the window there instead of flying it to a hidden
    /// icon, which reads as the animation being forgotten once the dock has hidden (issue 2759, the shell-mode twin of #1332).
    /// Called on every frame, it does work only when the windows, the layout at rest, the glass's place or that away state changed.
    fn tell_min_targets(&mut self, rest_width: f32, sq: &rf_win::dock::thin::Squeeze, compact: bool, cx: &App) {
        if compact && sq.grow > 0.0 && !sq.is_full() && self.min_told.is_some() {
            return;
        }
        let Some(mut glass) = host::visible_glass_rect_on(self.mon, Kind::Middle, cx) else { return };
        let edge = host::dock_edge(cx);
        glass = rf_win::dock::layout::edge_axes(glass, edge);
        let unit = host::env_on(self.mon, cx).unit();
        let thin = compact && sq.grow == 0.0;
        let away = host::dock_away_on(self.mon, cx);
        let now = (glass.left, glass.top, glass.bottom, unit.to_bits(), thin, away);
        if self.min_told == Some(now) {
            return;
        }
        self.min_told = Some(now);
        let compact_frame;
        let spans = if thin {
            compact_frame = sq.compact_frame(&Frame::at_rest(&self.rest_items, rest_width), &self.slots);
            glass.top = glass.bottom - rf_win::dock::layout::px(rf_win::dock::thin::THIN_HEIGHT, unit);
            &compact_frame.spans
        } else {
            &self.rest_items
        };
        let mut targets = Vec::new();
        if away {
            // no icon to fly to is on screen: an empty rectangle makes Windows drop the flight (see `dock::attention`)
            for item in &self.items {
                let DockItem::App(a) = item else { continue };
                targets.extend(a.windows.iter().map(|&h| (h, [0; 4])));
            }
        } else {
            for (item, &(x, w)) in self.items.iter().zip(spans) {
                let DockItem::App(a) = item else { continue };
                let (left, right) = min_target_span(glass.left, x, w, unit);
                let r = rf_win::dock::layout::edge_axes(rf_win::dock::layout::Rect::new(left, glass.top, right, glass.bottom), edge);
                targets.extend(a.windows.iter().map(|&h| (h, [r.left, r.top, r.right, r.bottom])));
            }
        }
        rf_win::shellhost::shellhook::set_min_targets(self.mon.0, targets);
    }

    /// The centre of item `ix`, device px in screen coordinates: the rest glass's left edge plus the anchor layout's distance from it.
    /// That layout is the rest one, except while a compact thin dock stays thin under the pointer, when it is the compact row the
    /// icon is drawn in (see `anchor_span`).
    fn icon_anchor_x(&self, ix: usize, cx: &App) -> Option<f32> {
        let compact_thin = !super::thin::window_titles()
            && cx.try_global::<Settings>().is_some_and(super::thin::compact_wanted)
            && super::thin::keep_thin_on_hover(self.mon, cx);
        let (x, w) = anchor_span(&self.rest_items, &self.slots, ix, compact_thin, super::thin::squeeze(self.mon, cx), self.width())?;
        let glass = host::visible_glass_rect_on(self.mon, Kind::Middle, cx)?;
        Some(screen_center_x(if host::vertical(cx) { glass.top } else { glass.left }, x, w, host::env_on(self.mon, cx).unit()))
    }

    /// The wheel was turned over item `ix`: a running app's own sound level goes a step up or down for each notch (issue 21: "control
    /// volume level per app by scrolling over app icon"), and the icon shows the level for a moment. The level is the app's own, the one
    /// Windows' volume mixer shows; the system's level is not touched. An app that has played nothing has no level: the icon says so and
    /// nothing is changed. The audio service is asked on a worker (`rf_win::appvolume`: a few milliseconds). With
    /// `dock_scroll_volume_overall` on, the wheel turns the system's overall volume instead, by the rule the volume symbol of the right
    /// island follows, and the icon shows the system's new level (issue 3604).
    fn item_scrolled(&mut self, ix: usize, ev: &ScrollEvent, cx: &mut Context<Self>) {
        if self.drag.is_some() {
            return;
        }
        let Some(DockItem::App(a)) = self.items.get(ix) else { return };
        let target = wheel_target(cx.try_global::<Settings>(), a.running());
        if target == WheelTarget::None {
            return;
        }
        let lines = match ev.delta {
            ScrollDelta::Lines(p) => if p.y != 0.0 { p.y } else { p.x },
            ScrollDelta::Pixels(p) => f32::from(p.y) / WHEEL_PX_PER_LINE,
            // (a wheel set to one screen at a time: a page is one notch)
        };
        if self.vol_rest.0 != a.key {
            self.vol_rest = (a.key.clone(), 0.0);
        }
        let notches = rf_win::appvolume::take_notches(&mut self.vol_rest.1, rf_win::appvolume::notches_of_lines(lines, rf_win::appvolume::wheel_lines()));
        if notches == 0 {
            return;
        }
        let key = a.key.clone();
        if target == WheelTarget::Overall {
            if let Some((volume, muted)) = super::right::turn_system_volume(notches) {
                self.volume_shown(key, Some(rf_win::appvolume::Level { volume, muted }), cx);
            }
            return;
        }
        let (key, mine) = (key, a.windows.clone());
        // every window that has an icon on a dock (all monitors'): a sound belongs to the NEAREST process with a window
        let mut all: Vec<isize> = self.last_groups.iter().flat_map(|(_, tasks)| tasks.iter().map(|t| t.hwnd)).collect();
        all.extend(self.items.iter().filter_map(|i| if let DockItem::App(a) = i { Some(a.windows.iter().copied()) } else { None }).flatten());
        cx.spawn(async move |this, cx| {
            let level = cx.background_executor().spawn(async move { rf_win::appvolume::nudge(&mine, &all, notches) }).await;
            let _ = this.update(cx, |me, cx| me.volume_shown(key, level, cx));
        })
        .detach();
    }

    /// A sound level (the app's own, or the system's with `dock_scroll_volume_overall`) was turned (or found to be none): its icon
    /// shows it until [`VOL_HUD_FOR`] after the last turn.
    fn volume_shown(&mut self, key: String, level: Option<rf_win::appvolume::Level>, cx: &mut Context<Self>) {
        self.vol_serial += 1;
        let serial = self.vol_serial;
        self.vol_hud = Some(VolHud { key, level, serial });
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(VOL_HUD_FOR).await;
            let _ = this.update(cx, |me, cx| {
                if me.vol_hud.as_ref().is_some_and(|h| h.serial == serial) {
                    me.vol_hud = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The pointer came onto item `ix` (`on`) or left it: a running app's icon is what a preview belongs to.
    fn item_hover(&mut self, ix: usize, on: bool, cx: &mut Context<Self>) {
        // (no preview opens over an icon in the hand)
        if self.drag.is_some() {
            return;
        }
        // (with "Highlight" the plate follows the pointer: the island is drawn again)
        if cx.global::<Settings>().dock_magnify.highlights() {
            cx.notify();
        }
        if on {
            self.hover_ix = Some(ix);
            let info = match (self.items.get(ix), self.icon_anchor_x(ix, cx)) {
                (Some(DockItem::App(a)), Some(anchor_x)) if a.running() => {
                    Some(hover_preview::IconInfo { app: a.clone(), icon: self.icon_for(ix, 48.0, cx), icon_small: self.icon_for(ix, 16.0, cx), anchor_x, glass: self.glass.clone() })
                }
                _ => None,
            };
            // (the preview is placed on the monitor of the dock the pointer is on; while a panel is open on another monitor's dock the
            // pop-ups belong to that one, and no preview opens here)
            let info = info.filter(|_| host::claim_active(self.mon, cx));
            // (nor while a panel is open: the pointer did not come to the icon, the layout moved it there; issue 570)
            let info = info.filter(|_| !super::panel::is_open(cx));
            hover_preview::icon_hover(info, cx);
        } else if self.hover_ix == Some(ix) {
            // (a leave that arrives after the next icon's enter is not news)
            self.hover_ix = None;
            hover_preview::icon_hover(None, cx);
        }
    }

    /// A right click on item `ix`: the app menu, for an app.
    fn right_click(&mut self, ix: usize, cx: &mut Context<Self>) {
        // (the right button that put an icon back is not a request for its menu; the row's handler, which comes next, uses the flag up)
        if self.right.icon_up() || self.drag.is_some() {
            return;
        }
        if !cx.global::<Settings>().dock_app_menu {
            return;
        }
        // the Recycle Bin's and Downloads' own menus (open, hide this icon, and restore/empty for the Recycle Bin; discussion 1439)
        if let (Some(DockItem::Place(place)), Some(anchor_x)) = (self.items.get(ix), self.icon_anchor_x(ix, cx)) {
            if !host::claim_active(self.mon, cx) {
                super::panel::close(rf_win::dock::panel::CloseCause::ClickOutside, cx);
                host::force_active(self.mon, cx);
            }
            let spot = match place {
                Place::RecycleBin => super::island_menu::Spot::RecycleBin,
                Place::Downloads => super::island_menu::Spot::Downloads,
                Place::TaskManager => super::island_menu::Spot::TaskManager,
            };
            super::island_menu::open(
                super::island_menu::MenuRequest {
                    kind: host::Kind::Middle,
                    spot,
                    mon: self.mon,
                    offered: Vec::new(),
                    tray: false,
                    anchor_x,
                    glass: self.glass.clone(),
                    ime: None,
                },
                cx,
            );
            return;
        }
        let (Some(DockItem::App(app)), Some(anchor_x)) = (self.items.get(ix), self.icon_anchor_x(ix, cx)) else { return };
        // (the menu is placed on the monitor of the dock it was asked on; a panel that is open on another monitor's dock is outside this
        // click and goes first, so the menu is not placed from that monitor's numbers)
        if !host::claim_active(self.mon, cx) {
            super::panel::close(rf_win::dock::panel::CloseCause::ClickOutside, cx);
            host::force_active(self.mon, cx);
        }
        app_menu::open(app_menu::MenuRequest { app: app.clone(), icon: self.icon_for(ix, 18.0, cx), anchor_x, glass: self.glass.clone() }, cx);
    }

    /// A right click anywhere in the dock's window at `at` (logical px of the window): on the empty glass - or anywhere on the island
    /// with Shift held - opens the dock's menu (`island_menu`: Task Manager, the dock's quick switches). Without Shift, a click on an
    /// icon (or its running mark) opens that app's menu.
    fn row_right_click(&mut self, at: Point<Pixels>, shift: bool, cx: &mut Context<Self>) {
        let at = if host::vertical(cx) { point(at.y, at.x) } else { at };
        if self.right.row_up() || self.drag.is_some() {
            return;
        }
        let open_glass = |me: &Self, cx: &mut App| {
            let Some((x, y)) = rf_win::dock::panel::cursor() else { return };
            let x = if host::vertical(cx) { y } else { x };
            super::island_menu::open(
                super::island_menu::MenuRequest {
                    kind: host::Kind::Middle,
                    spot: super::island_menu::Spot::Glass,
                    mon: me.mon,
                    offered: Vec::new(),
                    tray: false,
                    anchor_x: x as f32,
                    glass: me.glass.clone(),
                    ime: None,
                },
                cx,
            );
        };
        if shift {
            open_glass(self, cx);
            return;
        }
        let k = host::size_on(self.mon, cx);
        let point = (f32::from(at.x) / k, f32::from(at.y) / k);
        // the running mark under an icon is outside the icon's element (so the icon's own handler did not hear this click) but it is
        // the icon's: its menu
        if let Some(ix) = super::empty::mark_owner(&self.last_icons, point) {
            self.right_click(ix, cx);
        } else if super::empty::middle_is_empty(self.last_glass, &self.last_icons, point) {
            open_glass(self, cx);
        }
    }

    /// Files let go on an icon: an app opens them (`rf_win::dock::launch::open_files`), from a thread of their own; a running app the
    /// dock cannot start is given them through the program of its window. Anything else (a place) takes no files.
    /// Files are held over the icon `ix` (`over`) or have left it. Over a running app that is not in front, its window comes forward after
    /// `RAISE_WAIT_MS` there.
    fn drag_over_icon(&mut self, ix: usize, over: bool, cx: &mut Context<Self>) {
        const RAISE_WAIT_MS: u64 = 700;
        if !over {
            if self.drag_raise.as_ref().is_some_and(|(i, _)| *i == ix) {
                self.drag_raise = None;
            }
            return;
        }
        if self.drag_raise.as_ref().is_some_and(|(i, _)| *i == ix) {
            return;
        }
        let Some(DockItem::App(app)) = self.items.get(ix) else {
            self.drag_raise = None;
            return;
        };
        if app.windows.is_empty() {
            self.drag_raise = None;
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(RAISE_WAIT_MS)).await;
            let _ = this.update(cx, |me, cx| {
                // (still over it, and the files still in the hand)
                if !me.drag_raise.as_ref().is_some_and(|(i, _)| *i == ix) || !cx.has_active_drag() {
                    return;
                }
                let Some(DockItem::App(app)) = me.items.get(ix) else { return };
                let foreground = rf_win::dock::foreground_root();
                if let rf_win::dock::ClickAction::Raise(h) = model::click_action(&app.windows, foreground, rf_win::window::is_minimized(foreground)) {
                    std::thread::spawn(move || rf_win::dock::launch::activate(h));
                }
            });
        });
        self.drag_raise = Some((ix, task));
    }

    fn files_dropped(&mut self, ix: usize, files: Vec<std::path::PathBuf>, cx: &mut Context<Self>) {
        // (the drag is over: the magnification that followed it goes)
        if std::mem::take(&mut self.drag_over) {
            self.pointer_left(cx);
        }
        self.drag_raise = None;
        if files.is_empty() {
            return;
        }
        // files let go on the Recycle Bin go into it, as on Explorer's desktop and the macOS Dock (discussion 1287). Windows' own engine,
        // so its undo (Ctrl+Z in a file manager) and its prompts are the usual ones; off this thread, the engine can take a while.
        if let Some(DockItem::Place(Place::RecycleBin)) = self.items.get(ix) {
            std::thread::spawn(move || {
                if let Err(e) = rf_win::fileops::delete(&files, false) {
                    log::warn!("dock: the files dropped on the Recycle Bin could not be moved there: {e:#}");
                }
            });
            cx.notify();
            return;
        }
        let Some(DockItem::App(app)) = self.items.get(ix).cloned() else { return };
        let launch = app.launch.clone().or_else(|| {
            let exe = app.windows.first().and_then(|&w| rf_win::dock::launch::program_of_window(w))?;
            Some(rf_win::dock::Launch::Exe { path: exe, args: String::new() })
        });
        let Some(launch) = launch else { return };
        let name = app.name.clone();
        std::thread::spawn(move || {
            if let Err(e) = rf_win::dock::launch::open_files(&launch, &files) {
                log::warn!("dock: {name} could not open the dropped files: {e:#}");
            }
        });
        cx.notify();
    }

    /// The pinned apps that are not running, for the left island (`Settings::dock_pins_left`). When the list changed, their pictures are
    /// asked for and the left island takes its new width.
    fn set_left_pins(&mut self, apps: Vec<rf_win::dock::DockApp>, cx: &mut Context<Self>) {
        let same = apps.len() == self.left_pins.len() && apps.iter().zip(&self.left_pins).all(|(a, (b, _, _))| a == b);
        if same {
            return;
        }
        self.left_pins = apps
            .into_iter()
            .filter_map(|a| {
                let srcs = item_icons(&DockItem::App(a.clone()))?;
                let key = plan::icon_key(srcs.first()?);
                Some((a, key, srcs))
            })
            .collect();
        self.load_icons(cx);
        let n = self.left_pins.len();
        if let Some(left) = host::left_island_on(self.mon, cx) {
            left.update(cx, |l, cx| l.pins_changed(n, cx));
        }
    }

    /// The left island's launchers: each app with its picture at `px` (device px), when it has come.
    pub(super) fn left_pins(&self, px: f32) -> Vec<(rf_win::dock::DockApp, Option<std::sync::Arc<RenderImage>>)> {
        self.left_pins.iter().map(|(a, key, _)| (a.clone(), self.levels.get(key).map(|l| l.pick(px).clone()).or_else(|| self.icons.get(key)))).collect()
    }

    /// Win+1 .. Win+9 (issue 91): the `n`-th app of the island (pinned or running; the places and the separator do not count), as a
    /// click on its icon: it starts, comes to the front, or goes down when it is in front, as on Windows' taskbar.
    pub(super) fn open_app_number(&mut self, n: usize, cx: &mut Context<Self>) {
        if let Some(ix) = nth_app(&self.items, n) {
            self.click(ix, cx);
        }
    }

    fn click(&mut self, ix: usize, cx: &mut Context<Self>) {
        // (the button that let an icon go is not a click on it)
        if std::mem::take(&mut self.swallow_click) {
            return;
        }
        // (a click answers the question a preview asks: it goes)
        hover_preview::clicked(cx);
        match self.items.get(ix).cloned() {
            Some(DockItem::App(app)) => self.click_app(ix, app, cx),
            Some(DockItem::Place(p)) => super::actions::open_place(p),
            _ => {}
        }
    }

    /// A click on an app: what it does is `model::click_action`'s, how the icon answers is `feedback::answer`'s.
    fn click_app(&mut self, ix: usize, app: rf_win::dock::DockApp, cx: &mut Context<Self>) {
        let foreground = rf_win::dock::foreground_root();
        let action = model::click_action(&app.windows, foreground, rf_win::window::is_minimized(foreground));
        // (an app that is not running and cannot be started: nothing to do, as before)
        if action == rf_win::dock::ClickAction::Start && app.launch.is_none() {
            return;
        }
        let key = self.feel_keys.get(ix).cloned().unwrap_or_default();
        let (now, animate) = (self.now_ms(), crate::settings::animations());
        let answer = feedback::answer(action, self.feedback.start_clicked_ago(&key, now));
        self.feedback.click(&key, answer, now, animate);
        match answer {
            feedback::Answer::Start => {
                // the start tells how it went from its own thread; a failure shakes the icon
                let (tx, rx) = futures::channel::oneshot::channel::<Option<String>>();
                super::actions::click_app_reporting(&app, foreground, move |result| {
                    let _ = tx.send(result);
                });
                let failed = key.clone();
                cx.spawn(async move |this, cx| {
                    if let Ok(Some(text)) = rx.await {
                        let _ = this.update(cx, |me, cx| me.start_failed(&failed, &text, cx));
                    }
                })
                .detach();
                if !animate {
                    // (no frames are drawn for a steady mark: one repaint when the time is up takes it away)
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(Duration::from_millis(feedback::START_TIMEOUT_MS + 100)).await;
                        let _ = this.update(cx, |_, cx| cx.notify());
                    })
                    .detach();
                }
            }
            feedback::Answer::StillStarting => {}
            feedback::Answer::Raise | feedback::Answer::Minimize => super::actions::click_app(&app, foreground),
        }
        cx.notify();
    }

    /// The start of the app with this feedback identity failed: `text` is what the Start panel would say (`shellless`). The icon shakes.
    fn start_failed(&mut self, key: &str, text: &str, cx: &mut Context<Self>) {
        log::info!("dock: the start did not work: {text}");
        let (now, animate) = (self.now_ms(), crate::settings::animations());
        self.feedback.failed(key, now, animate);
        // (the red mark is steady: without frames, one repaint when its time is up takes it away)
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(feedback::FAILED_HOLD_MS + 100)).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        cx.notify();
    }

    // ---------------------------------------------------------------- dragging an icon to another place

    /// A mouse move while an icon may be picked up or is in the hand. True when the move was the drag's (the bell then stays where it was
    /// held).
    fn drag_pointer(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) -> bool {
        let k = host::size_on(self.mon, cx);
        let pos = if host::vertical(cx) { point(ev.position.y, ev.position.x) } else { ev.position };
        let (x, y) = (f32::from(pos.x) / k, f32::from(pos.y) / k);
        let left = ev.pressed_button == Some(MouseButton::Left);
        if self.drag.is_none() {
            let Some((ix, x0, _)) = self.press_at else { return false };
            if !left {
                self.press_at = None;
                return false;
            }
            if reorder::press_kind(x - x0) != reorder::Press::Drag {
                return false;
            }
            self.begin_drag(ix, x, cx);
            if self.drag.is_none() {
                return false;
            }
        }
        if !left {
            // the release happened where this view did not see it
            self.end_drag(false, cx);
            return true;
        }
        let now = self.now_ms();
        // the magnification follows the icon in the hand as it follows the pointer; it was held where the button went down
        let margin = host::insets_on(self.mon, Kind::Middle, cx).margins[if host::vertical(cx) { 1 } else { 0 }];
        let bx = (f32::from(pos.x) - margin) / k;
        let bell_moved = self.pointer_x.is_none_or(|old| (old - bx).abs() > 0.25);
        self.pointer_x = Some(bx);
        let slid = self.drag.as_mut().is_some_and(|d| d.moved(x, y, self.last_glass, &self.last_slots, now));
        if slid || bell_moved {
            cx.notify();
        }
        true
    }

    /// The icon `ix` is picked up with the pointer at `x`. An icon that cannot be moved (a place) stays a press.
    fn begin_drag(&mut self, ix: usize, x: f32, cx: &mut Context<Self>) {
        // "Simgeleri kilitle": the press stays a press
        if cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_lock_icons) {
            return;
        }
        let dur = if crate::settings::animations() { reorder::SLIDE_MS } else { 0 };
        let bounce = plan::lively_bounce(cx.try_global::<crate::settings::Settings>());
        let Some(drag) = reorder::Drag::begin(reorder::kinds(&self.items), ix, x, &self.last_slots, dur, bounce) else { return };
        self.drag = Some(drag);
        // (the bell no longer stays where the button went down: it follows the icon in the hand)
        self.frozen = None;
        self.settle = None;
        self.swallow_click = true;
        self.pressed_ix = None;
        // (no preview, and none to come)
        self.hover_ix = None;
        hover_preview::icon_hover(None, cx);
        self.watch_drag(cx);
        cx.notify();
    }

    /// While an icon is in the hand, Escape and a button that is no longer down are looked for: the dock's windows are never
    /// activated, so no key reaches them, and a release that happened where the view did not see it must not leave the icon in the hand.
    /// A button seen up for 80 ms is the lost release (a shorter while may be the release whose message is just in the queue). The
    /// look is taken every 16 ms, a frame, because the same tick moves the picture that follows the pointer off the island.
    fn watch_drag(&mut self, cx: &mut Context<Self>) {
        self.drag_watch = Some(cx.spawn(async move |this, cx| {
            let mut up = 0u32;
            loop {
                cx.background_executor().timer(Duration::from_millis(16)).await;
                let go = this.update(cx, |me, cx| {
                    if me.drag.is_none() {
                        return false;
                    }
                    up = if rf_win::dock::panel::any_button_down() { 0 } else { up + 1 };
                    if rf_win::dock::dragkeys::escape_down() || up >= 5 {
                        me.end_drag(false, cx);
                        return false;
                    }
                    me.carry_picture(cx);
                    true
                });
                if !matches!(go, Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// The icon in the hand follows the pointer as a picture of its own once the pointer is off this island's glass, and is taken
    /// away when it comes back (the island draws the icon itself there).
    fn carry_picture(&mut self, cx: &mut Context<Self>) {
        let Some(ix) = self.drag.as_ref().map(|d| d.ix) else {
            self.ghost = None;
            return;
        };
        let Some(at) = rf_win::dock::panel::cursor() else { return };
        // An app in the hand can also go to the left island, as one of its launchers (`end_drag`): that island is outlined for as
        // long as the app is held, and lit when the pointer is over it. (This island shows the place itself: the icons make room.)
        let takes = matches!(self.items.get(ix), Some(DockItem::App(_)));
        super::drop_hint::show(super::drop_hint::Hint::Off, super::drop_hint::hint(takes, super::left::at_screen(Some(at), cx)), cx);
        let on_island = host::visible_glass_rect_on(self.mon, host::Kind::Middle, cx).is_some_and(|r| r.contains(at.0, at.1));
        if on_island {
            self.ghost = None;
        } else if let Some(g) = &self.ghost {
            g.move_to(at);
        } else if let Some(img) = self.icon_for(ix, ICON_REST, cx) {
            let size = img.size(0);
            self.ghost = img.as_bytes(0).and_then(|px| rf_win::dock::ghost::Ghost::show(px, size.width.0 as u32, size.height.0 as u32, at));
        }
    }

    /// The icon is let go (`commit`), or put back (Escape, the right button, a lost release, an end that is not a drop).
    fn end_drag(&mut self, commit: bool, cx: &mut Context<Self>) {
        self.drag_watch = None;
        self.ghost = None;
        let Some(drag) = self.drag.take() else { return };
        super::drop_hint::clear(cx);
        let now = self.now_ms();
        let pointer = drag.pointer();
        // Let go over the left island: the app becomes one of that island's own launchers and leaves this one (the islands are
        // rebuilt when the pin file is written). Nothing is reordered here: the icon goes back to its slot until then.
        let to_left = (commit && super::left::at_screen(rf_win::dock::panel::cursor(), cx)).then(|| self.items.get(drag.ix).cloned()).flatten();
        let done = drag.finish(commit && to_left.is_none(), &self.last_slots, now);
        if let Some(DockItem::App(app)) = to_left {
            super::own_pins::pin_left_app(app, cx);
        } else if done.drop != Landing::Nothing {
            self.commit_drop(done.drop, cx);
        }
        // the icons play out their slides into the places they end in (arrive at once with animations off); after the drop, whose
        // rebuild of the island clears any slides of the old indices
        if done.dur > 0 && done.slides.iter().any(|s| s.from != 0.0) {
            self.settle = Some((done.slides, now + u64::from(done.dur), done.dur));
        }
        // The pointer was captured while the icon was in the hand and the dock's leave event was held back (`pointer_left`): if it is not
        // on the dock any more now, the bell goes out here, or the icons would stay grown around a pointer that is gone.
        if pointer.is_some_and(|(x, y)| reorder::off_island(x, y, self.last_glass)) {
            self.pointer_left(cx);
        }
        cx.notify();
    }

    /// A drop changed the order: the model is changed here and now (so that nothing flickers back while the file is written), the island is
    /// rebuilt from the task list it last saw, and the pin file is written on a worker thread.
    fn commit_drop(&mut self, landing: Landing, cx: &mut Context<Self>) {
        // (what the pin file is told, worked out from the pins as they were: their names are what it checks its own list against)
        let before: Vec<String> = self.pins.iter().map(|p| p.name.clone()).collect();
        let placed = reorder::placed(landing, &self.items, &self.pins);
        if !reorder::apply_landing(landing, &self.items, &mut self.pins, &mut self.seen_order) {
            return;
        }
        let groups = self.last_groups.clone();
        let foreground = self.last_foreground;
        self.apply(groups, foreground, cx);
        // The order of the running apps is the island's own and lasts for the session (as it always did): only a change of the pins is
        // written, so a drop among the running apps asks the shell and the disk for nothing.
        if let Some(placed) = placed {
            super::own_pins::set_order(placed, before, cx);
        }
    }

    /// The right button went down: it puts an icon in the hand back.
    fn right_down(&mut self, cx: &mut Context<Self>) {
        // (every right press sets the guard afresh, so a release that never came to the dock cannot swallow a later click)
        let carrying = self.drag.is_some();
        self.right.press(carrying);
        if carrying {
            self.end_drag(false, cx);
        }
    }

    fn middle_click(&mut self, ix: usize) {
        if let Some(DockItem::App(app)) = self.items.get(ix) {
            super::actions::middle_click_app(app);
        }
    }
}

/// The screen x (device px) of the centre of an item that lies at `x`, `w` wide (dock units from the rest island's left edge), given the
/// rest glass's left edge on the screen (`glass_left`, device px) and the device px per dock unit.
fn screen_center_x(glass_left: i32, x: f32, w: f32, unit: f32) -> f32 {
    glass_left as f32 + (x + w / 2.0) * unit
}

/// The span a pop-up is anchored on for item `ix`: its rest span, or its compact span while a compact thin dock stays thin under the
/// pointer. The compact row contracts around the island's centre, so every icon but the middle one is drawn nearer the centre than
/// its rest place; a preview anchored on the rest centre stood to the left of a left hand icon (issue 4050). A dock that grows under
/// the pointer keeps the rest span: by the time the preview opens, the icon stands there again.
fn anchor_span(rest: &[(f32, f32)], slots: &[Slot], ix: usize, compact_thin: bool, sq: rf_win::dock::thin::Squeeze, rest_width: f32) -> Option<(f32, f32)> {
    if compact_thin && !sq.is_full() {
        sq.compact_frame(&Frame::at_rest(rest, rest_width), slots).spans.get(ix).copied()
    } else {
        rest.get(ix).copied()
    }
}

/// The left and right edge on the screen (device px) of an item that stands `x` from the glass's left edge and is `w` wide at rest.
fn min_target_span(glass_left: i32, x: f32, w: f32, unit: f32) -> (i32, i32) {
    ((glass_left as f32 + x * unit).round() as i32, (glass_left as f32 + (x + w) * unit).round() as i32)
}

/// Whether a pointer move over the dock is worth a frame: never with the magnification off; always when the bell starts or is still
/// moving; otherwise only when the pointer moved by `MIN_MOVE` (logical px) or more.
fn move_needs_frame(strength: magnify::Strength, entering: bool, delta: f32, settled: bool) -> bool {
    strength != magnify::Strength::Off && (entering || !settled || delta >= MIN_MOVE)
}

fn icon_count(slots: &[Slot]) -> usize {
    slots.iter().filter(|s| **s == Slot::Icon).count()
}

/// Where an item's icon can come from, best first: an app's own, then what its windows have set themselves, then its package's logo;
/// a place's own. Only when none gives a picture does the island draw the app's letter.
fn item_icons(item: &DockItem) -> Option<Vec<IconSource>> {
    match item {
        DockItem::App(a) => Some(a.icon_chain()),
        DockItem::Place(p) => Some(vec![p.icon_source()]),
        DockItem::Separator => None,
    }
}

/// The icon key and sources of every item, in the items' order. Worked out when the items change: the Downloads folder's place is a
/// call to the shell, and a key is a string, neither of which belongs in a frame. An app's key is the app's own: two apps can share
/// their first source and still show different pictures - every WeChat mini program sets its own logo on a window of the same runtime
/// - and a key per app keeps one applet's picture out of another's. (Before, the key was the first source, which the loader could
/// then leave for a window's icon: every mini program, and every page of the same engine, shared one cached picture.) A place's key
/// is that of its first source.
fn icon_sources(items: &[DockItem]) -> Vec<Option<(String, Vec<IconSource>)>> {
    items
        .iter()
        .map(|i| match i {
            DockItem::App(a) => Some((format!("app:{}", a.key), a.icon_chain())),
            _ => item_icons(i).and_then(|srcs| srcs.first().map(|first| (plan::icon_key(first), srcs.clone()))),
        })
        .collect()
}

/// What a chain's icon can depend on, apart from the cache key: the source it starts with and the windows that can supply one. A group
/// of several windows is pictured after the app whatever its order; a lone window may bring its own. Pure.
fn icon_shape(srcs: &[IconSource]) -> (Option<&IconSource>, usize, isize) {
    let windows: Vec<isize> = srcs.iter().filter_map(|s| match s {
        IconSource::Window(h) => Some(*h),
        _ => None,
    })
    .collect();
    match windows.as_slice() {
        [one] => (srcs.first(), 1, *one),
        [] => (srcs.first(), 0, 0),
        _ => (srcs.first(), 2, 0),
    }
}

/// The identity every item's feedback is kept under (empty for the separator and the places), in the items' order.
fn feel_keys(items: &[DockItem]) -> Vec<String> {
    items.iter().map(|i| if let DockItem::App(a) = i { feedback::key_of(a) } else { String::new() }).collect()
}

/// The name a placeholder takes its letter from.
fn item_name(item: &DockItem) -> String {
    match item {
        DockItem::App(a) => a.name.clone(),
        DockItem::Place(Place::RecycleBin) => t!("Geri dönüşüm kutusu").to_string(),
        DockItem::Place(Place::Downloads) => t!("İndirilenler").to_string(),
        DockItem::Place(Place::TaskManager) => t!("Görev Yöneticisi").to_string(),
        DockItem::Separator => String::new(),
    }
}

/// The title on a task button of the One bar with window titles: the foreground (or most recently used)
/// window's own title (e.g. `"notes.rs - Visual Studio Code"`), appending `" - <App>"` when the window title does not
/// already include the app name, and falling back to the app name when no window title is available.
fn task_button_title(item: &DockItem, groups: &[(String, Vec<Task>)], foreground: isize) -> String {
    let DockItem::App(a) = item else { return item_name(item) };
    if !a.running() {
        return a.name.clone();
    }
    let tasks: Option<&[Task]> = groups
        .iter()
        .find(|(k, ts)| k == &a.key || ts.iter().any(|t| a.windows.contains(&t.hwnd)))
        .map(|(_, ts)| ts.as_slice());
    let win_title = tasks.and_then(|ts| {
        let fg = ts.iter().find(|t| t.hwnd == foreground && !t.title.trim().is_empty());
        fg.or_else(|| {
            a.windows
                .iter()
                .find_map(|h| ts.iter().find(|t| t.hwnd == *h && !t.title.trim().is_empty()))
        })
        .or_else(|| ts.iter().find(|t| !t.title.trim().is_empty()))
        .map(|t| t.title.trim())
    });
    format_task_title(win_title, &a.name)
}

fn format_task_title(win_title: Option<&str>, app_name: &str) -> String {
    let Some(wt) = win_title.map(str::trim).filter(|s| !s.is_empty()) else {
        return app_name.to_string();
    };
    let app = app_name.trim();
    if app.is_empty() || wt.to_lowercase().contains(&app.to_lowercase()) {
        wt.to_string()
    } else {
        format!("{wt} - {app}")
    }
}

/// How one item is drawn in a frame (dock units, the window's coordinates): where its cell is, and how its picture is posed in it.
#[derive(Clone, Copy)]
struct Draw {
    x: f32,
    w: f32,
    /// The icon in the hand.
    held: bool,
    /// The picture's shift sideways, raise, growth (a fraction of the width) and opacity.
    dx: f32,
    up: f32,
    grow: f32,
    opacity: f32,
    /// The starting mark's phase, if the app is being started; whether the red mark of a failed start is shown.
    mark: Option<f32>,
    failed: bool,
}

impl Render for MiddleIsland {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // (an island places its clicks, its magnification and its region from its left edge: it is not mirrored for a right-to-left
        // language, as a dock reads the same both ways; `i18n::set`)
        window.keep_left_to_right(true);
        let env = host::env_on(self.mon, cx);
        let mon = self.mon;
        let vertical = host::vertical(cx);
        // the One bar with window titles: a row of task buttons in the thin bar, which does not grow (thin.rs)
        let titles = super::thin::window_titles();
        let physical = |b: [f32; 4]| if vertical { [b[1], b[0], b[3], b[2]] } else { b };
        // the dock's size factor: the arithmetic below is in dock units, a length is drawn as units times `k`
        let k = env.size;
        let u = move |v: f32| px(v * k);
        // the middle island never grows a panel, so reusing `set_hidden` cannot fight `grow_host`; split the reason out if that ever changes.; put only the glass away (issue #1971).
        let empty = self.items.is_empty();
        self.glass.borrow_mut().set_hidden(empty);
        // the palette follows the tone (what is behind the glass), the fill below it is the island's own while the glass is not running
        let (pal, fallback) = super::host::frame_palette(&self.glass, window);
        let strength = cx.global::<Settings>().dock_magnify.strength();
        // "Highlight": the icons do not grow, the one under the pointer stands on a plate as on Windows' taskbar
        let highlight = cx.global::<Settings>().dock_magnify.highlights();
        // (a file drag that ended or left the window without a drop on an icon: the magnification it held goes)
        if self.drag_over && !cx.has_active_drag() {
            self.drag_over = false;
            self.drag_raise = None;
            self.pointer_left(cx);
        }
        let now = self.now_ms();
        if !self.presence.settled(now) && self.frozen.is_none() {
            // the bell is still coming in or going out: one more frame
            window.request_animation_frame();
        }
        // What the icons do after a click, and the slides of the icons making room for one in the hand. At rest all of this is empty:
        // no frame is asked for and nothing is looked up.
        let animate = !self.feedback.is_empty() && crate::settings::animations();
        if !self.feedback.is_empty() {
            self.feedback.prune(now);
            if self.feedback.active(now, animate) {
                window.request_animation_frame();
            }
        }
        if self.settle.as_ref().is_some_and(|(_, until, _)| now >= *until) {
            self.settle = None;
        }
        if self.settle.is_some() || self.drag.as_ref().is_some_and(|d| d.sliding(now)) {
            window.request_animation_frame();
        }
        // how thin the dock is at this moment (the full dock unless a maximised window made it thin: see thin.rs)
        let sq = if titles { rf_win::dock::thin::Squeeze::at(0.0) } else { super::thin::squeeze(mon, cx) };
        if super::thin::animating(mon, cx) {
            window.request_animation_frame();
        }
        let mut inset = host::insets_on(mon, Kind::Middle, cx);
        inset.margins = inset.margins.map(|v| v / k);
        if vertical { inset.margins = [inset.margins[1], inset.margins[0], inset.margins[3], inset.margins[2]]; }
        inset.growth /= k;
        let [ml, _, mr, mb] = inset.margins;
        // The window may be narrower than the icons want (the side islands and the screen leave it less): lay the icons out for the
        // island's real width at rest (the window less its margins), so none falls outside it.
        let size = window.viewport_size();
        let (physical_w, physical_h) = (f32::from(size.width) / k, f32::from(size.height) / k);
        let (vw, vh) = if vertical { (physical_h, physical_w) } else { (physical_w, physical_h) };
        let real = vw - ml - mr;
        let rest_width = if real > 0.0 { real.min(self.width()) } else { self.width() };
        let rest = if titles { plan::task_rest_layout(&self.slots, &self.running_flags(), rest_width) } else { plan::rest_layout(&self.slots, rest_width) };
        let compact = !titles && cx.try_global::<Settings>().is_some_and(super::thin::compact_wanted);
        let entry_width = compact.then(|| (rest_width - rf_win::dock::thin::Squeeze::at(0.0).removed_width(&self.slots, &rest)) * host::env_on(mon, cx).unit());
        super::thin::set_entry_width(mon, entry_width, cx);
        // (a pressed button holds the sizes it went down with)
        let (pointer, height) = match self.frozen {
            Some((x, h)) => (Some(x), h),
            None => (self.pointer_x, self.presence.value(now)),
        };
        self.bell_x = pointer;
        // (no bell while the dock is thin; it comes in with the growth, and task buttons do not grow at all)
        // A thin dock can stay thin under the pointer while the icon magnification setting still runs over it.
        let height = if titles {
            0.0
        } else if super::thin::keep_thin_on_hover(mon, cx) {
            height
        } else {
            sq.bell(height)
        };
        let frame = match pointer {
            Some(x) if height > 0.0 && strength != magnify::Strength::Off => {
                let x = if compact { sq.rest_pointer_x(x, rest_width, &self.slots, &rest) } else { x };
                magnify::frame(&self.slots, &rest, rest_width, x, height, strength, rest_width + 2.0 * inset.growth)
            }
            _ => Frame::at_rest(&rest, rest_width),
        };
        // with the names under the icons the icons stand a line higher (issue 137)
        let labels = !titles && cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_labels);
        // the task buttons' titles at the size the user chose (12 unless chosen), kept within what the 32 high button holds
        let title_size = f32::from(
            cx.try_global::<crate::settings::Settings>().map_or(crate::settings::DOCK_WINDOW_TITLE_SIZE, |s| s.dock_window_title_size).clamp(10, 16),
        );
        let baseline = BASELINE + if labels { LABEL_H } else { 0.0 };
        let pic = if titles {
            // (the thin glass, as `thin::picture` lays it at the thin end, with the buttons where the layout put them)
            plan::DockPicture {
                glass: [ml, inset.margins[1] + MIDDLE_HEIGHT - rf_win::dock::thin::THIN_HEIGHT, rest_width, rf_win::dock::thin::THIN_HEIGHT],
                items: frame.spans.iter().map(|&(x, w)| (ml + x, w)).collect(),
                out_of_glass: Vec::new(),
            }
        } else if compact {
            super::thin::compact_picture(&frame, &self.slots, inset.margins, baseline, &sq)
        } else {
            super::thin::picture(&frame, &self.slots, inset.margins, baseline, &sq)
        };
        if self.rest_items != rest {
            self.min_told = None;
        }
        self.rest_items.clone_from(&rest);
        self.tell_min_targets(rest_width, &sq, compact, cx);
        // (what a drag measures the pointer against)
        self.last_slots.clone_from(&pic.items);
        // what a right click is judged by: the glass and the icons as they are drawn in this frame
        self.last_glass = pic.glass;
        self.last_edge = vh;
        // (one list, reused: this runs on every frame of the magnification)
        self.last_icons.clear();
        if titles {
            self.last_icons.extend(super::empty::task_icon_boxes(&self.slots, &pic));
        } else {
            self.last_icons.extend(super::empty::middle_icon_boxes(&self.slots, &pic, inset.margins[1], baseline, DOT_DROP + if labels { LABEL_H } else { 0.0 }));
        }

        // Where every item is drawn in this frame and how its picture is posed (the press, the answer to a click, being in the hand, the
        // slides of the icons making room). This comes before the window's region is made: the region is cut to the glass and the boxes
        // of the icons that stand out of it, and the system shows nothing outside it, so a picture that is raised, grown or moved away
        // from its cell must be added to it or it is cut off flat at the cell's edge (`feedback::posed_box`).
        // an icon in the hand and the icons making room for it, or the icons still sliding into their places after a drop
        let drag = self.drag.as_ref().filter(|d| d.len() == self.items.len() && pic.items.len() == d.len());
        let settle = self.settle.as_ref().filter(|(s, _, _)| s.len() == self.items.len());
        // (an icon's top edge in the window is this less its size: a bounce never carries it out of the window)
        let top_room = vh - mb - baseline;
        let mut draws: Vec<Draw> = Vec::with_capacity(self.items.len());
        let mut posed: Vec<[f32; 4]> = Vec::new();
        for (ix, item) in self.items.iter().enumerate() {
            let held = drag.is_some_and(|d| d.ix == ix);
            let (slot_x, x, w) = match drag {
                Some(d) => {
                    let (slot_x, w) = pic.items[d.slot_of(ix)];
                    (slot_x, if held { d.held_x(&pic.items, now) } else { d.item_x(ix, &pic.items, now) }, w)
                }
                None => {
                    let (x, w) = pic.items[ix];
                    (x, x + settle.map_or(0.0, |(s, _, dur)| s[ix].offset(now, *dur)), w)
                }
            };
            let mut draw = Draw { x, w, held, dx: 0.0, grow: 0.0, up: 0.0, opacity: 1.0, mark: None, failed: false };
            if matches!(item, DockItem::App(_) | DockItem::Place(_)) {
                // How the picture is drawn away from its place for a moment: the press (a little smaller and dimmer while the button is
                // down), the answer to a click (a bounce up, a pulse, a dip, a shake: `feedback.rs`) and being in the hand (a little bigger).
                // The cell and the running mark do not move: only the picture, which at rest is drawn exactly as it always was.
                let key = self.feel_keys.get(ix).map_or("", String::as_str);
                let (pose, mark, failed) = if self.feedback.is_empty() || key.is_empty() {
                    (feedback::Pose::default(), None, false)
                } else {
                    (self.feedback.pose(key, now), self.feedback.mark(key, now, animate), self.feedback.failed_mark(key, now))
                };
                let pressed = self.pressed_ix == Some(ix);
                draw.grow = pose.grow - if pressed { PRESS_DIP } else { 0.0 } + if held { reorder::LIFT_GROW } else { 0.0 };
                draw.up = pose.up.min((top_room - w).max(0.0));
                draw.dx = pose.dx;
                draw.opacity = if pressed { PRESS_DIM } else if held { reorder::LIFT_OPACITY } else { 1.0 };
                draw.mark = mark;
                draw.failed = failed;
                // (an icon that is away from its place or its size and stands out of the glass: its picture is part of the region)
                if draw.up != 0.0 || draw.grow > 0.0 || draw.dx != 0.0 || x != slot_x {
                    let b = feedback::posed_box(x, w, top_room, draw.up, draw.dx, draw.grow);
                    if b[1] < pic.glass[1] {
                        posed.push(b);
                    }
                }
            }
            draws.push(draw);
        }

        // the glass and the part of the window that takes the pointer follow the frame (only what moved is sent on)
        let scale = env.unit();
        let edge_boxes: Vec<[f32; 4]> = super::empty::edge_boxes(&self.last_icons, vh).iter().map(|b| physical(plan::to_device(*b, scale))).collect();
        let boxes: Vec<[f32; 4]> = pic.out_of_glass.iter().chain(&posed).chain(&edge_boxes).map(|b| physical(plan::to_device(*b, scale))).collect();
        let mut glass_px = plan::to_device(pic.glass, scale);
        // (the glass's bottom edge, which does not move while the dock grows or shrinks)
        let bottom_px = (pic.glass[1] + pic.glass[3]) * scale;
        // At a size other than the default the glass is as high as the layout's whole-pixel rectangle says (72 units times the factor are
        // not a whole number of device px, and the other two islands' glass is the layout's): its height never changes while the icons
        // grow. At the default size nothing is touched: the height stays 72 units times the monitor's scale, as it always was (a
        // fraction of a pixel off the layout's rectangle at 110 %, 125 % ... which is how the dock has always been drawn).
        let glass_h = if k == 1.0 {
            pic.glass[3]
        } else {
            if let Some(rest) = host::visible_glass_rect_on(mon, Kind::Middle, cx) {
                glass_px[3] = if vertical { rest.width() } else { rest.height() } as f32;
            }
            glass_px[3] / env.scale
        };
        // a dock that is not at its full height: the glass is as high as the thin one or between, on the same bottom edge
        let glass_h = if sq.is_full() {
            glass_h
        } else {
            let full_px = if k == 1.0 { MIDDLE_HEIGHT * scale } else { host::visible_glass_rect_on(mon, Kind::Middle, cx).map_or(MIDDLE_HEIGHT * scale, |r| if vertical { r.width() } else { r.height() } as f32) };
            super::thin::fit_glass(&mut glass_px, bottom_px, &sq, scale, full_px);
            glass_px[3] / env.scale
        };
        let physical_glass = physical(glass_px);
        // the New Year's snow on the glass as it is drawn in this frame (seasonal.rs); none while the merged bar has taken the glass
        let snow = (!empty && crate::seasonal::on_dock(cx) && !self.glass.borrow().merged() && !super::snow_strip::covers(mon, cx))
            .then(|| crate::seasonal::snow_cap(Some(physical_glass.map(|v| v / env.scale)), rf_win::dock::layout::px(radius(), scale) as f32 / env.scale, pal.mix < 0.5));
        let parts = hit::parts(physical_glass, rf_win::dock::layout::px(radius(), scale) as f32, &boxes, (physical_w * scale).round() as i32, (physical_h * scale).round() as i32);
        host::set_middle_frame(mon, &self.glass, physical_glass, parts, cx);
        // side islands that are as tall as the dock (a setting) are as low as it is while it is thin
        host::set_side_squeeze(mon, &sq, cx);

        let mut cells: Vec<AnyElement> = Vec::with_capacity(self.items.len());
        // the icon in the hand is drawn last, over the others
        let mut held_cell: Option<AnyElement> = None;
        let drop_fill = pal.hover_fill().hsla();
        let shadow_o = super::icon_shadow::opacity(pal, cx);
        for (ix, item) in self.items.iter().enumerate() {
            let Draw { x, w, held, dx, grow, up, opacity, mark, failed } = draws[ix];
            // (an app's or a place's picture on whole device pixels: `plan::whole_pixels`)
            let (x, w) = if matches!(item, DockItem::Separator) { (x, w) } else { plan::whole_pixels(x, w, scale) };
            let cell = match item {
                DockItem::Separator if titles => div()
                    .absolute()
                    .left(u(x))
                    .bottom(u(mb + (rf_win::dock::thin::THIN_HEIGHT - 22.0) / 2.0))
                    .w(u(w))
                    .h(u(22.0))
                    .bg(pal.separator().hsla())
                    .into_any_element(),
                DockItem::Separator => div()
                    .absolute()
                    .when(!vertical, |d| d.left(u(x)).bottom(u(mb + baseline + (ICON_REST - 36.0) * sq.icon / 2.0)).w(u(w)).h(u(36. * sq.icon)))
                    .when(vertical, |d| d.top(u(x)).right(u(mb + baseline + (ICON_REST - 36.0) * sq.icon / 2.0)).h(u(w)).w(u(36. * sq.icon)))
                    .bg(pal.separator().hsla())
                    .into_any_element(),
                DockItem::App(_) | DockItem::Place(_) if titles => {
                    let (running, in_front) = match item {
                        DockItem::App(a) => (a.running(), a.active),
                        _ => (false, false),
                    };
                    let show_title = running && w >= plan::TASK_TITLE_MIN_W;
                    let icon_side = if show_title { plan::TASK_ICON } else { plan::TASK_PIN_ICON };
                    let drawn_px = icon_side * scale;
                    let shown = self.icon_srcs.get(ix).and_then(|k| k.as_ref()).and_then(|(key, _)| self.levels.get(key).map(|l| l.pick(drawn_px).clone()).or_else(|| self.icons.get(key)));
                    let picture: AnyElement = match shown {
                        Some(img) => gpui::img(img).size_full().into_any_element(),
                        None => div()
                            .size_full()
                            .rounded(u(icon_side * 0.22))
                            .bg(pal.placeholder_fill().hsla())
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(u(icon_side * 0.48))
                            .text_color(pal.text().hsla())
                            .child(plan::initial(&item_name(item)))
                            .into_any_element(),
                    };
                    let wants = matches!(item, DockItem::App(a) if self.wanting.contains(&a.key));
                    let badge = match item {
                        DockItem::App(a) => self.badges.iter().find(|p| p.key == a.key).and_then(|p| {
                            let (k, side) = rf_win::dock::badges::drawn(p.src, icon_side * scale, p.images.len() as u32);
                            p.images.get(k.max(1) as usize - 1).map(|img| (img.clone(), side / scale))
                        }),
                        _ => None,
                    };
                    let hud = match (item, &self.vol_hud) {
                        (DockItem::App(a), Some(h)) if h.key == a.key => Some(vol_hud_look(h.level)),
                        _ => None,
                    };
                    let pressed = self.pressed_ix == Some(ix);
                    // (the dock's own tints, which follow its tone: pressed, the app in front, a running one, a pin)
                    let btn_bg = if pressed {
                        pal.press_plate().hsla()
                    } else if in_front && running {
                        pal.pressed_fill().hsla()
                    } else if running {
                        pal.field_fill().hsla()
                    } else {
                        gpui::hsla(0., 0., 0., 0.)
                    };
                    let icon_box = div()
                        .relative()
                        .flex_shrink_0()
                        .w(u(icon_side))
                        .h(u(icon_side))
                        .child(picture)
                        .when_some(badge, |d, (img, side)| d.child(gpui::img(img).absolute().bottom(u(-1.0)).right(u(-1.0)).size(u(side))))
                        .when(wants, |d| {
                            let r = (icon_side * 0.34).clamp(6.0, 9.0);
                            d.child(div().absolute().top(u(-1.0)).right(u(-1.0)).size(u(r)).rounded_full().bg(look::attention_dot().hsla()).border(u(1.0)).border_color(gpui::hsla(0., 0., 1., 0.9)))
                        });
                    let hover_bg = pal.hover_fill().hsla();
                    div()
                        .id(("dock-item", ix))
                        .absolute()
                        .left(u(x + dx))
                        .bottom(u(mb + (rf_win::dock::thin::THIN_HEIGHT - plan::TASK_BTN_H) / 2.0 + up))
                        .w(u(w))
                        .h(u(plan::TASK_BTN_H))
                        .rounded(u(6.0))
                        .bg(btn_bg)
                        .opacity(opacity)
                        .hover(move |s| s.bg(hover_bg))
                        .cursor_pointer()
                        .flex()
                        .flex_row()
                        .items_center()
                        .when(show_title, |d| d.px(u(10.0)).gap(u(8.0)))
                        .when(!show_title, |d| d.justify_center())
                        .child(icon_box)
                        .when(show_title, |d| {
                            d.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .text_size(u(title_size))
                                    .text_color(if in_front { pal.text().hsla() } else { pal.text_secondary().hsla() })
                                    .when(in_front, |d| d.font_weight(gpui::FontWeight::MEDIUM))
                                    .child(task_button_title(item, &self.last_groups, self.last_foreground)),
                            )
                        })
                        .when_some(hud, |d, (glyph, text, fill)| {
                            let (plate, ink, track) = (gpui::hsla(0., 0., 0., 0.84), gpui::hsla(0., 0., 1., 1.), gpui::hsla(0., 0., 1., 0.28));
                            let bar = (w * 0.45).clamp(18.0, 48.0);
                            d.child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .rounded(u(6.0))
                                    .bg(plate)
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_center()
                                    .gap(u(5.0))
                                    .child(Icon::new(glyph).size(u(13.0)).text_color(ink))
                                    .child(div().text_size(u(11.0)).font_weight(gpui::FontWeight::SEMIBOLD).text_color(ink).child(text))
                                    .when(show_title, |d| d.child(div().w(u(bar)).h(u(3.0)).rounded_full().bg(track).child(div().h_full().w(u(bar * fill)).rounded_full().bg(ink)))),
                            )
                        })
                        .when(running || mark.is_some() || failed, |d| {
                            let wide = in_front && running;
                            let (base_w, dh) = if show_title {
                                if wide { ((w - 20.0).clamp(20.0, 48.0), 3.0) } else { (6.0, 3.0) }
                            } else if wide {
                                (16.0, 3.0)
                            } else {
                                (6.0, 3.0)
                            };
                            let (color, size) = if running {
                                (pal.running_dot(wide).hsla(), 1.0)
                            } else if let Some(phase) = mark {
                                let (fade, size) = feedback::mark_look(phase);
                                let mut c = pal.running_dot(false).hsla();
                                c.a *= fade;
                                (c, size)
                            } else {
                                (look::failed_dot().hsla(), 1.0)
                            };
                            let (dw, dh) = (base_w * size, dh * size);
                            // Under the icon on the left; when active, anchored at the icon's left and expanding right.
                            let left = if show_title {
                                if wide { 10.0 } else { 10.0 + (plan::TASK_ICON - dw) / 2.0 }
                            } else {
                                (w - dw) / 2.0
                            };
                            d.child(div().absolute().bottom(u(2.0)).left(u(left)).w(u(dw)).h(u(dh)).rounded_full().bg(color))
                        })
                        .on_mouse_down(MouseButton::Left, cx.listener(move |me, ev: &MouseDownEvent, _, cx| me.item_pressed(ix, ev.position, cx)))
                        .on_click(cx.listener(move |me, _, _, cx| me.click(ix, cx)))
                        .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_fill))
                        .on_drag_move::<ExternalPaths>(cx.listener(move |me, ev: &DragMoveEvent<ExternalPaths>, _, cx| {
                            me.drag_over_icon(ix, ev.bounds.contains(&ev.event.position), cx)
                        }))
                        .on_drop(cx.listener(move |me, paths: &ExternalPaths, _, cx| me.files_dropped(ix, paths.paths().to_vec(), cx)))
                        .on_hover(cx.listener(move |me, on: &bool, _, cx| me.item_hover(ix, *on, cx)))
                        .on_mouse_up(MouseButton::Right, cx.listener(move |me, ev: &MouseUpEvent, _, cx| {
                            if ev.modifiers.shift {
                                return;
                            }
                            me.right_click(ix, cx);
                        }))
                        .on_mouse_up(MouseButton::Middle, cx.listener(move |me, _, _, _| me.middle_click(ix)))
                        .on_scroll(cx.listener(move |me, ev: &ScrollEvent, _, cx| me.item_scrolled(ix, ev, cx)))
                        .into_any_element()
                }
                DockItem::App(_) | DockItem::Place(_) => {
                    // The picture kept at the size nearest above the one this icon is drawn at in this frame (device px: its width in
                    // dock units times the unit), so it is reduced by a quarter at most - and not at all at rest and at the peak.
                    let drawn_px = w * scale;
                    let shown = self.icon_srcs.get(ix).and_then(|k| k.as_ref()).and_then(|(key, _)| self.levels.get(key).map(|l| l.pick(drawn_px).clone()).or_else(|| self.icons.get(key)));
                    // (the icon's own shadow layer, under it: only on the dock's own sets, and only while the glass is light)
                    let under = shadow_o.zip(self.icon_srcs.get(ix).and_then(|k| k.as_ref())).and_then(|(o, (key, _))| Some((self.levels.get(key)?.shadow(drawn_px)?, o)));
                    let picture: AnyElement = match shown {
                        Some(img) => match under {
                            Some((s, o)) => div().relative().size_full().child(super::icon_shadow::layer(s, o)).child(gpui::img(img).size_full()).into_any_element(),
                            None => gpui::img(img).size_full().into_any_element(),
                        },
                        None => div()
                            .size_full()
                            .rounded(u(w * 0.24))
                            .bg(pal.placeholder_fill().hsla())
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(u(w * 0.45))
                            .child(plan::initial(&item_name(item)))
                            .into_any_element(),
                    };
                    let (running, in_front) = match item {
                        DockItem::App(a) => (a.running(), a.active),
                        _ => (false, false),
                    };
                    // The badge and the attention dot are drawn on the picture as it is posed (grown, raised, moved), so they grow and move
                    // with the icon under the pointer; on the resting box they stayed behind while the icon rose over them.
                    let posed = w + 2.0 * grow * w;
                    // an app whose window asks for attention (Discord on a message): a dot at the icon's top right, inside its box
                    let wants = matches!(item, DockItem::App(a) if self.wanting.contains(&a.key));
                    let dot = wants.then(|| (w * 0.26).clamp(7.0, 14.0) * posed / w);
                    // the badge the app put on its taskbar button (a chat's unread count), at the icon's bottom right as on the taskbar
                    let badge = match item {
                        DockItem::App(a) => self.badges.iter().find(|p| p.key == a.key).and_then(|p| {
                            let (k, side) = rf_win::dock::badges::drawn(p.src, posed * scale, p.images.len() as u32);
                            p.images.get(k.max(1) as usize - 1).map(|img| (img.clone(), side / scale))
                        }),
                        _ => None,
                    };
                    let has_marks = badge.is_some() || dot.is_some();
                    let marks = |d: gpui::Div| {
                        d.when_some(badge, |d, (img, side)| d.child(gpui::img(img).absolute().bottom(u(0.0)).right(u(0.0)).size(u(side))))
                            .when_some(dot, |d, r| {
                                d.child(
                                    div()
                                        .absolute()
                                        .top(u(0.0))
                                        .right(u(0.0))
                                        .size(u(r))
                                        .rounded_full()
                                        .bg(look::attention_dot().hsla())
                                        .border(u((r * 0.14).max(1.0)))
                                        .border_color(gpui::hsla(0., 0., 1., 0.9)),
                                )
                            })
                    };
                    // the app's sound level, while the wheel has just been turned over this icon
                    let hud = match (item, &self.vol_hud) {
                        (DockItem::App(a), Some(h)) if h.key == a.key => Some(vol_hud_look(h.level)),
                        _ => None,
                    };
                    // (the pose is `draws`', worked out above: the region was made from it)
                    let picture = if grow == 0.0 && up == 0.0 && dx == 0.0 && opacity == 1.0 {
                        if !has_marks { picture } else { marks(div().absolute().left(u(0.0)).top(u(0.0)).size(u(w)).child(picture)).into_any_element() }
                    } else {
                        let g = grow * w;
                        marks(div().absolute().when(!vertical, |d| d.left(u(dx - g)).top(u(-up - g))).when(vertical, |d| d.top(u(dx - g)).left(u(-up - g))).w(u(w + 2.0 * g)).h(u(w + 2.0 * g)).opacity(opacity).child(picture)).into_any_element()
                    };
                    // the plate under the icon the pointer is on ("Highlight"): a little bigger than the icon, drawn first, under the picture.
                    // It must stay on the glass: the window shows nothing outside its region (the glass and the icons' boxes, `hit`), so
                    // across the dock it reaches no further than the glass does from the icon; on a thin dock that is little or nothing.
                    let plate = (highlight && self.hover_ix == Some(ix) && self.drag.is_none()).then(|| {
                        let (along, toward_edge, away) = highlight_pads(w, baseline, glass_h / k);
                        let (pw, ph) = (w + 2.0 * along, w + away + toward_edge);
                        div()
                            .absolute()
                            .when(!vertical, |d| d.left(u(-along)).top(u(-away)).w(u(pw)).h(u(ph)))
                            .when(vertical, |d| d.top(u(-along)).left(u(-away)).h(u(pw)).w(u(ph)))
                            .rounded(u(4.0))
                            .bg(pal.hover_fill().hsla())
                    });
                    div()
                        .id(("dock-item", ix))
                        .absolute()
                        .when(!vertical, |d| d.left(u(x)).bottom(u(mb + baseline)))
                        .when(vertical, |d| d.top(u(x)).right(u(mb + baseline)))
                        .w(u(w))
                        .h(u(w))
                        .cursor_pointer()
                        .children(plate)
                        .child(picture)
                        // The sound level over the picture, inside the icon's own box (the window's shape is cut around the icons: nothing
                        // may be drawn outside them): the symbol, the number and a thin bar, light on a dark plate in either theme.
                        .when_some(hud, |d, (glyph, text, fill)| {
                            let (plate, ink, track) = (gpui::hsla(0., 0., 0., 0.82), gpui::hsla(0., 0., 1., 1.), gpui::hsla(0., 0., 1., 0.28));
                            let bar = w * 0.56;
                            d.child(
                                div()
                                    .absolute()
                                    .left(u(0.0))
                                    .top(u(0.0))
                                    .w(u(w))
                                    .h(u(w))
                                    .rounded(u(w * 0.24))
                                    .bg(plate)
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .justify_center()
                                    .child(Icon::new(glyph).size(u(w * 0.34)).text_color(ink))
                                    .child(div().text_size(u(w * 0.25)).line_height(u(w * 0.30)).font_weight(gpui::FontWeight::SEMIBOLD).text_color(ink).child(text))
                                    .child(div().mt(u(w * 0.03)).w(u(bar)).h(u(w * 0.05)).rounded_full().bg(track).child(div().h_full().w(u(bar * fill)).rounded_full().bg(ink))),
                            )
                        })
                        // the app's name under it, at the icon's resting size (the name does not grow with the icon)
                        .when(labels && !held, |d| {
                            // (as wide as an icon and a little of the gap: two names never touch)
                            let lw = if compact { rest[ix].1 * sq.icon + 2.0 } else { ICON_REST + 2.0 };
                            d.child(
                                div()
                                    .absolute()
                                    .top(u(w + 1.0))
                                    .left(u((w - lw) / 2.0))
                                    .w(u(lw))
                                    .h(u(LABEL_H))
                                    .flex()
                                    .justify_center()
                                    .text_size(u(10.0))
                                    .line_height(u(LABEL_H))
                                    .text_color(pal.text().hsla())
                                    .overflow_hidden()
                                    .child(div().min_w_0().whitespace_nowrap().overflow_hidden().text_ellipsis().child(item_name(item))),
                            )
                        })
                        // the running mark; under an app that is being started it is the starting mark, which pulses until the app has a window
                        .when(running || mark.is_some() || failed, |d| {
                            let wide = in_front && running;
                            let (dw, dh) = look::running_dot_size(wide);
                            // a start that is on its way pulses; one that failed leaves a red mark that stays a moment
                            let (color, size) = if running {
                                (pal.running_dot(wide).hsla(), 1.0)
                            } else if let Some(phase) = mark {
                                let (fade, size) = feedback::mark_look(phase);
                                let mut c = pal.running_dot(false).hsla();
                                c.a *= fade;
                                (c, size)
                            } else {
                                (look::failed_dot().hsla(), 1.0)
                            };
                            let (dw, dh) = (dw * size, dh * size);
                            // the mark stays under its icon: it is the icon's child, and the icons stand on one baseline
                            d.child(div().absolute().when(!vertical, |d| d.bottom(u(-DOT_DROP - if labels { LABEL_H } else { 0.0 })).left(u((w - dw) / 2.0)).w(u(dw)).h(u(dh))).when(vertical, |d| d.right(u(-DOT_DROP - if labels { LABEL_H } else { 0.0 })).top(u((w - dw) / 2.0)).w(u(dh)).h(u(dw))).rounded_full().bg(color))
                        })
                        .on_mouse_down(MouseButton::Left, cx.listener(move |me, ev: &MouseDownEvent, _, cx| me.item_pressed(ix, ev.position, cx)))
                        .on_click(cx.listener(move |me, _, _, cx| me.click(ix, cx)))
                        // files dragged from anywhere and let go on an app: the app opens them (issue 41); the icon takes the dock's
                        // quiet highlight while they are over it
                        .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_fill))
                        // files held over a running app bring its window forward after a moment, to be let go there
                        .on_drag_move::<ExternalPaths>(cx.listener(move |me, ev: &DragMoveEvent<ExternalPaths>, _, cx| {
                            me.drag_over_icon(ix, ev.bounds.contains(&ev.event.position), cx)
                        }))
                        .on_drop(cx.listener(move |me, paths: &ExternalPaths, _, cx| me.files_dropped(ix, paths.paths().to_vec(), cx)))
                        .on_hover(cx.listener(move |me, on: &bool, _, cx| me.item_hover(ix, *on, cx)))
                        .on_mouse_up(MouseButton::Right, cx.listener(move |me, ev: &MouseUpEvent, _, cx| {
                            // Shift+Right-click bubbles up to `row_right_click` to open the dock's own menu.
                            if ev.modifiers.shift {
                                return;
                            }
                            me.right_click(ix, cx);
                        }))
                        .on_mouse_up(MouseButton::Middle, cx.listener(move |me, _, _, _| me.middle_click(ix)))
                        .on_scroll(cx.listener(move |me, ev: &ScrollEvent, _, cx| me.item_scrolled(ix, ev, cx)))
                        .into_any_element()
                }
            };
            if held {
                held_cell = Some(cell);
            } else {
                cells.push(cell);
            }
        }
        cells.extend(held_cell);

        // The glass paints its own fill only while the engine's glass is not running. The window is bigger than the glass, so the fill is
        // the glass's rectangle in it (`pic.glass`), not the whole view; its colours are the tone's, as on main.
        let fill = (fallback && !empty).then(|| {
            div()
                .absolute()
                .when(!vertical, |d| d.left(u(pic.glass[0])).top(u(pic.glass[1])).w(u(pic.glass[2])).h(px(glass_h)))
                .when(vertical, |d| d.top(u(pic.glass[0])).left(u(pic.glass[1])).h(u(pic.glass[2])).w(px(glass_h)))
                // (the full-width bar is square, as its window's region is: see `hit_radius`)
                .rounded(u(radius()))
                .bg(pal.fallback_fill().hsla())
        });
        div()
            .size_full()
            .text_size(u(13.))
            .text_color(pal.text().hsla())
            .children(fill)
            .children(snow)
            // where an icon in the hand can go: outlined while it is held, lit under the pointer (nothing at rest: `drop_hint.rs`)
            .children(super::drop_hint::overlay(super::drop_hint::middle(cx), pal, Some(if vertical { [u(pic.glass[1]), u(pic.glass[0]), px(glass_h), u(pic.glass[2])] } else { [u(pic.glass[0]), u(pic.glass[1]), u(pic.glass[2]), px(glass_h)] }), u(radius()), false))
            .child(
                // The row covers the whole window, so the pointer over an icon that has grown out of the glass is still over the dock.
                // (What of the window the system hands to this view at all is the region, see `hit`.)
                div()
                    .id("dock-row")
                    .absolute()
                    .left(px(0.))
                    .top(px(0.))
                    .size_full()
                    .on_mouse_move(cx.listener(move |me, ev: &MouseMoveEvent, _, cx| {
                        // (an icon being picked up or in the hand: the bell stays where it was held)
                        if me.drag_pointer(ev, cx) {
                            // (a thin dock stays grown while an icon is carried along it)
                            super::thin::pointer_on_island(mon, cx);
                            return;
                        }
                        let strength = cx.global::<Settings>().dock_magnify.strength();
                        // (dock units from the rest island's left edge)
                        let k = host::size_on(mon, cx);
                        // (the pointer is on the dock: a thin dock grows now, not at the next look at the cursor)
                        super::thin::pointer_on_island(mon, cx);
                        let (p, margin) = if vertical { (ev.position.y, 1) } else { (ev.position.x, 0) };
                        me.pointer_moved((f32::from(p) - host::insets_on(mon, Kind::Middle, cx).margins[margin]) / k, strength, ev.pressed_button.is_some(), cx)
                    }))
                    .on_mouse_down(MouseButton::Right, cx.listener(|me, _, _, cx| me.right_down(cx)))
                    .on_mouse_up(MouseButton::Right, cx.listener(|me, ev: &MouseUpEvent, _, cx| me.row_right_click(ev.position, ev.modifiers.shift, cx)))
                    .on_mouse_down(MouseButton::Left, cx.listener(|me, ev: &MouseDownEvent, _, cx| me.pressed_at(ev.position, ev.click_count, cx)))
                    .on_mouse_up(MouseButton::Left, cx.listener(|me, ev: &MouseUpEvent, _, cx| me.released_at(ev.position, cx)))
                    .on_mouse_up_out(MouseButton::Left, cx.listener(|me, ev: &MouseUpEvent, _, cx| me.released_at(ev.position, cx)))
                    .on_hover(cx.listener(|me, hovered: &bool, _, cx| {
                        if !*hovered {
                            me.pointer_left(cx);
                        }
                    }))
                    // files dragged over the dock: the icons grow under them as under the pointer
                    .on_drag_move::<ExternalPaths>(cx.listener(move |me, ev: &DragMoveEvent<ExternalPaths>, _, cx| {
                        if !ev.bounds.contains(&ev.event.position) {
                            if std::mem::take(&mut me.drag_over) {
                                me.pointer_left(cx);
                            }
                            return;
                        }
                        me.drag_over = true;
                        let strength = cx.global::<Settings>().dock_magnify.strength();
                        let k = host::size_on(mon, cx);
                        super::thin::pointer_on_island(mon, cx);
                        let (p, margin) = if vertical { (ev.event.position.y, 1) } else { (ev.event.position.x, 0) };
                        me.pointer_moved((f32::from(p) - host::insets_on(mon, Kind::Middle, cx).margins[margin]) / k, strength, false, cx)
                    }))
                    .children(cells),
            )
    }
}

/// The "Highlight" plate's margins around an icon of side `w` (dock units): along the dock, toward the screen edge the dock stands at,
/// and away from it. Windows' taskbar puts a 24 px icon on a 40 px plate, so the margin is about a third of the icon; along the dock it
/// stops short of the next icon (`ICON_GAP` apart). The icon stands `baseline` above the glass's edge and the glass is `glass_h` high:
/// across the dock the plate keeps `PLATE_INSET` inside the glass, as Windows' plate keeps inside the taskbar, and what would stand out
/// of the glass would not be shown anyway (a thin dock leaves little room).
fn highlight_pads(w: f32, baseline: f32, glass_h: f32) -> (f32, f32, f32) {
    const PLATE_INSET: f32 = 2.0;
    let along = (w * 0.33).clamp(4.0, rf_win::dock::layout::ICON_GAP * 0.8);
    let below = (baseline - PLATE_INSET).max(0.0);
    let above = (glass_h - baseline - w - PLATE_INSET).max(0.0);
    (along, along.min(below), along.min(above))
}

/// The keys of the apps that have a window asking for attention.
/// One app's badge as the dock draws it: the picture's side and the picture enlarged once, twice, ... (`images[k - 1]`, as many as
/// `rf_win::dock::badges::enlarged` keeps), so that each icon size finds one just above the size it is drawn at.
struct BadgePics {
    key: String,
    generation: u64,
    src: u32,
    images: Vec<std::sync::Arc<RenderImage>>,
}

/// A badge's pictures as the toolkit draws them (the tray host keeps it as straight BGRA, what `RenderImage` takes).
fn badge_images(p: &rf_win::trayhost::IconBitmap) -> Option<(u32, Vec<std::sync::Arc<RenderImage>>)> {
    let to_image = |b: rf_win::trayhost::IconBitmap| {
        let buf = image::RgbaImage::from_raw(b.width, b.height, b.bgra)?;
        Some(std::sync::Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
    };
    let images: Vec<_> = (1..=rf_win::dock::badges::MAX_FACTOR).map_while(|k| rf_win::dock::badges::enlarged(p, k).and_then(to_image)).collect();
    (!images.is_empty()).then(|| (p.width.max(p.height), images))
}

fn wanting_attention(items: &[DockItem]) -> Vec<String> {
    items
        .iter()
        .filter_map(|i| match i {
            DockItem::App(a) if a.windows.iter().any(|h| rf_win::dock::attention::wants(*h)) => Some(a.key.clone()),
            _ => None,
        })
        .collect()
}

/// The feedback identities (`feedback::key_of`) of the apps in `wanting`.
fn wanting_feel_keys(items: &[DockItem], wanting: &[String]) -> Vec<String> {
    items
        .iter()
        .filter_map(|i| match i {
            DockItem::App(a) if wanting.contains(&a.key) => Some(feedback::key_of(a)),
            _ => None,
        })
        .collect()
}

/// The index of the `n`-th app among the island's items (0-based; places and separators are skipped).
fn nth_app(items: &[DockItem], n: usize) -> Option<usize> {
    items.iter().enumerate().filter(|(_, i)| matches!(i, DockItem::App(_))).nth(n).map(|(ix, _)| ix)
}

/// Takes the pinned apps that are not running out of `items` (in their order), for the left island; the rest stay as they were.
fn take_idle_pins(items: &mut Vec<DockItem>) -> Vec<rf_win::dock::DockApp> {
    let mut out = Vec::new();
    items.retain(|i| match i {
        DockItem::App(a) if a.pinned && !a.running() => {
            out.push(a.clone());
            false
        }
        _ => true,
    });
    out
}

/// Takes the first `n` items of a merged list out: the left island's own launchers, which were merged in front of the pins. What is
/// left is the middle island's list as it would be without them.
fn split_own_left(mut items: Vec<DockItem>, n: usize) -> (Vec<DockItem>, Vec<rf_win::dock::DockApp>) {
    let rest = items.split_off(n.min(items.len()));
    let left = items
        .into_iter()
        .filter_map(|i| match i {
            DockItem::App(a) => Some(a),
            _ => None,
        })
        .collect();
    (rest, left)
}

/// Separates idle pinned apps from `items` for one monitor's middle island. On a monitor other than the main one,
/// `pins_main_only` (issue 1644) drops them, so that dock shows only running apps. Otherwise `pins_left` moves them to the left
/// island as launchers, on every dock (issue 3072).
fn split_idle_pins(items: &mut Vec<DockItem>, home: bool, pins_left: bool, pins_main_only: bool) -> Vec<rf_win::dock::DockApp> {
    let left = if !home && pins_main_only {
        let _ = take_idle_pins(items);
        Vec::new()
    } else if pins_left {
        take_idle_pins(items)
    } else {
        Vec::new()
    };
    // (with `dock_running_divider` on and every pinned app idle, removing them leaves the divider at the front)
    while matches!(items.first(), Some(DockItem::Separator)) {
        items.remove(0);
    }
    model::drop_lone_separator(items);
    left
}

/// Whether a left press on the middle island is the show-desktop gesture: the *second* press of a double click, on the island's empty
/// glass or on the running mark strip under an icon (issue 1835). The strip has no left button action of its own and the icons fill
/// the island, so without it the only reachable glass is a sliver under the marks. With the names on, only the mark's own band at
/// the strip's lower edge counts: the name above it is the icon's. A right click on the strip stays the icon's (`row_right_click`).
/// Kept apart from the press itself so a test can say what the gesture is without a window: one click never shows the desktop, and
/// a double click on an icon belongs to the icon.
fn shows_desktop(clicks: usize, glass: rf_win::dock::empty_spot::Box4, icons: &[super::empty::IconBox], point: (f32, f32)) -> bool {
    if clicks != 2 {
        return false;
    }
    if super::empty::middle_is_empty(glass, icons, point) {
        return true;
    }
    // the mark's band: the lower DOT_DROP of the strip under the icon (the whole strip when the names are off)
    rf_win::dock::empty_spot::contains(glass, point)
        && icons.iter().any(|b| {
            let band_h = DOT_DROP.min(b.mark[3]);
            let band = [b.mark[0], b.mark[1] + b.mark[3] - band_h, b.mark[2], band_h];
            rf_win::dock::empty_spot::contains(band, point)
        })
}

#[cfg(test)]
mod tests {
    use super::format_task_title;
    use super::nth_app;
    use super::split_idle_pins;
    use super::split_own_left;
    use super::take_idle_pins;

    #[test]
    fn the_highlight_plate_stays_on_the_glass() {
        // a full dock: room all round, the plate has its whole margin, a third of the icon but short of the next icon (8)
        assert_eq!(super::highlight_pads(48.0, 12.0, 72.0), (8.0, 8.0, 8.0));
        // a small icon: about a third, at least 4 (Windows: a 24 px icon on a 40 px plate)
        assert_eq!(super::highlight_pads(12.0, 12.0, 72.0), (4.0, 4.0, 4.0));
        // a thin dock: the plate stops 2 units inside the glass, above and below; along the dock it keeps its margin
        assert_eq!(super::highlight_pads(24.0, 6.0, 36.0), (7.92, 4.0, 4.0));
        // an icon as high as the glass, standing on its edge: nothing across, the plate is the icon's own height
        let (along, toward_edge, away) = super::highlight_pads(40.0, 0.0, 40.0);
        assert!(along > 0.0 && toward_edge == 0.0 && away == 0.0);
    }

    #[test]
    fn task_button_title_shows_window_title_and_app_name() {
        assert_eq!(format_task_title(Some("notes.rs - Visual Studio Code"), "Visual Studio Code"), "notes.rs - Visual Studio Code");
        assert_eq!(format_task_title(Some("draft.md"), "Notepad"), "draft.md - Notepad");
        assert_eq!(format_task_title(Some("   "), "Explorer"), "Explorer");
        assert_eq!(format_task_title(None, "Explorer"), "Explorer");
    }

    #[test]
    fn a_double_click_on_the_middle_islands_glass_shows_the_desktop() {
        use super::super::empty::IconBox;
        use super::shows_desktop;
        // the island as it is drawn: 200 x 72 dock units with one icon standing on the baseline
        let glass = [0.0, 0.0, 200.0, 72.0];
        let icons = [
            IconBox { ix: 0, icon: [80.0, 10.0, 40.0, 40.0], mark: [80.0, 50.0, 40.0, 7.0] },
            // with the names on the strip under the icon is taller: the name, then the mark's band at its lower edge
            IconBox { ix: 1, icon: [140.0, 10.0, 40.0, 40.0], mark: [140.0, 50.0, 40.0, 20.0] },
        ];
        let padding = (8.0, 36.0);
        // the first press of a double click does nothing on its own, and one click never does
        assert!(!shows_desktop(1, glass, &icons, padding));
        assert!(!shows_desktop(1, glass, &icons, (100.0, 53.0)));
        // the second press of a double click, on the empty glass, shows the desktop (issue 1835: the row's menu promised it)
        assert!(shows_desktop(2, glass, &icons, padding));
        // the same double click on an icon is the icon's
        assert!(!shows_desktop(2, glass, &icons, (100.0, 30.0)));
        // on the running mark strip under an icon it shows the desktop too: the strip has no left button action of its own and
        // the icons leave no other glass a pointer can reach (issue 1835, measured on 1.2.2)
        assert!(shows_desktop(2, glass, &icons, (100.0, 53.0)));
        // with the names on, the name under the icon stays the icon's and only the mark's band below it counts
        assert!(!shows_desktop(2, glass, &icons, (160.0, 56.0)), "the name");
        assert!(shows_desktop(2, glass, &icons, (160.0, 66.0)), "the mark's band");
        // and off the glass there is nothing to press: the rounded corner and beyond the edge are not the island
        assert!(!shows_desktop(2, glass, &icons, (1.0, 1.0)));
        assert!(!shows_desktop(2, glass, &icons, (205.0, 36.0)));
    }

    #[test]
    fn the_pinned_apps_that_are_not_running_leave_for_the_left_island() {
        use rf_win::dock::{IconSource, Launch, PinnedApp};
        let pin = |id: &str| PinnedApp { name: id.into(), aumid: Some(id.into()), exe: None, launch: Launch::Packaged(id.into()), icon: IconSource::Packaged(id.into()) };
        let pins = vec![pin("a"), pin("b")];
        let running = vec![("b".to_string(), vec![Task { hwnd: 2, title: "B".into(), pid: 2, exe: None, app_id: Some("b".into()), minimized: false, relaunch: None }])];
        let mut items = model::merge(&pins, running, 0);
        let left = take_idle_pins(&mut items);
        assert_eq!(left.iter().map(|a| a.key.as_str()).collect::<Vec<_>>(), ["a"], "a is pinned and not running");
        assert!(items.iter().any(|i| matches!(i, DockItem::App(a) if a.key == "b")), "b runs: it stays in the middle");
        assert!(!items.iter().any(|i| matches!(i, DockItem::App(a) if a.key == "a")));
    }

    #[test]
    fn pins_main_only_drops_idle_pins_on_secondary_monitors_only() {
        use rf_win::dock::{IconSource, Launch, PinnedApp};
        let pin = |id: &str| PinnedApp { name: id.into(), aumid: Some(id.into()), exe: None, launch: Launch::Packaged(id.into()), icon: IconSource::Packaged(id.into()) };
        let task = |hwnd: isize, id: &str| Task { hwnd, title: id.into(), pid: hwnd as u32, exe: None, app_id: Some(id.into()), minimized: false, relaunch: None };
        let pins = vec![pin("a"), pin("b")];
        let running = || vec![("b".to_string(), vec![task(2, "b")]), ("c".to_string(), vec![task(3, "c")])];
        fn app_keys(items: &[DockItem]) -> Vec<&str> {
            items.iter().filter_map(|i| match i { DockItem::App(a) => Some(a.key.as_str()), _ => None }).collect()
        }

        // off: a secondary dock keeps every pinned app, as before; with the pins on the left its idle pins go to its own left island
        let mut sec_off = model::merge(&pins, running(), 0);
        assert!(split_idle_pins(&mut sec_off, false, false, false).is_empty());
        assert_eq!(app_keys(&sec_off), ["a", "b", "c"]);
        let mut sec_left = model::merge(&pins, running(), 0);
        assert_eq!(split_idle_pins(&mut sec_left, false, true, false).iter().map(|a| a.key.as_str()).collect::<Vec<_>>(), ["a"]);
        assert_eq!(app_keys(&sec_left), ["b", "c"]);
        // both on: the main screen only wins on a secondary dock, nothing goes to its left island
        let mut sec_both = model::merge(&pins, running(), 0);
        assert!(split_idle_pins(&mut sec_both, false, true, true).is_empty());
        assert_eq!(app_keys(&sec_both), ["b", "c"]);

        // on: a secondary dock drops idle pins and keeps running pinned and unpinned apps
        let mut sec_on = model::merge(&pins, running(), 0);
        assert!(split_idle_pins(&mut sec_on, false, false, true).is_empty());
        assert_eq!(app_keys(&sec_on), ["b", "c"]);

        // on the main dock, pins_main_only does not drop pins; pins_left still moves idle pins to the left island
        let mut home_plain = model::merge(&pins, running(), 0);
        assert!(split_idle_pins(&mut home_plain, true, false, true).is_empty());
        assert_eq!(app_keys(&home_plain), ["a", "b", "c"]);
        let mut home_left = model::merge(&pins, running(), 0);
        let left = split_idle_pins(&mut home_left, true, true, true);
        assert_eq!(left.iter().map(|a| a.key.as_str()).collect::<Vec<_>>(), ["a"]);
        assert_eq!(app_keys(&home_left), ["b", "c"]);

        // with `dock_running_divider` on and every pinned app idle on a secondary monitor, no leading separator stays behind
        let mut sec_div = model::shape(model::merge(&pins, vec![("c".to_string(), vec![task(3, "c")])], 0), model::HiddenPlaces::NONE, "", true, false);
        assert!(split_idle_pins(&mut sec_div, false, false, true).is_empty());
        assert!(!matches!(sec_div.first(), Some(DockItem::Separator)));
        assert_eq!(app_keys(&sec_div), ["c"]);

        // with nothing running on a secondary monitor, the separator before the places goes too
        let mut sec_empty = model::merge(&pins, Vec::new(), 0);
        assert!(split_idle_pins(&mut sec_empty, false, false, true).is_empty());
        assert!(app_keys(&sec_empty).is_empty());
        assert!(!sec_empty.iter().any(|i| matches!(i, DockItem::Separator)));
    }

    #[test]
    fn the_left_islands_own_launchers_leave_the_middle_island_whether_they_run_or_not() {
        use rf_win::dock::{IconSource, Launch, PinnedApp};
        let pin = |id: &str| PinnedApp { name: id.into(), aumid: Some(id.into()), exe: None, launch: Launch::Packaged(id.into()), icon: IconSource::Packaged(id.into()) };
        let task = |hwnd: isize, id: &str| Task { hwnd, title: id.into(), pid: hwnd as u32, exe: None, app_id: Some(id.into()), minimized: false, relaunch: None };
        // "l" and "m" were dropped on the left island, "p" is the middle island's pin; "l" and "r" run
        let (own, pins) = (vec![pin("l"), pin("m")], vec![pin("p")]);
        let running = || vec![("l".to_string(), vec![task(1, "l")]), ("r".to_string(), vec![task(2, "r")])];
        let all: Vec<PinnedApp> = own.iter().chain(&pins).cloned().collect();
        let (items, left) = split_own_left(model::merge(&all, running(), 1), own.len());
        assert_eq!(left.iter().map(|a| (a.key.as_str(), a.running(), a.active)).collect::<Vec<_>>(), [("l", true, true), ("m", false, false)], "each took its own windows: the launcher shows that its app runs");
        // the middle island is what it would be if those apps were not there at all: "l" is not shown a second time as a running app
        assert_eq!(items, model::merge(&pins, vec![("r".to_string(), vec![task(2, "r")])], 1));
        // none of its own: nothing is taken
        let (items, left) = split_own_left(model::merge(&pins, running(), 0), 0);
        assert!(left.is_empty());
        assert_eq!(items, model::merge(&pins, running(), 0));
    }
    use super::{BASELINE, L, vol_hud_look, DOT_DROP, DockItem, ICON_REST, MIN_MOVE, Place, Slot, Task, icon_count, icon_shape, icon_sources, item_icons, look, magnify, model, move_needs_frame, plan};

    #[test]
    fn an_icons_shape_tells_a_lone_window_from_a_group() {
        use rf_win::dock::IconSource;
        let f = |p: &str| IconSource::File(p.into());
        let lone = |h| [f("a.exe"), IconSource::Window(h)];
        assert_ne!(icon_shape(&lone(1)), icon_shape(&lone(2)), "another lone window is another picture");
        assert_eq!(
            icon_shape(&[f("a.exe"), IconSource::Window(1), IconSource::Window(2)]),
            icon_shape(&[f("a.exe"), IconSource::Window(2), IconSource::Window(1)]),
            "a group's windows stand in no order"
        );
        assert_ne!(icon_shape(&lone(1)), icon_shape(&[f("a.exe"), IconSource::Window(1), IconSource::Window(2)]), "a group is not a lone window");
        assert_ne!(icon_shape(&lone(1)), icon_shape(&[f("b.exe"), IconSource::Window(1)]), "another first source is another picture");
    }

    #[test]
    fn two_apps_that_share_a_program_file_keep_their_icons_apart() {
        use std::path::PathBuf;
        use rf_win::dock::IconSource;
        let task = |hwnd: isize, id: &str| Task {
            hwnd,
            title: String::new(),
            pid: hwnd as u32,
            exe: Some(PathBuf::from(r"C:\wx\WeChatAppEx.exe")),
            app_id: Some(id.into()),
            minimized: false,
            relaunch: None,
        };
        let groups = |a: isize, b: isize| {
            vec![
                ("tencent.wmpf.wxa_1".to_string(), vec![task(a, "tencent.wmpf.wxa_1")]),
                ("tencent.wmpf.wxb_2".to_string(), vec![task(b, "tencent.wmpf.wxb_2")]),
            ]
        };
        let keys = |items: &[DockItem]| -> Vec<(String, Vec<IconSource>)> {
            icon_sources(items).into_iter().flatten().filter(|(k, _)| k.starts_with("app:")).collect()
        };
        let apps = model::merge(&[], groups(1, 2), 0);
        let got = keys(&apps);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].1.first(), got[1].1.first(), "the same first source: the runtime's program file");
        assert_ne!(got[0].0, got[1].0, "an icon per app: one applet's logo is not drawn for another");
        // the same app with its windows in another order keeps its key: a cached picture is not asked for again
        let reordered = model::merge(&[], vec![("tencent.wmpf.wxa_1".to_string(), vec![task(2, "tencent.wmpf.wxa_1"), task(1, "tencent.wmpf.wxa_1")])], 0);
        assert_eq!(keys(&reordered)[0].0, got[0].0);
    }

    /// Win+1 .. Win+9 count the apps only, as Windows' taskbar counts its buttons.
    #[test]
    fn the_nth_app_skips_the_places_and_the_separator() {
        let items = model::merge(&[], Vec::new(), 0);
        // (an island with nothing running and nothing pinned has only the separator and the two places)
        assert_eq!(nth_app(&items, 0), None);
        let running = vec![
            ("a".to_string(), vec![Task { hwnd: 1, title: "A".into(), pid: 1, exe: None, app_id: Some("a".into()), minimized: false, relaunch: None }]),
            ("b".to_string(), vec![Task { hwnd: 2, title: "B".into(), pid: 2, exe: None, app_id: Some("b".into()), minimized: false, relaunch: None }]),
        ];
        let items = model::merge(&[], running, 0);
        let apps: Vec<usize> = (0..3).filter_map(|n| nth_app(&items, n)).collect();
        assert_eq!(apps.len(), 2);
        assert!(apps.iter().all(|&ix| matches!(items[ix], DockItem::App(_))));
        assert!(apps[0] < apps[1]);
    }

    /// The level on an icon: the number the volume mixer shows, a symbol that follows it, and a bar; a muted app's bar is empty, and an
    /// app with no sound says so without a number.
    #[test]
    fn the_icon_shows_the_level_it_was_turned_to() {
        use rf_win::appvolume::Level;
        let look = |volume: f32, muted: bool| vol_hud_look(Some(Level { volume, muted }));
        let (glyph, text, fill) = look(0.65, false);
        assert!(matches!(glyph, L::Volume2) && text == "65" && (fill - 0.65).abs() < 1e-6);
        assert!(matches!(look(0.30, false).0, L::Volume1));
        let (glyph, text, fill) = look(0.0, false);
        assert!(matches!(glyph, L::Volume) && text == "0" && fill == 0.0);
        let (glyph, text, fill) = look(0.40, true);
        assert!(matches!(glyph, L::VolumeX) && text == "40" && fill == 0.0, "muted: the number stays, the bar is empty");
        let (glyph, text, fill) = vol_hud_look(None);
        assert!(matches!(glyph, L::VolumeOff) && text == "\u{2013}" && fill == 0.0);
        assert_eq!(look(1.0, false).1, "100");
    }

    /// Which volume the wheel over an app's icon turns: the overall volume when `dock_scroll_volume_overall` is on (it wins beside
    /// the app's own switch), the app's own level otherwise when the app is running, and nothing without a Settings or with both
    /// switches off (issue 3604).
    #[test]
    fn the_wheel_turns_the_overall_volume_when_its_switch_is_on_and_the_apps_otherwise() {
        use super::{WheelTarget, wheel_target};
        use crate::settings::Settings;
        let s = |app: bool, overall: bool| Settings { dock_scroll_volume: app, dock_scroll_volume_overall: overall, ..Default::default() };
        assert_eq!(wheel_target(None, true), WheelTarget::App, "without settings the wheel turns the app's own level, as it always did");
        assert_eq!(wheel_target(Some(&s(true, false)), true), WheelTarget::App);
        assert_eq!(wheel_target(Some(&s(true, false)), false), WheelTarget::None, "a pinned app that plays nothing has no level of its own");
        assert_eq!(wheel_target(Some(&s(true, true)), true), WheelTarget::Overall, "the overall switch wins beside the app's own");
        assert_eq!(wheel_target(Some(&s(false, true)), true), WheelTarget::Overall, "the overall volume is no app's: its switch alone turns it");
        assert_eq!(wheel_target(Some(&s(false, true)), false), WheelTarget::Overall, "and it turns over a pinned app's icon too");
        assert_eq!(wheel_target(Some(&s(false, false)), true), WheelTarget::None, "both off: nothing turns");
        assert_eq!(wheel_target(Some(&s(false, false)), false), WheelTarget::None);
        assert_eq!(Settings::default().dock_scroll_volume_overall, false, "the new switch is off until asked for");
    }

    #[test]
    fn a_pointer_move_draws_a_frame_only_when_something_could_look_different() {
        use magnify::Strength::{Full, Off, Subtle};
        // magnification off: never, whatever the pointer does
        assert!(!move_needs_frame(Off, true, 100.0, false));
        assert!(!move_needs_frame(Off, false, 100.0, true));
        // the bell starts or is still coming in or going out: every move
        assert!(move_needs_frame(Full, true, 0.0, true));
        assert!(move_needs_frame(Subtle, false, 0.0, false));
        // settled: a move of a quarter of a pixel or more, not less
        assert!(move_needs_frame(Full, false, MIN_MOVE, true));
        assert!(move_needs_frame(Full, false, 3.0, true));
        assert!(!move_needs_frame(Full, false, MIN_MOVE - 0.01, true));
        assert!(!move_needs_frame(Full, false, 0.0, true));
    }

    #[test]
    fn a_minimize_target_is_the_icon_at_rest_on_the_screen() {
        // an icon 48 wide that stands 100 from the glass's left edge, glass at 811 on the screen
        use super::min_target_span;
        assert_eq!(min_target_span(811, 100.0, 48.0, 1.0), (911, 959));
        // at 150 % every logical px is one and a half device px
        assert_eq!(min_target_span(811, 100.0, 48.0, 1.5), (961, 1033));
        let (l, r) = min_target_span(2811, 0.0, 48.0, 1.25);
        assert_eq!((l, r - l), (2811, 60));
    }

    #[test]
    fn an_icons_anchor_follows_the_dock_unit_at_every_size() {
        // the unit is the monitor's scale times the size factor; the glass starts at screen x 500 and the first icon's centre lies
        // 12 + 22 = 34 units into it, the fourth's (after a separator) 12 + 54 + 54 + 11 + 22 = 153
        for (unit, first, fourth) in [(0.85, 528.9, 630.05), (1.0, 534.0, 653.0), (1.2, 540.8, 683.6), (1.4, 547.6, 714.2), (1.25 * 1.4, 559.5, 767.75)] {
            let a = super::screen_center_x(500, 12.0, 44.0, unit);
            let b = super::screen_center_x(500, 12.0 + 54.0 + 54.0 + 11.0, 44.0, unit);
            assert!((a - first).abs() < 0.01 && (b - fourth).abs() < 0.01, "unit {unit}: {a} {b}");
        }
    }

    #[test]
    fn an_icons_anchor_is_its_rest_centre_on_the_screen_at_any_scale() {
        // 100 %: the rest glass starts at screen x 700; the first icon lies 12 px (the padding) into it and is 44 wide
        assert_eq!(super::screen_center_x(700, 12.0, 44.0, 1.0), 734.0, "12 + 22 px into the glass");
        // 150 %: the same logical place is 1.5 times as far from the glass's edge in device px
        assert_eq!(super::screen_center_x(1050, 12.0, 44.0, 1.5), 1101.0);
        // the n-th icon of a row at rest lies 54 px (44 + the 10 px gap) after the one before
        assert_eq!(super::screen_center_x(700, 12.0 + 3.0 * 54.0, 44.0, 1.0), 734.0 + 162.0);
        // and the rest layout is what the island hands to it
        let rest = plan::rest_layout(&[Slot::Icon, Slot::Icon, Slot::Separator, Slot::Icon], plan::middle_width_at_rest(3, 1));
        assert_eq!(rest[0], (12.0, 44.0));
        assert_eq!(rest[1].0, 66.0);
    }

    #[test]
    fn a_compact_thin_anchor_is_the_compact_centre_not_the_rest_centre() {
        // five icons at rest in an island of the width the layout gives them
        let slots = vec![Slot::Icon; 5];
        let width = plan::middle_width_at_rest(5, 0);
        let rest = plan::rest_layout(&slots, width);
        let thin = rf_win::dock::thin::Squeeze::at(0.0);
        let centre = |(x, w): (f32, f32)| x + w / 2.0;
        // the first icon is drawn nearer the centre than its rest place, the last one the same way from its side, and the middle
        // one stands where it always did
        let first = super::anchor_span(&rest, &slots, 0, true, thin, width).unwrap();
        let middle = super::anchor_span(&rest, &slots, 2, true, thin, width).unwrap();
        let last = super::anchor_span(&rest, &slots, 4, true, thin, width).unwrap();
        assert!(centre(first) > centre(rest[0]), "{first:?} against {:?}", rest[0]);
        assert_eq!(centre(middle), centre(rest[2]));
        assert!(centre(last) < centre(rest[4]), "{last:?} against {:?}", rest[4]);
        // a dock that is not compact thin, and a full dock, anchor on the rest span as before
        assert_eq!(super::anchor_span(&rest, &slots, 0, false, thin, width), Some(rest[0]));
        assert_eq!(super::anchor_span(&rest, &slots, 0, true, rf_win::dock::thin::Squeeze::FULL, width), Some(rest[0]));
    }

    #[test]
    fn icons_are_counted_without_the_separator() {
        assert_eq!(icon_count(&[Slot::Icon, Slot::Separator, Slot::Icon, Slot::Icon]), 3);
        assert_eq!(icon_count(&[]), 0);
    }

    #[test]
    fn the_places_have_icons_and_the_separator_has_none() {
        assert!(item_icons(&DockItem::Separator).is_none());
        assert!(item_icons(&DockItem::Place(Place::RecycleBin)).is_some());
        assert!(item_icons(&DockItem::Place(Place::Downloads)).is_some());
        assert!(item_icons(&DockItem::Place(Place::TaskManager)).is_some());
    }

    #[test]
    fn the_dock_before_the_first_refresh_is_the_two_places() {
        let items = model::merge(&[], Vec::new(), 0);
        let slots = model::slots(&items);
        assert_eq!(slots, vec![Slot::Icon, Slot::Icon]);
        // and its width is the one the layout formula gives for two icons and no separator
        assert_eq!(plan::middle_width_at_rest(2, 0), rf_win::dock::layout::middle_width(&[44.0, 44.0], 0));
    }

    fn task(hwnd: isize, title: &str, app: &str) -> Task {
        Task { hwnd, title: title.into(), pid: hwnd as u32, exe: Some(std::path::PathBuf::from(app)), app_id: None, minimized: false, relaunch: None }
    }

    /// `MiddleIsland::apply` repaints only when the items differ. What the island does not draw (a window's title, whether it is
    /// minimised) must not make them differ; a window opening or closing, or another app coming to the front, must.
    #[test]
    fn a_refresh_that_changes_nothing_on_the_island_gives_equal_items() {
        let groups = |t1: &str, t2: &str, min: bool| {
            let mut b = task(11, t2, "c:/apps/b.exe");
            b.minimized = min;
            vec![("c:/apps/a.exe".to_string(), vec![task(10, t1, "c:/apps/a.exe")]), ("c:/apps/b.exe".to_string(), vec![b])]
        };
        let base = model::merge(&[], groups("one", "two", false), 10);
        // the same windows with other titles, one minimised, the same one in front: the same picture
        assert_eq!(base, model::merge(&[], groups("a loading page", "another", true), 10));
        assert_eq!(base, model::merge(&[], groups("one", "two", false), 10));
        // another app in front: the running mark of both changes
        assert_ne!(base, model::merge(&[], groups("one", "two", false), 11));
        // a window more or less
        let mut more = groups("one", "two", false);
        more[0].1.push(task(12, "x", "c:/apps/a.exe"));
        assert_ne!(base, model::merge(&[], more, 10));
        assert_ne!(base, model::merge(&[], groups("one", "two", false)[..1].to_vec(), 10));
    }

    #[test]
    fn the_running_marks_stand_below_the_icons_inside_the_island_and_the_icons_grow_into_the_headroom() {
        // the island is 72 high; the biggest icon (44 x 1.55) stands BASELINE up and reaches over the glass's top edge, into the window's
        // headroom (the mark, DOT_DROP below its bottom edge, stays inside the glass)
        let grown_top = BASELINE + ICON_REST * magnify::MAX_PEAK;
        let over = grown_top - rf_win::dock::layout::MIDDLE_HEIGHT;
        assert!(over > 0.0 && over + 1.0 <= rf_win::dock::layout::HEADROOM, "the grown icon reaches {over} px over the glass; the headroom is {}", rf_win::dock::layout::HEADROOM);
        assert!(BASELINE - DOT_DROP - look::running_dot_size(true).1 >= 0.0, "the mark stays inside the island");
    }

    #[test]
    fn a_resting_icon_sits_in_the_middle_of_the_island() {
        let above = rf_win::dock::layout::MIDDLE_HEIGHT - BASELINE - ICON_REST;
        assert_eq!(above, BASELINE, "as much room over the icon as under it");
    }

    #[test]
    fn a_minimize_target_follows_whether_the_dock_is_away() {
        // issue 2759: while the dock is tucked away by auto-hide (or hidden for a full-screen program) its icons are not on screen, so
        // a window minimized then must not be told to fly to the hidden icon: the told rectangle is empty and Windows drops the flight
        let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/dock/middle.rs")).unwrap().replace("\r\n", "\n");
        let host = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/dock/host.rs")).unwrap().replace("\r\n", "\n");
        let tell = &text[text.find("fn tell_min_targets").unwrap()..];
        let tell = &tell[..tell.find("\n    /// The centre of item").unwrap()];
        assert!(tell.contains("host::dock_away_on"), "the away state is asked");
        assert!(tell.contains("[0; 4]"), "away: every window is told an empty rectangle");
        assert!(tell.contains("min_told"), "the away state is part of what was last told");
        assert!(host.contains("pub fn dock_away_on"), "the host names the away state");
        assert!(host.contains("d.tucked || d.fullscreen"), "away is tucked or full-screen");
        assert!(host.contains("visibility_changed"), "a visibility change re-tells at once");
        assert!(text.contains("pub fn visibility_changed"), "the middle island re-tells on a visibility change");
    }
}
