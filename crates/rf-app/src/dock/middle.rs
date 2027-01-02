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
//! Left click: start the app / bring its last used window forward / minimise it when it is in front. Middle click: another instance
//! (with `dock_middle_click_end_task` on, a running app's task ends instead, issue 4209). Shift + left click: another instance, always.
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
use rf_win::dock::layout::{DockEdge, ICON_REST, MIDDLE_HEIGHT, radius};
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
/// Stands `d` at `along` the dock's edge, `foot` away from it (the window's side at the dock's edge is the foot of every icon).
pub(super) fn stand<S: Styled>(d: S, edge: DockEdge, along: Pixels, foot: Pixels) -> S {
    match edge {
        DockEdge::Bottom => d.left(along).bottom(foot),
        DockEdge::Top => d.left(along).top(foot),
        DockEdge::Right => d.top(along).right(foot),
        DockEdge::Left => d.top(along).left(foot),
    }
}

/// [`stand`] measured from the other side: `head` from the side facing the desktop.
fn hang<S: Styled>(d: S, edge: DockEdge, along: Pixels, head: Pixels) -> S {
    match edge {
        DockEdge::Bottom => d.left(along).top(head),
        DockEdge::Top => d.left(along).bottom(head),
        DockEdge::Right => d.top(along).left(head),
        DockEdge::Left => d.top(along).right(head),
    }
}

/// The running mark's distance below the icons.
pub(super) const DOT_DROP: f32 = 7.0;
/// A pointer move of less than this many logical px while the bell is settled does not draw a frame.
const MIN_MOVE: f32 = 0.25;
/// How often the taskbar's pins are read again (they change when the user pins or unpins in Windows).
const PINS_EVERY: Duration = Duration::from_secs(20);

/// How much of an icon's width is taken off each side while a button is down on it, and how opaque it is then.
const PRESS_DIP: f32 = 0.07;
const PRESS_DIM: f32 = 0.78;
/// The longest a click beside an icon waits for a second one, in ms (`click_after_double`).
const GAP_WAIT_MS: u32 = 250;
/// How long an app's sound level stays on its icon after the wheel was turned over it.
const VOL_HUD_FOR: Duration = Duration::from_millis(1300);
/// How often the island checks that the pointer is still over its window while the magnification bell is up (issue 6338).
const LEAVE_WATCH_EVERY: Duration = Duration::from_millis(80);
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

/// The level over an app's picture, `w` px wide: the symbol, the number and a thin bar, light on a dark plate in either theme.
fn level_square((glyph, text, fill): (L, String, f32), w: f32) -> Div {
    let (plate, ink, track) = (gpui::hsla(0., 0., 0., 0.82), gpui::hsla(0., 0., 1., 1.), gpui::hsla(0., 0., 1., 0.28));
    let bar = w * 0.56;
    div()
        .absolute()
        .left_0()
        .top_0()
        .size(px(w))
        .rounded(px(w * 0.24))
        .bg(plate)
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .child(Icon::new(glyph).size(px(w * 0.34)).text_color(ink))
        .child(div().text_size(px(w * 0.25)).line_height(px(w * 0.30)).font_weight(gpui::FontWeight::SEMIBOLD).text_color(ink).child(text))
        .child(div().mt(px(w * 0.03)).w(px(bar)).h(px(w * 0.05)).rounded_full().bg(track).child(div().h_full().w(px(bar * fill)).rounded_full().bg(ink)))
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

/// Whether the wheel anywhere over the middle island turns the system's overall volume (issue 3770).
fn scroll_volume_anywhere_on(s: Option<&Settings>) -> bool {
    s.is_some_and(|s| s.dock_scroll_volume_anywhere)
}

/// What a middle click on an app's icon does (issue 4209).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MiddleClick {
    /// Another instance, whether or not one is running: the middle click as it always was.
    AnotherInstance,
    /// The app's task ends without being asked, as the app menu's "End task" row ends it.
    EndTask,
}

/// What a middle click on an app's icon does with these settings: with `dock_middle_click_end_task` off another instance, as it
/// always was, and with it on the task of a running app ends — the same processes the app menu's "End task" row ends. A pinned app
/// with no window yet has nothing to end and still opens another instance. Without a Settings global another instance, as before.
/// A file with "close its window" on as well (each switch turns the other off) means the one that loses no work.
fn middle_click_job(s: Option<&Settings>, running: bool) -> MiddleClick {
    let end_task = s.is_some_and(|s| s.dock_middle_click_end_task && !s.dock_middle_click_close);
    if end_task && running {
        MiddleClick::EndTask
    } else {
        MiddleClick::AnotherInstance
    }
}

/// How long the bell takes to come in and go out: the animation setting at the chosen speed (a system call).
fn bell_duration(cx: &App) -> u32 {
    plan::hover_duration(crate::settings::animations(), plan::animation_speed(cx.try_global::<crate::settings::Settings>()))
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
    /// The pins and left launchers given to one screen, each with the dock that holds it (`own_pins::screen_pins`), read with the pins. Every
    /// island has them all; `apply` leaves out the ones another dock holds.
    given: Vec<(PinnedApp, Option<String>)>,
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
    /// Whether Windows was in its dark theme when the cached icons were asked for.
    icon_dark: bool,
    /// The magnification's peak factor the sizes of the cached icons were worked out for; a stronger setting asks again.
    levels_peak: f32,
    /// Counts the times the icons were asked for again (a new unit, peak or theme): a load that ends under an older number is dropped.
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
    rest_prefix: f32,
    /// What the minimize targets were last told for (see `tell_min_targets`): the glass's place, the unit and whether the dock is
    /// away; `None` asks for a telling.
    min_told: Option<(i32, i32, i32, u32, bool, bool)>,
    /// The glass and the icons' boxes as they were drawn last (dock units, the window's coordinates): what a right click is told
    /// "empty glass" or "an icon" by, and where an edge click is routed.
    last_glass: [f32; 4],
    /// The window's size as it was drawn last (logical px): the pointer is turned with it on the top and left edges ([`Self::on_dock_axes`]).
    last_view: (f32, f32),
    last_icons: Vec<super::empty::IconBox>,
    /// Inward coordinate of the window edge the dock stands at (the item hit regions end here).
    last_edge: f32,
    edge_pressed_ix: Option<usize>,
    /// The left button went down in the gap between two icons, where a second click shows the desktop.
    gap_pressed: bool,
    /// A click in the gap waits here for the second half of a double click before it is the icon's: that one must not start or
    /// minimize the app on its way to the desktop.
    gap_click: Option<gpui::Task<()>>,
    /// What the icons do after a click: the bounce of a start with its pulsing mark, the pulse of a window brought forward, the dip of a
    /// minimise, the shake of a failed start (`feedback.rs`).
    feedback: feedback::Feedback,
    /// Per item: the identity its feedback is kept under (`feedback::key_of`; empty for the separator and the places). Worked out when
    /// the items change.
    feel_keys: Vec<String>,
    /// The task list as the last refresh saw it, with the window in front: what the island is rebuilt from at once when a drop changes
    /// the order.
    last_groups: Vec<(String, Vec<Task>)>,
    /// Which of those apps was started by which pin, for pins that start the same program (issue 7732).
    claims: rf_win::dock::pinargs::Claims,
    /// The Settings › Dock choices the items were last shaped with (see `model::shape`).
    last_shape: Option<(model::HiddenPlaces, bool, String, bool, bool, String)>,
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
    /// The button that just came up (right, middle) was an icon's: the row's handler, which comes next, leaves it alone. The icon is
    /// drawn on whole pixels and `last_icons` is not, so at its very edge both could take the same click.
    icon_took: bool,
    /// The right button that cancelled a drag is not a request for a menu (see `reorder::RightGuard`).
    right: reorder::RightGuard,
    /// Every slot as it was drawn last (x, width; the window's units): what a drag measures the pointer against.
    last_slots: Vec<(f32, f32)>,
    /// The look at Escape and the buttons while an icon is in the hand.
    drag_watch: Option<gpui::Task<()>>,
    /// Polls the real cursor window while the magnification bell is up so a dropped `WM_MOUSELEAVE` cannot leave it stuck (issue 6338).
    leave_watch: Option<gpui::Task<()>>,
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
                    let Ok(docks) = this.update(cx, |_, cx| host::secondary_dock_monitors(cx)) else { break };
                    let (pins, left, given) = cx.background_executor().spawn(async move {
                        // The default folder handler can change in the main process while this Dock is running (6700).
                        crate::DEFAULT_FM.store(rf_win::default_fm::is_enabled(rf_win::default_fm::CLASSES), std::sync::atomic::Ordering::Relaxed);
                        (super::own_pins::effective_pins(), super::own_pins::left_launchers(), super::own_pins::screen_pins(&docks))
                    }).await;
                    let alive = this.update(cx, |me, cx| me.take_pins(pins, left, given, cx));
                    if alive.is_err() {
                        break;
                    }
                    cx.background_executor().timer(PINS_EVERY).await;
                }
            })
            .detach();
            // (which dock holds a pin of one screen is looked at apart from that read: a read that is slow, or never comes back,
            // then keeps no pin on the wrong screen)
            cx.spawn(async move |this, cx| {
                while this.update(cx, |me, cx| me.sort_pins(cx)).is_ok() {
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
        let given = if mon.is_home() { Vec::new() } else { host::middle_island_on(MonId::HOME, cx).map(|home| home.read(cx).given.clone()).unwrap_or_default() };
        let mut me = MiddleIsland {
            glass,
            mon,
            pins,
            pins_loaded,
            left_own,
            given,
            items: Vec::new(),
            slots: Vec::new(),
            icon_srcs: Vec::new(),
            bin_again: false,
            icons: IconCache::default(),
            levels: LevelStore::default(),
            // (the dock is not in the host's list yet while its islands are made: a secondary dock's unit is asked for at its first load)
            icon_scale: if mon.is_home() { host::env_on(mon, cx).unit() } else { 0.0 },
            icon_dark: host::env_on(mon, cx).dark,
            levels_peak: 0.0,
            icon_gen: 0,
            pointer_x: None,
            bell_x: None,
            drag_over: false,
            drag_raise: None,
            presence: Presence::new(bell_duration(cx)),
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
            rest_prefix: 0.0,
            min_told: None,
            last_glass: [0.0; 4],
            last_view: (0.0, 0.0),
            last_icons: Vec::new(),
            last_edge: 0.0,
            edge_pressed_ix: None,
            gap_pressed: false,
            gap_click: None,
            feedback: feedback::Feedback::default(),
            feel_keys: Vec::new(),
            last_groups: Vec::new(),
            claims: Vec::new(),
            last_shape: None,
            running_everywhere: Vec::new(),
            last_foreground: 0,
            press_at: None,
            drag: None,
            settle: None,
            swallow_click: false,
            icon_took: false,
            right: reorder::RightGuard::default(),
            last_slots: Vec::new(),
            drag_watch: None,
            leave_watch: None,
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
            let shape = cx.try_global::<Settings>().map(|s| (hidden_places(s, me.mon.is_home()), s.dock_running_divider, s.dock_ignored_apps.clone(), s.dock_show_task_manager, s.dock_recent_apps, s.dock_task_manager_program.clone()));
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
            let hidden = hidden_places(s, me.mon.is_home());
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
                let (rule, this_monitor, shared, recent, pins) = this
                    .update(cx, |me, cx| {
                        let (rule, monitor) = host::apps_rule(me.mon, cx);
                        let pins: Vec<PinnedApp> = me.left_own.iter().chain(&me.pins).cloned().collect();
                        (rule, monitor, host::dock_count(cx) > 1, cx.try_global::<Settings>().is_some_and(|s| s.dock_recent_apps), pins)
                    })
                    .unwrap_or((rf_win::dock::monitors::AppsWhere::Everywhere, 0, false, false, Vec::new()));
                // the windows of a packaged app are given their process's package id first, so they meet the app's pin; the listing is the
                // docks' one (`task_feed.rs`), this island only applies its own monitor's rule to it
                let (groups, everywhere, claims) = cx
                    .background_executor()
                    .spawn(async move {
                        let mut groups = super::task_feed::running_groups(shared);
                        // the recent apps: their file is read here the first time, and every running app's key is kept before this
                        // monitor's rule leaves some out (an app running on another dock is not a recent one)
                        let everywhere: Vec<String> = if recent {
                            super::recent_apps::ensure_loaded();
                            groups.iter().map(|(key, _)| key.clone()).collect()
                        } else {
                            Vec::new()
                        };
                        let claims = rf_win::dock::pinargs::claims(&pins, &mut groups);
                        (rf_win::dock::monitors::filter_groups(rule, this_monitor, groups, |t: &Task| rf_win::dock::monitors::monitor_of_window(t.hwnd)), everywhere, claims)
                    })
                    .await;
                let foreground = rf_win::dock::foreground_root();
                let again = this.update(cx, |me, cx| {
                    me.running_everywhere = everywhere;
                    me.claims = claims;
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

    /// How many of the left island's own launchers this dock shows there: none on another monitor's dock while the pins are the main
    /// dock's only.
    fn left_own_n(&self, cx: &App) -> usize {
        let main_only = cx.try_global::<Settings>().is_some_and(|s| s.dock_pins_main_only);
        if !self.mon.is_home() && main_only {
            0
        } else {
            let (_, elsewhere) = self.screen_pins(cx);
            pins_here(&self.left_own, &elsewhere).len()
        }
    }

    fn apply(&mut self, groups: Vec<(String, Vec<Task>)>, foreground: isize, cx: &mut Context<Self>) {
        // (a window that only changed its title leaves the items as they are, and the title on its button is read from this list)
        let titles_changed = super::thin::window_titles() && !same_titles(&self.last_groups, &groups);
        // (kept so that a drop can rebuild the island at once, see `commit_drop`)
        self.last_groups.clone_from(&groups);
        let prev_foreground = self.last_foreground;
        self.last_foreground = foreground;
        // Clicking another window mid-animation may drop `WM_MOUSELEAVE` when `SetWindowRgn` grew over the moving pointer;
        // reconcile immediately on foreground change even if the dock's item list did not change (issue 6338).
        if foreground != prev_foreground {
            self.reconcile_pointer(true, cx);
        }
        // (the task list comes in Z order; the island's order must not follow the clicks)
        let groups = model::keep_order(&mut self.seen_order, groups);
        let (pins_left, pins_main_only) = cx.try_global::<Settings>().map_or((false, false), |s| (s.dock_pins_left, s.dock_pins_main_only));
        // The left island's own launchers (apps dropped on it) are merged in front as pins of their own, so that each takes its
        // running windows by the pins' rules, and are then taken out again: running or not they stand on the left island and are not
        // this island's. Not on another monitor's dock while the pins are the main dock's only (`dock_pins_main_only`): there their
        // windows show as any running app's.
        // A pin given to one screen is on that screen's dock only, and so is a launcher of the left island. On the other docks it
        // is left out before the merge, so a window of its app there is a running app like any other and not the pin. `self.pins`
        // stays the whole list: a drop is told in that list's places (`reorder::pin_places`).
        let (_, elsewhere) = self.screen_pins(cx);
        let pins = rf_win::dock::pinargs::with_ids(pins_here(&self.pins, &elsewhere), &self.claims);
        let left_own = rf_win::dock::pinargs::with_ids(pins_here(&self.left_own, &elsewhere), &self.claims);
        let own_n = if !self.mon.is_home() && pins_main_only { 0 } else { left_own.len() };
        let (mut items, mut left) = if own_n == 0 {
            (model::merge(&pins, groups, foreground), Vec::new())
        } else {
            let all: Vec<PinnedApp> = left_own.iter().chain(pins.iter()).cloned().collect();
            split_own_left(model::merge(&all, groups, foreground), own_n)
        };
        let of_pins = items.iter().filter_map(|i| if let DockItem::App(a) = i { Some(a) } else { None });
        super::jump_source::learn_ids(left_own.iter().chain(pins.iter()), of_pins.chain(left.iter()), cx);
        // what the user left out of the island or wants a line in (Settings › Dock)
        if let Some(s) = cx.try_global::<Settings>() {
            let hidden = hidden_places(s, self.mon.is_home());
            items = model::shape(items, hidden, &s.dock_ignored_apps, s.dock_running_divider, s.dock_show_task_manager);
        }
        // the apps used last that are neither pinned nor running, behind a line of their own (Settings › Dock, off by default)
        if cx.try_global::<Settings>().is_some_and(|s| s.dock_recent_apps) {
            // (a pin that another screen's dock holds is pinned, not recent: it was left out above, so it is named here)
            let mut skip = std::borrow::Cow::Borrowed(&self.running_everywhere[..]);
            if !elsewhere.is_empty() {
                skip.to_mut().extend(elsewhere.iter().flat_map(|p| p.aumid.clone().into_iter().chain(p.exe.clone())));
            }
            items = super::recent_apps::with_recents(items, &skip, cx);
        }
        // (after the recent apps: their line and their place are found by the places)
        model::task_manager_in_its_place(&mut items, &super::actions::task_manager_file_name());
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
        // (another program chosen as Task Manager: the same place, under another icon)
        let same_icons = items.iter().zip(&self.icon_srcs).all(|(i, srcs)| !matches!(i, DockItem::Place(Place::TaskManager)) || item_icons(i).as_ref() == srcs.as_ref().map(|(_, s)| s));
        if items == self.items && same_icons {
            // Most task-list events change nothing the island shows (a window that only moved, was shown again, took the focus within
            // the same app: 26 of 28 refreshes in a minute of ordinary use). Every `notify` asks for a frame, and a frame keeps the
            // vsync thread following the display for a second, so repainting for nothing means dozens of wake-ups a second in a
            // process that should be idle. `DockItem` holds what the island draws (windows, which one is in front), so equal
            // items are an equal picture, but for two things: a new display scale needs the icons asked for again, and the
            // title on a task button is read from the task list.
            if self.scale_changed(cx) {
                self.load_icons(cx);
                cx.notify();
            }
            // (a browser that went to another tab, a document saved under another name kept the old title on its button until
            // something else repainted the island)
            if titles_changed {
                cx.notify();
            }
            return;
        }
        // the same apps in the same places (another window came to the front, a pin was read again from its own copy): an icon in the hand,
        // the slides after a drop and a press stay as they are; apps that came or went change the indices they go by
        let same_shape = items.len() == self.items.len() && items.iter().zip(&self.items).all(|(a, b)| item_name(a) == item_name(b));
        self.items = items;
        hover_preview::windows_changed(&self.glass, &self.items, cx);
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
            if asks_again(shapes.get(key.as_str()), srcs) {
                self.icons.mark_stale_key(key);
            }
        }
        self.icon_srcs = icon_srcs;
        self.prune_icons(cx);
        self.load_icons(cx);
        let w = self.width();
        if (w - self.reported).abs() > 0.5 {
            self.reported = w;
            let low = rf_win::dock::thin::Squeeze::at(0.0);
            super::host::set_middle_width(self.mon, w, icon_count(&self.slots) as f32 * ICON_REST * (1.0 - low.icon), cx);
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

    /// Windows went from its dark theme to the light one or back: Store apps can have another icon there.
    pub fn theme_changed(&mut self, cx: &mut Context<Self>) {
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
        let peak = cx.global::<Settings>().dock_hover().strength().peak();
        if self.scale_changed(cx) || peak > self.levels_peak + 0.001 || env.dark != self.icon_dark {
            // the bitmaps were made for another unit (the monitor's scale or the dock's size changed), for a weaker magnification or for
            // the other theme: ask again for all of them, and keep drawing the old ones until the new arrive
            self.icon_scale = scale;
            self.icon_dark = env.dark;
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
                    // A load made from what the icon no longer shows is not its picture: a window that stood under the app while the
                    // load ran has left it, and this load may end after the one asked for since. It is dropped and the icon asked
                    // for again (a first load is forgotten: `mark_stale_key` leaves a load on its way alone).
                    if !load_stands(&me.icon_srcs, &key, &src) {
                        if !me.icons.mark_stale_key(&key) {
                            me.icons.retain(|k| k != key);
                        }
                        me.load_icons(cx);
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
            self.leave_watch = None;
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
            self.presence.set_duration(bell_duration(cx));
            self.presence.set_bounce(plan::lively_bounce(cx.try_global::<crate::settings::Settings>()), now);
            self.presence.enter(now);
        }
        self.ensure_leave_watch(cx);
        // a hair of movement while the bell is settled is not worth a frame: the sizes would not differ by a pixel
        if move_needs_frame(strength, entering, delta, self.presence.settled(now)) {
            cx.notify();
        }
    }

    /// Starts a lightweight poll while magnification is active so a swallowed `WM_MOUSELEAVE` cannot leave icons stuck zoomed;
    /// stops and drops itself as soon as the bell leaves, keeping zero timers at rest (issue 6338).
    fn ensure_leave_watch(&mut self, cx: &mut Context<Self>) {
        if self.leave_watch.is_some() || !self.presence.is_in() {
            return;
        }
        self.leave_watch = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(LEAVE_WATCH_EVERY).await;
                let keep = this.update(cx, |me, cx| {
                    me.reconcile_pointer(true, cx);
                    if me.presence.is_in() || me.frozen.is_some() {
                        true
                    } else {
                        me.leave_watch = None;
                        false
                    }
                });
                if !matches!(keep, Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// Checks the real OS cursor window and button state against the island's magnification and frozen press state (issue 6338).
    /// Pass `notify = false` when calling from `render`, which is already painting the current frame.
    fn reconcile_pointer(&mut self, notify: bool, cx: &mut Context<Self>) {
        if hit::should_unfreeze(self.frozen.is_some(), self.drag.is_some(), rf_win::dock::panel::any_button_down()) {
            self.frozen = None;
            if notify {
                cx.notify();
            }
        }
        if hit::should_leave_magnify(
            self.presence.is_in(),
            self.drag.is_some(),
            self.drag_over,
            hit::pointer_over_window(self.glass.borrow().hwnd()),
        ) {
            self.finish_pointer_left(notify, cx);
        }
    }

    /// Collapses magnification and clears hover/freeze state when the pointer leaves the island.
    fn finish_pointer_left(&mut self, notify: bool, cx: &mut Context<Self>) {
        // (an icon in the hand keeps the bell where it was held: the pointer is captured, and the drag ends with the button)
        if self.drag.is_some() {
            return;
        }
        self.leave_watch = None;
        let mut changed = self.frozen.take().is_some();
        if self.hover_ix.take().is_some() {
            hover_preview::icon_hover(None, cx);
            changed = true;
        }
        if self.presence.is_in() {
            let now = self.now_ms();
            self.presence.set_duration(bell_duration(cx));
            self.presence.leave(now);
            changed = true;
        }
        if notify && changed {
            cx.notify();
        }
    }

    fn pointer_left(&mut self, cx: &mut Context<Self>) {
        self.finish_pointer_left(true, cx);
    }

    /// A button went down on the dock: the icons stand still until it is up.
    fn pressed(&mut self) {
        let now = self.now_ms();
        self.frozen = self.bell_x.or(self.pointer_x).map(|x| (x, self.presence.value(now)));
    }

    /// A point of the window in the axes the island is worked out in: along the dock's edge, and down towards it.
    fn on_dock_axes(&self, at: Point<Pixels>, cx: &App) -> Point<Pixels> {
        let (x, y) = rf_win::dock::layout::view_point((f32::from(at.x), f32::from(at.y)), self.last_view, host::dock_edge(cx));
        point(px(x), px(y))
    }

    /// A left button went down at `at` (the window's logical px), either on the empty glass or in the room round an item.
    /// The second click on the empty glass, the gaps between icons included, shows the desktop; the room is routed to its item. The icons
    /// stand still either way.
    fn pressed_at(&mut self, at: Point<Pixels>, clicks: usize, cx: &mut Context<Self>) {
        let raw_at = at;
        let at = self.on_dock_axes(at, cx);
        let k = host::size_on(self.mon, cx);
        let point = (f32::from(at.x) / k, f32::from(at.y) / k);
        if self.over_leading(point.0) {
            return;
        }
        // (a press the icon itself has taken, just before this, is not the room's as well)
        self.gap_click = None;
        // (with the switch on, the gap is the nearer icon's like the rest of its room: no wait, and no double click of its own)
        let at_once = cx.try_global::<Settings>().is_some_and(|s| s.dock_gap_click_at_once);
        self.gap_pressed = !at_once && self.press_at.is_none() && super::empty::in_gap(self.last_glass, &self.last_icons, point);
        let rooms = self.press_at.is_none() && !(self.gap_pressed && clicks > 1);
        let edge_ix = if rooms { super::empty::cell_owner(&self.last_icons, point, super::empty::rooms_top(self.last_glass), self.last_edge) } else { None };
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
    fn released_at(&mut self, at: Point<Pixels>, shift: bool, cx: &mut Context<Self>) {
        let at = self.on_dock_axes(at, cx);
        let k = host::size_on(self.mon, cx);
        let point = (f32::from(at.x) / k, f32::from(at.y) / k);
        let edge_release = if self.over_leading(point.0) { None } else { super::empty::cell_owner(&self.last_icons, point, super::empty::rooms_top(self.last_glass), self.last_edge) };
        let edge_down = self.edge_pressed_ix.take().or_else(|| {
            edge_release.filter(|ix| self.press_at.is_some_and(|(pressed_ix, _, _)| pressed_ix == *ix))
        });
        let edge_click = edge_down.filter(|ix| super::empty::item_at(&self.last_icons, point, super::empty::rooms_top(self.last_glass), self.last_edge) == Some(*ix));
        let now = self.now_ms();
        if let Some(d) = self.drag.as_mut() {
            d.moved(f32::from(at.x) / k, f32::from(at.y) / k, self.last_glass, &self.last_slots, now);
        }
        self.released(cx);
        if let Some(ix) = edge_click {
            // (a press that became a drag is not a click: `click` answers that at once)
            if self.gap_pressed && !self.swallow_click {
                self.click_after_double(ix, shift, cx);
            } else {
                self.click(ix, shift, cx);
            }
        }
    }

    /// A click in the gap beside the icon `ix`: the icon's once no second click is likely to follow. The items can change in the
    /// meantime, so it is found again by what it is.
    ///
    /// WHY NOT the whole double-click time: it is half a second by default, and a program beside whose icon one clicked seemed to open
    /// late (Discord, 1.3.5-beta.2). The second click of a double click comes sooner than this; a slower one still shows the desktop,
    /// after the icon's click.
    fn click_after_double(&mut self, ix: usize, shift: bool, cx: &mut Context<Self>) {
        let Some(item) = self.items.get(ix).cloned() else { return };
        // SAFETY: it reads a system setting and takes nothing.
        let wait = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() }.min(GAP_WAIT_MS);
        self.gap_click = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(u64::from(wait))).await;
            let _ = this.update(cx, |me, cx| {
                if let Some(ix) = me.items.iter().position(|i| same_item(i, &item)) {
                    me.click(ix, shift, cx);
                }
            });
        }));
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
        let at = self.on_dock_axes(at, cx);
        let k = host::size_on(self.mon, cx);
        self.press_at = Some((ix, f32::from(at.x) / k, f32::from(at.y) / k));
        self.swallow_click = false;
        self.right.press(false);
        if self.pressed_ix != Some(ix) {
            self.pressed_ix = Some(ix);
            cx.notify();
        }
    }

    /// The set of docks changed: which dock holds a pin given to one screen is worked out again. Nothing is read while there is no
    /// such pin.
    pub(super) fn docks_changed(&mut self, cx: &mut Context<Self>) {
        self.sort_pins(cx);
    }

    /// Works out again which dock holds each pin given to one screen, from the pins as they were read last and the docks and
    /// monitors there are now (`own_pins::screen_pins`), off the UI thread: when the docks change, when a read of the pins has
    /// come, and at each look. The file is not read for it. A monitor that comes on while the dock starts gets its dock after
    /// the first read began: that read's answer had its pins on the main dock, and they stayed there.
    fn sort_pins(&mut self, cx: &mut Context<Self>) {
        if !self.mon.is_home() || self.given.is_empty() {
            return;
        }
        let docks = host::secondary_dock_monitors(cx);
        cx.spawn(async move |_, cx| {
            let sorted_for = docks.clone();
            let given = cx.background_executor().spawn(async move { super::own_pins::screen_pins(&docks) }).await;
            let _ = cx.update(|cx| {
                // (the docks changed meanwhile: that change has asked again, and this answer is not the one to show)
                if sorted_for != host::secondary_dock_monitors(cx) {
                    return;
                }
                for (_, island) in host::middle_islands(cx) {
                    island.update(cx, |o, cx| if o.given != given { o.given.clone_from(&given); o.refresh(cx) });
                }
            });
        })
        .detach();
    }

    /// Reads the pins again now (the dock's own list was just changed from the app menu), off the UI thread. The home dock's island
    /// reads and hands the list to the others; asked of another island it does nothing.
    pub fn reload_pins(&mut self, cx: &mut Context<Self>) {
        if !self.mon.is_home() {
            return;
        }
        let docks = host::secondary_dock_monitors(cx);
        cx.spawn(async move |this, cx| {
            let (pins, left, given) = cx.background_executor().spawn(async move { (super::own_pins::effective_pins(), super::own_pins::left_launchers(), super::own_pins::screen_pins(&docks)) }).await;
            let _ = this.update(cx, |me, cx| me.take_pins(pins, left, given, cx));
        })
        .detach();
    }

    /// The pin list just read (by the home dock's island): shown, and handed to the islands of the other docks.
    fn take_pins(&mut self, pins: Vec<PinnedApp>, left: Vec<PinnedApp>, given: Vec<(PinnedApp, Option<String>)>, cx: &mut Context<Self>) {
        for (id, other) in host::middle_islands(cx) {
            if id != self.mon {
                let (list, own, given) = (pins.clone(), left.clone(), given.clone());
                other.update(cx, |o, cx| o.set_pins(list, own, given, cx));
            }
        }
        self.set_pins(pins, left, given, cx);
        // (the read was told the docks there were when it began)
        self.sort_pins(cx);
    }

    /// A new pin list: the island is rebuilt when it differs from the one it has (or it has none yet).
    fn set_pins(&mut self, pins: Vec<PinnedApp>, left: Vec<PinnedApp>, given: Vec<(PinnedApp, Option<String>)>, cx: &mut Context<Self>) {
        if !self.pins_loaded || self.pins != pins || self.left_own != left || self.given != given {
            self.pins = pins;
            self.left_own = left;
            self.given = given;
            self.pins_loaded = true;
            self.refresh(cx);
        }
    }

    /// The pins given to one screen, told apart for this dock: the ones it holds, and the ones another dock holds.
    fn screen_pins(&self, cx: &App) -> (Vec<&PinnedApp>, Vec<&PinnedApp>) {
        // (a dock that is still being made is not in the host's list and has no name yet: until it is, it holds none of them)
        let name = host::monitor_name_on(self.mon, cx);
        split_given(&self.given, self.mon.is_home(), name.as_deref(), pins_main_only(cx))
    }

    /// What the app's menu offers about this dock's screen (`appmenu::with_screen_row`): nothing with one dock only, or with the
    /// pins on the main screen only (a screen's own pin would be nowhere to see: issue 1644); else whether the app's pin, or its
    /// launcher on the left island, is this screen's.
    pub(super) fn pin_screen(&self, app: &rf_win::dock::DockApp, cx: &App) -> Option<bool> {
        if host::dock_count(cx) <= 1 || pins_main_only(cx) {
            return None;
        }
        // (only a pin's own app: a running app that merely has a launcher's name and start, a browser's site window beside the
        // browser, is offered "this screen only" like any app that is not pinned)
        Some(app.pinned && self.screen_pins(cx).0.iter().any(|p| is_pin(app, p)))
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
                let key = app_icon_key(items, a);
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
            let frame = sq.compact_frame(&Frame::at_rest(&self.rest_items, rest_width), &self.slots);
            compact_frame = if host::leading_is_merged(self.mon, cx) { plan::align_leading(frame) } else { frame };
            glass.top = glass.bottom - rf_win::dock::layout::px(rf_win::dock::thin::THIN_HEIGHT, unit);
            &compact_frame.spans
        } else {
            &self.rest_items
        };
        let prefix = if thin && host::leading_is_merged(self.mon, cx) { self.compact_apps_start(sq, cx) } else { host::leading_width_on(self.mon, cx) };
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
                let (left, right) = min_target_span(glass.left, prefix + x, w, unit);
                let r = rf_win::dock::layout::edge_axes_back(rf_win::dock::layout::Rect::new(left, glass.top, right, glass.bottom), edge);
                targets.extend(a.windows.iter().map(|&h| (h, [r.left, r.top, r.right, r.bottom])));
            }
        }
        rf_win::shellhost::shellhook::set_min_targets(self.mon.0, targets);
    }

    /// How much narrower the leading row of the one island of Start and the apps is with its icons at `icon`; 0 for separate islands.
    fn lead_removed(&self, icon: f32, cx: &App) -> f32 {
        if !host::leading_is_merged(self.mon, cx) {
            return 0.0;
        }
        host::left_island_on(self.mon, cx).map_or(0.0, |row| row.read(cx).leading_compact_removed(icon, cx))
    }

    /// Where the apps begin in a compact row that shares its island with Start, dock units from the rest glass's left edge.
    fn compact_apps_start(&self, sq: &rf_win::dock::thin::Squeeze, cx: &App) -> f32 {
        let lead = self.lead_removed(sq.icon, cx);
        let apps = sq.removed_width(&self.slots, &self.rest_items);
        apps_start(host::leading_width_on(self.mon, cx), lead, apps, host::starts_at_the_edge(self.mon, cx))
    }

    /// The centre of item `ix`, device px in screen coordinates: the rest glass's left edge plus the anchor layout's distance from it.
    /// That layout is the rest one, except while a compact thin dock stays thin under the pointer, when it is the compact row the
    /// icon is drawn in (see `anchor_span`).
    fn icon_anchor_x(&self, ix: usize, cx: &App) -> Option<f32> {
        let compact_thin = !super::thin::window_titles()
            && cx.try_global::<Settings>().is_some_and(super::thin::compact_wanted)
            && super::thin::keep_thin_on_hover(self.mon, cx);
        let sq = super::thin::squeeze(self.mon, cx);
        let (x, w) = anchor_span(&self.rest_items, &self.slots, ix, compact_thin, sq, self.width())?;
        let start = if compact_thin && !sq.is_full() && host::leading_is_merged(self.mon, cx) {
            self.compact_apps_start(&sq, cx) - sq.removed_width(&self.slots, &self.rest_items) / 2.0
        } else {
            host::leading_width_on(self.mon, cx)
        };
        let glass = host::visible_glass_rect_on(self.mon, Kind::Middle, cx)?;
        Some(screen_center_x(if host::vertical(cx) { glass.top } else { glass.left }, start + x, w, host::env_on(self.mon, cx).unit()))
    }

    /// The wheel was turned over item `ix`: a running app's own sound level goes a step up or down for each notch (issue 21: "control
    /// volume level per app by scrolling over app icon"), and the icon shows the level for a moment. The level is the app's own, the one
    /// Windows' volume mixer shows; the system's level is not touched. An app that has played nothing has no level: the icon says so and
    /// nothing is changed. The audio service is asked on a worker (`rf_win::appvolume`: a few milliseconds). With
    /// `dock_scroll_volume_overall` on, the wheel turns the system's overall volume instead, by the rule the volume symbol of the right
    /// island follows, and the icon shows the system's new level (issue 3604), unless HyperIsland shows it.
    fn item_scrolled(&mut self, ix: usize, ev: &ScrollEvent, cx: &mut Context<Self>) {
        if self.drag.is_some() {
            return;
        }
        let Some(DockItem::App(a)) = self.items.get(ix) else { return };
        let a = a.clone();
        if wheel_target(cx.try_global::<Settings>(), a.running()) != WheelTarget::None {
            cx.stop_propagation();
        }
        self.app_scrolled(&a, ev, cx);
    }

    /// The wheel over the middle island outside an app icon (empty glass, separators, places): turns the system's overall volume
    /// when `dock_scroll_volume_anywhere` is enabled (issue 3770).
    fn island_scrolled(&mut self, ev: &ScrollEvent, cx: &mut Context<Self>) {
        if self.drag.is_some() || !scroll_volume_anywhere_on(cx.try_global::<Settings>()) {
            return;
        }
        let lines = match ev.delta {
            ScrollDelta::Lines(p) => if p.y != 0.0 { p.y } else { p.x },
            ScrollDelta::Pixels(p) => f32::from(p.y) / WHEEL_PX_PER_LINE,
        };
        if !self.vol_rest.0.is_empty() {
            self.vol_rest = (String::new(), 0.0);
        }
        let notches = rf_win::appvolume::take_notches(&mut self.vol_rest.1, rf_win::appvolume::notches_of_lines(lines, rf_win::appvolume::wheel_lines()));
        if notches == 0 {
            return;
        }
        let step = super::right::wheel_step(cx.try_global::<Settings>(), true);
        if let Some(right) = host::right_island_on(super::host::MonId::HOME, cx)
            && right.update(cx, |r, cx| r.volume_on_bar(notches, step, cx))
        {
            return;
        }
        let _ = super::right::turn_system_volume(notches, step, true);
    }

    /// The wheel over an app's icon, here or on the left island: its launchers are drawn from this island's list, and a level turned
    /// over one is kept here too ([`MiddleIsland::level_of`]).
    pub(super) fn app_scrolled(&mut self, a: &rf_win::dock::DockApp, ev: &ScrollEvent, cx: &mut Context<Self>) {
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
        let step = super::right::wheel_step(cx.try_global::<Settings>(), target == WheelTarget::Overall);
        if target == WheelTarget::Overall {
            // (the system's level: the right island shows it, as for the wheel over its own symbol, and no icon is covered)
            if let Some(right) = host::right_island_on(super::host::MonId::HOME, cx)
                && right.update(cx, |r, cx| r.volume_on_bar(notches, step, cx))
            {
                return;
            }
            let island = cx.try_global::<Settings>().is_some_and(|s| s.dock_hyperisland);
            // (HyperIsland's capsule already says the system's level, and the square covered the icon to say it again: issue 7632)
            if let Some((volume, muted)) = super::right::turn_system_volume(notches, step, true)
                && !island
            {
                self.volume_shown(key, Some(rf_win::appvolume::Level { volume, muted }), cx);
            }
            return;
        }
        let mine = a.windows.clone();
        // every window that has an icon on a dock (all monitors'): a sound belongs to the NEAREST process with a window
        let mut all: Vec<isize> = self.last_groups.iter().flat_map(|(_, tasks)| tasks.iter().map(|t| t.hwnd)).collect();
        all.extend(self.items.iter().filter_map(|i| if let DockItem::App(a) = i { Some(a.windows.iter().copied()) } else { None }).flatten());
        cx.spawn(async move |this, cx| {
            let level = cx.background_executor().spawn(async move { rf_win::appvolume::nudge(&mine, &all, notches, i32::from(step)) }).await;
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
        self.level_changed(cx);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(VOL_HUD_FOR).await;
            let _ = this.update(cx, |me, cx| {
                if me.vol_hud.as_ref().is_some_and(|h| h.serial == serial) {
                    me.vol_hud = None;
                    me.level_changed(cx);
                }
            });
        })
        .detach();
    }

    /// The level shown on an icon changed: this island is drawn again, and the left one, whose launchers show theirs as well.
    fn level_changed(&self, cx: &mut Context<Self>) {
        cx.notify();
        if let Some(left) = host::left_island_on(self.mon, cx) {
            App::notify(cx, left.entity_id());
        }
    }

    /// The square with the level the wheel just turned `key`'s app to, `w` px wide; `None` when no level of it is shown.
    pub(super) fn level_of(&self, key: &str, w: f32) -> Option<Div> {
        self.vol_hud.as_ref().filter(|h| h.key == key).map(|h| level_square(vol_hud_look(h.level), w))
    }

    /// The pointer came onto item `ix` (`on`) or left it: a running app's icon is what a preview belongs to.
    fn item_hover(&mut self, ix: usize, on: bool, cx: &mut Context<Self>) {
        // (no preview opens over an icon in the hand)
        if self.drag.is_some() {
            return;
        }
        // GPUI keeps its last `mouse_position` on `MouseExited`, so shrink-frame hit tests can spuriously re-fire
        // `on_hover(true)` after the pointer already moved onto another window (issue 6338).
        if on && hit::pointer_over_window(self.glass.borrow().hwnd()) == Some(false) {
            return;
        }
        // (with "Highlight" the plate follows the pointer: the island is drawn again)
        if cx.global::<Settings>().dock_hover().highlights() {
            cx.notify();
        }
        if on {
            self.hover_ix = Some(ix);
            let info = match (self.items.get(ix), self.icon_anchor_x(ix, cx)) {
                (Some(DockItem::App(a)), Some(anchor_x)) if a.running() => {
                    let s = cx.global::<crate::settings::Settings>();
                    let reach = rf_win::dock::preview::icon_reach(s.dock_magnify.strength().peak(), BASELINE + if s.dock_labels { LABEL_H } else { 0.0 });
                    Some(hover_preview::IconInfo { app: a.clone(), icon: self.icon_for(ix, 48.0, cx), icon_small: self.icon_for(ix, 16.0, cx), anchor_x, reach, glass: self.glass.clone() })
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

    /// Whether `x` (dock units) is over the shared island's leading row: Start, search and the left launchers answer their own clicks.
    fn over_leading(&self, x: f32) -> bool {
        self.rest_prefix > 0.0 && x < self.last_glass[0] + self.rest_prefix
    }

    /// A right click anywhere in the dock's window at `at` (logical px of the window): on the empty glass - or anywhere on the island
    /// with Shift held - opens the dock's menu (`island_menu`: Task Manager, the dock's quick switches). Without Shift, a click on an
    /// icon or above or below it opens that app's menu; the gap between two icons is the glass's.
    fn row_right_click(&mut self, at: Point<Pixels>, shift: bool, cx: &mut Context<Self>) {
        let at = self.on_dock_axes(at, cx);
        let taken = std::mem::take(&mut self.icon_took);
        if self.right.row_up() || self.drag.is_some() || taken {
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
        if self.over_leading(point.0) {
            return;
        }
        // the room above and below an icon is outside the icon's element (so the icon's own handler did not hear this click) but it is
        // the icon's: its menu
        if super::empty::in_gap(self.last_glass, &self.last_icons, point) {
            open_glass(self, cx);
        } else if let Some(ix) = super::empty::cell_owner(&self.last_icons, point, super::empty::rooms_top(self.last_glass), self.last_edge) {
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
                let foreground = rf_win::dock::foreground_among(&app.windows);
                if let rf_win::dock::ClickAction::Raise(h) = model::click_action(&rf_win::switcher::mru::last_used_first(&app.windows), foreground, rf_win::window::is_minimized(foreground), false) {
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
        let window = rf_win::switcher::mru::last_used_first(&app.windows).first().copied();
        std::thread::spawn(move || {
            match rf_win::dock::launch::open_files(&launch, &files) {
                Ok(true) => {}
                // (an app that opens no files: its window comes forward, as a click on its icon brings it)
                Ok(false) => {
                    log::info!("dock: {name} opens no files");
                    match window {
                        Some(hwnd) => rf_win::dock::launch::activate(hwnd),
                        None => {
                            let _ = rf_win::dock::launch::start(&launch);
                        }
                    }
                }
                Err(e) => log::warn!("dock: {name} could not open the dropped files: {e:#}"),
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
            self.click(ix, false, cx);
        }
    }

    /// A left click on item `ix`. With Shift held an app opens another instance, as on Windows' taskbar (issue 7126); a place opens as it does
    /// without it.
    fn click(&mut self, ix: usize, shift: bool, cx: &mut Context<Self>) {
        // (the button that let an icon go is not a click on it)
        if std::mem::take(&mut self.swallow_click) {
            return;
        }
        // (a click answers the question a preview asks: it goes)
        hover_preview::clicked(cx);
        match self.items.get(ix).cloned() {
            Some(DockItem::App(app)) if shift => self.another_instance(&app, cx),
            Some(DockItem::App(app)) => self.click_app(ix, app, cx),
            Some(DockItem::Place(p)) => super::actions::open_place(p, super::open_here::wish_place(self.mon, cx)),
            _ => {}
        }
    }

    /// Only the click borrows the window. Its previews and its menu still belong to rustyfiles' own icon (6700).
    pub(super) fn target_for_click(&self, app: &mut rf_win::dock::DockApp, cx: &gpui::App) {
        let default_fm = crate::DEFAULT_FM.load(std::sync::atomic::Ordering::Relaxed);
        // Catching Explorer also sends the pin to Home, even when Windows still opens folders (6392, 6700).
        let catch = cx.try_global::<Settings>().is_some_and(|s| s.catch_explorer_windows);
        if let Some(hwnd) = explorer_restore(app, default_fm, catch, || self.pin_of(app), &self.last_groups, |h| {
            rf_win::window::is_file_manager(h) && rf_win::window::is_minimized(h)
        }) {
            app.windows.push(hwnd);
        }
    }

    /// A click on an app: what it does is `model::click_action`'s, how the icon answers is `feedback::answer`'s.
    fn click_app(&mut self, ix: usize, mut app: rf_win::dock::DockApp, cx: &mut Context<Self>) {
        self.target_for_click(&mut app, cx);
        let action = super::actions::click_action(&app, cx);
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
                let here = super::open_here::wish_with(self.mon, &app, || self.pin_of(&app), cx);
                super::actions::click_app_reporting(&app, action, here, move |result| {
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
            feedback::Answer::Raise | feedback::Answer::Minimize => super::actions::click_app(&app, action),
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
        let pos = self.on_dock_axes(ev.position, cx);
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
        let bx = (f32::from(pos.x) - margin) / k - host::leading_width_on(self.mon, cx);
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
        let speed = plan::animation_speed(cx.try_global::<crate::settings::Settings>());
        let dur = if crate::settings::animations() { plan::paced(reorder::SLIDE_MS, speed) } else { 0 };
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

    /// A launcher of the left island was dragged to another place there (`from` -> `to` within `left_pins`). The island's own launchers
    /// stand first and have a list of their own in `dock-pins.json`; behind them are this island's pins that are not running, whose
    /// order is the pin list's (the running pins keep their slots). A launcher stays among its kind: dragged past the last one it
    /// stops there.
    pub(super) fn reorder_left_pin(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        let own_n = self.left_own_n(cx).min(self.left_pins.len());
        let Some(to) = left_destination(own_n, self.left_pins.len(), from, to) else { return };
        if from < own_n {
            let (app, target) = (self.left_pins[from].0.clone(), self.left_pins[to].0.clone());
            super::reorder::move_item(&mut self.left_own, from, to);
            self.apply(self.last_groups.clone(), self.last_foreground, cx);
            super::own_pins::move_left(app, target, cx);
            return;
        }
        let idle: Vec<rf_win::dock::DockApp> = self.left_pins[own_n..].iter().map(|(a, _, _)| a.clone()).collect();
        let Some(order) = left_pin_order(&self.pins, &idle, from - own_n, to - own_n) else { return };
        let before: Vec<String> = self.pins.iter().map(|p| p.name.clone()).collect();
        let placed: Vec<rf_win::dock::pinorder::Placed> = order.iter().map(|&i| rf_win::dock::pinorder::Placed::Existing(i)).collect();
        self.pins = order.iter().map(|&i| self.pins[i].clone()).collect();
        self.apply(self.last_groups.clone(), self.last_foreground, cx);
        super::own_pins::set_order(placed, before, cx);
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

    /// The middle button came up at `at` (the window's logical px): in the room round an icon it is that icon's click.
    fn row_middle_click(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.icon_took) {
            return;
        }
        let at = self.on_dock_axes(at, cx);
        let k = host::size_on(self.mon, cx);
        let point = (f32::from(at.x) / k, f32::from(at.y) / k);
        if self.over_leading(point.0) {
            return;
        }
        if let Some(ix) = super::empty::cell_owner(&self.last_icons, point, super::empty::rooms_top(self.last_glass), self.last_edge) {
            self.middle_click(ix, cx);
        }
    }

    /// A middle click on item `ix`: another instance, or with `dock_middle_click_end_task` on, the end of a running app's task
    /// (issue 4209); otherwise with `dock_middle_click_close` on, the close of its last-used window, as main's middle click does.
    fn middle_click(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(DockItem::App(app)) = self.items.get(ix) else { return };
        if middle_click_job(cx.try_global::<Settings>(), app.running()) == MiddleClick::EndTask {
            super::actions::end_task_app(rf_win::dock::winops::refs(&app.windows), app.name.clone());
            return;
        }
        let close = cx.global::<Settings>().dock_middle_click_close;
        match model::icon_middle_click(!app.windows.is_empty(), close) {
            model::IconMiddleClick::CloseLast => super::actions::close_last_window(app),
            model::IconMiddleClick::NewInstance => self.another_instance(app, cx),
        }
    }

    /// Another instance of the app, whether or not one is running: a middle click and Shift + left click.
    fn another_instance(&self, app: &rf_win::dock::DockApp, cx: &App) {
        super::actions::middle_click_app(app, super::open_here::wish_with(self.mon, app, || self.pin_of(app), cx));
    }

    /// The pin an app of this dock is started by, when it has one: what tells the app's windows from others (`model::pin_matches`).
    pub(super) fn pin_of(&self, app: &rf_win::dock::DockApp) -> Option<PinnedApp> {
        let launch = app.launch.as_ref()?;
        self.left_own.iter().chain(&self.pins).find(|p| p.launch == *launch).cloned()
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

/// Where the apps begin after a leading row of `prefix` at rest, once that row gave back `lead` and the apps' `apps`: the island gets
/// narrower around its centre, or at its far end only (`at_edge`: `host::starts_at_the_edge`).
fn apps_start(prefix: f32, lead: f32, apps: f32, at_edge: bool) -> f32 {
    prefix - lead + if at_edge { 0.0 } else { (lead + apps) / 2.0 }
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

/// The extra pointer-region boxes of a frame (icons standing out of the glass, posed icons, and the strips from each icon down to
/// the window edge), converted once from dock units into physical device pixels.
fn region_boxes(
    out_of_glass: &[[f32; 4]],
    posed: &[[f32; 4]],
    icons: &[super::empty::IconBox],
    edge: f32,
    scale: f32,
    physical: impl Fn([f32; 4]) -> [f32; 4],
) -> Vec<[f32; 4]> {
    let edge_boxes = super::empty::edge_boxes(icons, edge);
    out_of_glass.iter().chain(posed).chain(&edge_boxes).map(|b| physical(plan::to_device(*b, scale))).collect()
}

/// Extend toward the screen edge only, without taking any of the gap between icons.
fn hover_size(width: f32, height: f32, foot: f32, vertical: bool) -> (f32, f32) {
    let cross = height + foot.max(0.0);
    if vertical { (cross, width) } else { (width, cross) }
}

fn icon_count(slots: &[Slot]) -> usize {
    slots.iter().filter(|s| **s == Slot::Icon).count()
}

/// Where an item's icon can come from, best first: an app's own, then what its windows have set themselves, then its package's logo;
/// a place's own. Only when none gives a picture does the island draw the app's letter.
fn item_icons(item: &DockItem) -> Option<Vec<IconSource>> {
    match item {
        DockItem::App(a) => Some(a.icon_chain()),
        // (the program it starts, and Windows' own while that has no icon to give; issue 6649)
        DockItem::Place(p @ Place::TaskManager) => Some(super::actions::task_manager_icon().map(IconSource::File).into_iter().chain([p.icon_source()]).collect()),
        DockItem::Place(p) => Some(vec![p.icon_source()]),
        DockItem::Separator => None,
    }
}

/// The key `a`'s icon is kept under: the app's own. Two pins can be one program started in two ways (VALORANT and League of Legends are
/// both the Riot Client, with other arguments): they have one key between them, and the Dock drew the first one's picture for both
/// (Discord, 2026-12-28). Such pins are told apart by what starts them.
fn app_icon_key(items: &[DockItem], a: &rf_win::dock::DockApp) -> String {
    let same = items.iter().filter(|i| matches!(i, DockItem::App(b) if b.key == a.key)).count();
    match &a.launch {
        Some(launch) if same > 1 => format!("app:{} {launch:?}", a.key),
        _ => format!("app:{}", a.key),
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
            DockItem::App(a) => Some((app_icon_key(items, a), a.icon_chain())),
            _ => item_icons(i).and_then(|srcs| srcs.first().map(|first| (plan::icon_key(first), srcs.clone()))),
        })
        .collect()
}

/// Whether a load of the icon `key`, `asked` with these sources, still is that icon's picture: the item that has the key `now`
/// (of two that share it the first, the one `load_icons` asks for) has the same [`icon_shape`], not counting a source the load was
/// given in front (the Recycle Bin's state). An icon no item has is left to [`asks_again`] for when one comes. Pure.
fn load_stands(now: &[Option<(String, Vec<IconSource>)>], key: &str, asked: &[IconSource]) -> bool {
    now.iter().flatten().find(|(k, _)| k == key).is_none_or(|(_, srcs)| icon_shape(&asked[asked.len().saturating_sub(srcs.len())..]) == icon_shape(srcs))
}

/// Whether an item's icon is asked for again when the island's items change: `before` is the shape it had a moment ago, `None` when
/// the item was not there. An item that comes back is asked for too: its picture may have been made while another app's window stood
/// under it (a browser's site, born under the browser's id), and nothing else would ever replace it. Pure.
fn asks_again(before: Option<&(Option<&IconSource>, usize, isize)>, now: &[IconSource]) -> bool {
    before.is_none_or(|shape| *shape != icon_shape(now))
}

/// What a chain's icon can depend on, apart from the cache key: the source it starts with and the windows that can supply one. A group
/// of several windows is pictured after the app whatever its order; a lone window may bring its own. Pure.
pub(super) fn icon_shape(srcs: &[IconSource]) -> (Option<&IconSource>, usize, isize) {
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

/// Whether two items are the same app or the same place, whatever has changed about it since (its windows, their titles).
fn same_item(a: &DockItem, b: &DockItem) -> bool {
    match (a, b) {
        (DockItem::App(a), DockItem::App(b)) => feedback::key_of(a) == feedback::key_of(b),
        (DockItem::Place(a), DockItem::Place(b)) => a == b,
        _ => false,
    }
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

/// Whether two task lists give every window the same title, in whatever order the windows come (the list is in Z order). Pure.
fn same_titles(before: &[(String, Vec<Task>)], now: &[(String, Vec<Task>)]) -> bool {
    fn titles(groups: &[(String, Vec<Task>)]) -> impl Iterator<Item = (isize, &str)> {
        groups.iter().flat_map(|(_, tasks)| tasks).map(|t| (t.hwnd, t.title.as_str()))
    }
    // (most often the order is the same too, and nothing is copied or sorted)
    if titles(before).eq(titles(now)) {
        return true;
    }
    let sorted = |groups| {
        let mut all: Vec<(isize, &str)> = titles(groups).collect();
        all.sort_unstable();
        all
    };
    sorted(before) == sorted(now)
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
    // The common case needs no lowercased copies of both strings to test containment.
    let contains = if wt.is_ascii() && app.is_ascii() {
        !app.is_empty() && wt.as_bytes().windows(app.len()).any(|w| w.eq_ignore_ascii_case(app.as_bytes()))
    } else {
        wt.to_lowercase().contains(&app.to_lowercase())
    };
    if app.is_empty() || contains {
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
        let edge = host::dock_edge(cx);
        let vertical = edge.is_vertical();
        // the One bar with window titles: a row of task buttons in the thin bar, which does not grow (thin.rs)
        let titles = super::thin::window_titles();
        // the dock's size factor: the arithmetic below is in dock units, a length is drawn as units times `k`
        let k = env.size;
        let u = move |v: f32| px(v * k);
        // the middle island never grows a panel, so reusing `set_hidden` cannot fight `grow_host`; split the reason out if that ever changes.; put only the glass away (issue #1971).
        let empty = self.items.is_empty();
        self.glass.borrow_mut().set_hidden(empty);
        // the palette follows the tone (what is behind the glass), the fill below it is the island's own while the glass is not running
        let (pal, fallback) = super::host::frame_palette(&self.glass, window);
        let strength = cx.global::<Settings>().dock_hover().strength();
        // "Highlight": the icons do not grow, the one under the pointer stands on a plate as on Windows' taskbar
        let highlight = cx.global::<Settings>().dock_hover().highlights();
        // (a file drag that ended or left the window without a drop on an icon: the magnification it held goes)
        if self.drag_over && !cx.has_active_drag() {
            self.drag_over = false;
            self.drag_raise = None;
            self.pointer_left(cx);
        }
        // Reconcile pointer presence on active frames too so a mid-animation exit starts shrinking on the very next vsync (issue 6338).
        if self.presence.is_in() || self.frozen.is_some() {
            self.reconcile_pointer(false, cx);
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
        inset.margins = rf_win::dock::layout::view_margins(inset.margins.map(|v| v / k), edge);
        inset.growth /= k;
        let [ml, _, mr, mb] = inset.margins;
        // The window may be narrower than the icons want (the side islands and the screen leave it less): lay the icons out for the
        // island's real width at rest (the window less its margins), so none falls outside it.
        let size = window.viewport_size();
        self.last_view = (f32::from(size.width), f32::from(size.height));
        let (physical_w, physical_h) = (self.last_view.0 / k, self.last_view.1 / k);
        let (vw, vh) = if vertical { (physical_h, physical_w) } else { (physical_w, physical_h) };
        let real = vw - ml - mr;
        let merged = host::leading_is_merged(mon, cx);
        let prefix = host::leading_width_on(mon, cx);
        let rest_width = if merged { (real - prefix).clamp(0.0, self.width()) }
            else if real > 0.0 { real.min(self.width()) } else { self.width() };
        let rest = if titles { plan::task_rest_layout(&self.slots, &self.running_flags(), rest_width) } else { plan::rest_layout(&self.slots, rest_width) };
        let compact = !titles && cx.try_global::<Settings>().is_some_and(super::thin::compact_wanted);
        let lead_removed_full = if merged {
            host::left_island_on(mon, cx)
                .map(|row| row.read(cx).leading_compact_removed(rf_win::dock::thin::Squeeze::at(0.0).icon, cx))
                .unwrap_or(0.0)
        } else {
            0.0
        };
        let entry_width = compact.then(|| {
            (prefix - lead_removed_full + rest_width - rf_win::dock::thin::Squeeze::at(0.0).removed_width(&self.slots, &rest))
                * host::env_on(mon, cx).unit()
        });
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
        let lead_removed = if merged && compact && !sq.is_full() {
            host::left_island_on(mon, cx)
                .map(|row| row.read(cx).leading_compact_removed(sq.icon, cx))
                .unwrap_or(0.0)
        } else {
            0.0
        };
        let prefix_base = (prefix - lead_removed).max(0.0);
        let raw_lead_grow = if merged && !titles && height > 0.0 && strength != magnify::Strength::Off {
            pointer
                .and_then(|x| host::left_island_on(mon, cx).map(|row| row.read(cx).leading_magnify_extra(x + prefix_base, height, strength, sq.icon, compact, cx)))
                .unwrap_or(0.0)
        } else {
            0.0
        };
        let max_lead_grow = inset.growth + (rest_width * 0.35).min(48.0);
        let lead_grow = raw_lead_grow.min(max_lead_grow).max(0.0);
        let lead_ratio = if raw_lead_grow > 0.001 { lead_grow / raw_lead_grow } else { 1.0 };
        let prefix_now = prefix_base + lead_grow;
        let frame = match pointer {
            Some(x) if height > 0.0 && strength != magnify::Strength::Off => {
                let x = if compact {
                    let shift = if merged { sq.removed_width(&self.slots, &rest) / 2.0 } else { 0.0 };
                    sq.rest_pointer_x(x + shift, rest_width, &self.slots, &rest)
                } else { x };
                let limit = if merged { (rest_width + inset.growth - lead_grow).max(0.0) } else { rest_width + 2.0 * inset.growth };
                if merged && lead_grow > 0.0 && limit < rest_width {
                    let sizes: Vec<f32> = self.slots.iter().zip(&rest)
                        .filter(|(s, _)| **s == Slot::Icon)
                        .map(|(_, &(sx, sw))| sw * magnify::factor(x - (sx + sw / 2.0), strength, height))
                        .collect();
                    Frame { spans: magnify::fit(&self.slots, &sizes, limit), left: 0.0, width: limit }
                } else {
                    magnify::frame(&self.slots, &rest, rest_width, x, height, strength, limit)
                }
            }
            _ => Frame::at_rest(&rest, rest_width),
        };
        // with the names under the icons the icons stand a line higher (issue 137)
        let labels = !titles && cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_labels);
        // the task buttons' titles at the size the user chose (12 unless chosen), kept within what the 32 high button holds
        let title_size = f32::from(
            cx.try_global::<crate::settings::Settings>().map_or(crate::settings::DOCK_WINDOW_TITLE_SIZE, |s| s.dock_window_title_size).clamp(10, 16),
        );
        // (the full dock's is `BASELINE`; a thin one stands its icons lower, in the middle of its lower glass)
        let baseline = sq.foot() + if labels { LABEL_H } else { 0.0 };
        let frame = if merged { plan::align_leading(frame) } else { frame };
        let app_removed = if compact && !sq.is_full() { sq.removed_width(&self.slots, &frame.spans) } else { 0.0 };
        // Centre the compacted island symmetrically in both Separate islands and One island (RightIsland follows our trailing edge).
        // The island that begins at the screen's edge keeps that end where it is.
        let compact_shift = if merged && compact && !sq.is_full() {
            apps_start(0.0, 0.0, lead_removed + app_removed, host::starts_at_the_edge(mon, cx))
        } else {
            0.0
        };
        // App geometry is still relative to the app row; everything that uses window coordinates gets the same leading offset.
        inset.margins[0] += compact_shift + prefix_now;
        let mut pic = if titles {
            // (the thin glass, as `thin::picture` lays it at the thin end, with the buttons where the layout put them)
            plan::DockPicture {
                glass: [ml, inset.margins[1] + MIDDLE_HEIGHT - rf_win::dock::thin::THIN_HEIGHT, rest_width, rf_win::dock::thin::THIN_HEIGHT],
                items: frame.spans.iter().map(|&(x, w)| (ml + x, w)).collect(),
                out_of_glass: Vec::new(),
            }
        } else if compact {
            let mut margins = inset.margins;
            if merged {
                margins[0] -= app_removed / 2.0;
            }
            super::thin::compact_picture(&frame, &self.slots, margins, baseline, &sq)
        } else {
            super::thin::picture(&frame, &self.slots, inset.margins, baseline, &sq)
        };
        pic.glass[0] -= prefix_now;
        pic.glass[2] += prefix_now;
        if self.rest_items != rest || self.rest_prefix != prefix {
            self.rest_prefix = prefix;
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
        // (from the axes everything above is worked out in, the edge at the bottom, to the window's own, device px)
        let physical = |b: [f32; 4]| rf_win::dock::layout::view_box(b, (physical_w * scale, physical_h * scale), edge);
        let boxes = region_boxes(&pic.out_of_glass, &posed, &self.last_icons, vh, scale, &physical);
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
        let leading = if prefix > 0.0 {
            host::left_island_on(mon, cx).map(|row| {
                let end_px = (glass_px[1] + glass_px[3]) / env.scale;
                row.update(cx, |v, _| {
                    v.set_shared_room(prefix * k, glass_h);
                    v.set_shared_magnify(pointer.map(|x| x + prefix_base), height * lead_ratio, strength, sq.icon, compact, baseline);
                });
                // (from the window's side facing the desktop to the glass's foot; the row stands its icons at the foot, `left.rs`)
                let [x, y, w, h] = physical([pic.glass[0] * scale, 0.0, prefix_now * scale, end_px * env.scale]).map(|v| px(v / env.scale));
                div().absolute().left(x).top(y).w(w).h(h).child(row)
            })
        } else { None };
        let physical_glass = physical(glass_px);
        let unified_solid = host::unified_solid(cx);
        let r_px = rf_win::dock::layout::px(radius(), scale) as f32;
        let mut boxes = boxes;
        if lead_grow > 0.0 {
            let pop = (ICON_REST * (strength.peak() - 1.0) * height * lead_ratio + 4.0) * scale;
            let lead_y = (glass_px[1] - pop).max(0.0);
            boxes.push(physical([glass_px[0], lead_y, prefix_now * scale, glass_px[3] + (glass_px[1] - lead_y)]));
        }
        // In One island solid mode, square off the trailing Win32 hit-region corners so the seam against RightIsland never pinches.
        if unified_solid {
            let strip_w = r_px.min(glass_px[2] * 0.5);
            boxes.push(physical([glass_px[0] + glass_px[2] - strip_w, glass_px[1], strip_w, glass_px[3]]));
        }
        // the New Year's snow on the glass as it is drawn in this frame (seasonal.rs); none while the merged bar has taken the glass
        let snow = (!empty && crate::seasonal::on_dock(cx) && !self.glass.borrow().merged() && !super::snow_strip::covers(mon, cx))
            .then(|| crate::seasonal::snow_cap(Some(physical_glass.map(|v| v / env.scale)), r_px / env.scale, pal.mix < 0.5));
        let parts = hit::parts(physical_glass, r_px, &boxes, (physical_w * scale).round() as i32, (physical_h * scale).round() as i32);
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
            let task_foot = mb + (rf_win::dock::thin::THIN_HEIGHT - plan::TASK_BTN_H) / 2.0 + up;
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
                    .map(|d| stand(d, edge, u(x), u(mb + baseline + (ICON_REST - 36.0) * sq.icon / 2.0)))
                    .when(!vertical, |d| d.w(u(w)).h(u(36. * sq.icon)))
                    .when(vertical, |d| d.h(u(w)).w(u(36. * sq.icon)))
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
                        // (the badge at the top right, the attention dot at the bottom right, as on the big icons: issue 3215)
                        .when_some(badge, |d, (img, side)| d.child(gpui::img(img).absolute().top(u(-1.0)).right(u(-1.0)).size(u(side))))
                        .when(wants, |d| {
                            let r = (icon_side * 0.34).clamp(6.0, 9.0);
                            d.child(div().absolute().bottom(u(-1.0)).right(u(-1.0)).size(u(r)).rounded_full().bg(look::attention_dot().hsla()).border(u(1.0)).border_color(gpui::hsla(0., 0., 1., 0.9)))
                        });
                    let hover_bg = pal.hover_fill().hsla();
                    // Worked out once per cell: the accessibility label and the visible title are the same words.
                    let title = task_button_title(item, &self.last_groups, self.last_foreground);
                    rf_ui::a11y::toggle_button(div().id(("dock-item", ix)), title.clone(), in_front)
                        .absolute()
                        .left(u(0.0))
                        .bottom(u(task_foot))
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
                                    .child(title),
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
                                let accent = cx.try_global::<look::Env>().map_or(0x0078D4, |e| e.accent);
                                let use_accent = cx.try_global::<Settings>().is_some_and(|s| s.dock_active_accent);
                                (look::running_mark_color(pal, wide, accent, use_accent).hsla(), 1.0)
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
                        .on_click(cx.listener(move |me, ev, _, cx| {
                            if !super::left::is_left_click(ev) { return; }
                            // (the click is the icon's: `released_at`, which comes next, does not make another of the same press)
                            me.press_at = None;
                            me.click(ix, ev.modifiers().shift, cx)
                        }))
                        .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_fill))
                        .on_drag_move::<ExternalPaths>(cx.listener(move |me, ev: &DragMoveEvent<ExternalPaths>, _, cx| {
                            me.drag_over_icon(ix, ev.bounds.contains(&ev.event.position), cx)
                        }))
                        .on_drop(cx.listener(move |me, paths: &ExternalPaths, _, cx| me.files_dropped(ix, paths.paths().to_vec(), cx)))
                        .on_mouse_up(MouseButton::Right, cx.listener(move |me, ev: &MouseUpEvent, _, cx| {
                            if ev.modifiers.shift {
                                return;
                            }
                            me.icon_took = true;
                            me.right_click(ix, cx);
                        }))
                        .on_mouse_up(MouseButton::Middle, cx.listener(move |me, _, _, cx| {
                            me.icon_took = true;
                            me.middle_click(ix, cx)
                        }))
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
                    // an app whose window asks for attention (Discord on a message): a dot at the icon's bottom right, inside its box
                    let wants = matches!(item, DockItem::App(a) if self.wanting.contains(&a.key));
                    let dot = wants.then(|| (w * 0.26).clamp(7.0, 14.0) * posed / w);
                    // the badge the app put on its taskbar button (a chat's unread count), at the icon's top right: the outer side of the
                    // icon on a dock at the bottom and on one at the right, as macOS draws it (issue 3215). The attention dot took the
                    // bottom right in its place, so an app with both (Discord with an unread count, flashing) shows both
                    let badge = match item {
                        DockItem::App(a) => self.badges.iter().find(|p| p.key == a.key).and_then(|p| {
                            let (k, side) = rf_win::dock::badges::drawn(p.src, posed * scale, p.images.len() as u32);
                            p.images.get(k.max(1) as usize - 1).map(|img| (img.clone(), side / scale))
                        }),
                        _ => None,
                    };
                    let has_marks = badge.is_some() || dot.is_some();
                    let marks = |d: gpui::Div| {
                        d.when_some(badge, |d, (img, side)| d.child(gpui::img(img).absolute().top(u(0.0)).right(u(0.0)).size(u(side))))
                            .when_some(dot, |d, r| {
                                d.child(
                                    div()
                                        .absolute()
                                        .bottom(u(0.0))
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
                        marks(hang(div().absolute(), edge, u(dx - g), u(-up - g)).w(u(w + 2.0 * g)).h(u(w + 2.0 * g)).opacity(opacity).child(picture)).into_any_element()
                    };
                    // the plate under the icon the pointer is on ("Highlight"): a little bigger than the icon, drawn first, under the picture.
                    // It must stay on the glass: the window shows nothing outside its region (the glass and the icons' boxes, `hit`), so
                    // across the dock it reaches no further than the glass does from the icon; on a thin dock that is little or nothing.
                    let plate = (highlight && self.hover_ix == Some(ix) && self.drag.is_none()).then(|| {
                        let (along, toward_edge, away) = highlight_pads(w, baseline, glass_h / k);
                        let (pw, ph) = (w + 2.0 * along, w + away + toward_edge);
                        div()
                            .absolute()
                            .map(|d| hang(d, edge, u(-along), u(-away)))
                            .when(!vertical, |d| d.w(u(pw)).h(u(ph)))
                            .when(vertical, |d| d.h(u(pw)).w(u(ph)))
                            .rounded(u(4.0))
                            .bg(pal.hover_fill().hsla())
                    });
                    rf_ui::a11y::toggle_button(div().id(("dock-item", ix)), item_name(item), in_front)
                        .absolute()
                        .map(|d| stand(d, edge, u(0.0), u(mb + baseline)))
                        .w(u(w))
                        .h(u(w))
                        .cursor_pointer()
                        .children(plate)
                        .child(picture)
                        // The sound level over the picture, inside the icon's own box (the window's shape is cut around the icons: nothing
                        // may be drawn outside them): the symbol, the number and a thin bar, light on a dark plate in either theme.
                        .when_some(hud, |d, look| d.child(level_square(look, w * k)))
                        // the app's name under it, at the icon's resting size (the name does not grow with the icon)
                        .when(labels && !held, |d| {
                            // (as wide as an icon and a little of the gap: two names never touch)
                            let lw = if compact { rest[ix].1 * sq.icon + 2.0 } else { ICON_REST + 2.0 };
                            d.child(
                                div()
                                    .absolute()
                                    // (between the icon and the dock's edge: over the icon on a top dock)
                                    .map(|d| if edge == DockEdge::Top { d.bottom(u(w + 1.0)) } else { d.top(u(w + 1.0)) })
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
                                let accent = cx.try_global::<look::Env>().map_or(0x0078D4, |e| e.accent);
                                let use_accent = cx.try_global::<Settings>().is_some_and(|s| s.dock_active_accent);
                                (look::running_mark_color(pal, wide, accent, use_accent).hsla(), 1.0)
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
                            d.child(stand(div().absolute(), edge, u((w - dw) / 2.0), u(-DOT_DROP - if labels { LABEL_H } else { 0.0 })).when(!vertical, |d| d.w(u(dw)).h(u(dh))).when(vertical, |d| d.w(u(dh)).h(u(dw))).rounded_full().bg(color))
                        })
                        .on_mouse_down(MouseButton::Left, cx.listener(move |me, ev: &MouseDownEvent, _, cx| me.item_pressed(ix, ev.position, cx)))
                        .on_click(cx.listener(move |me, ev, _, cx| {
                            if !super::left::is_left_click(ev) { return; }
                            // (the click is the icon's: `released_at`, which comes next, does not make another of the same press)
                            me.press_at = None;
                            me.click(ix, ev.modifiers().shift, cx)
                        }))
                        // files dragged from anywhere and let go on an app: the app opens them (issue 41); the icon takes the dock's
                        // quiet highlight while they are over it
                        .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_fill))
                        // files held over a running app bring its window forward after a moment, to be let go there
                        .on_drag_move::<ExternalPaths>(cx.listener(move |me, ev: &DragMoveEvent<ExternalPaths>, _, cx| {
                            me.drag_over_icon(ix, ev.bounds.contains(&ev.event.position), cx)
                        }))
                        .on_drop(cx.listener(move |me, paths: &ExternalPaths, _, cx| me.files_dropped(ix, paths.paths().to_vec(), cx)))
                        .on_mouse_up(MouseButton::Right, cx.listener(move |me, ev: &MouseUpEvent, _, cx| {
                            // Shift+Right-click bubbles up to `row_right_click` to open the dock's own menu.
                            if ev.modifiers.shift {
                                return;
                            }
                            me.icon_took = true;
                            me.right_click(ix, cx);
                        }))
                        .on_mouse_up(MouseButton::Middle, cx.listener(move |me, _, _, cx| {
                            me.icon_took = true;
                            me.middle_click(ix, cx)
                        }))
                        .on_scroll(cx.listener(move |me, ev: &ScrollEvent, _, cx| me.item_scrolled(ix, ev, cx)))
                        .into_any_element()
                }
            };
            // Windows already gives the strip under the icon to this row (empty::edge_boxes).
            // One hover target for both parts keeps the preview open across the running mark.
            // Presses and drops still go to the original child and the row, including gap double clicks.
            let cell = if matches!(item, DockItem::Separator) {
                cell
            } else {
                let (along, height, foot) = if titles {
                    (x + dx, plan::TASK_BTN_H, task_foot)
                } else {
                    (x, w, mb + baseline)
                };
                let (width, height) = hover_size(w, height, foot, vertical);
                div()
                    .id(("dock-hover", ix))
                    .absolute()
                    .map(|d| stand(d, edge, u(along), u(0.0)))
                    .w(u(width))
                    .h(u(height))
                    .cursor_pointer()
                    .on_hover(cx.listener(move |me, on: &bool, _, cx| me.item_hover(ix, *on, cx)))
                    .child(cell)
                    .into_any_element()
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
        let [glass_x, glass_y, glass_w, glass_down] = physical([pic.glass[0] * scale, pic.glass[1] * scale, pic.glass[2] * scale, glass_px[3]]).map(|v| px(v / env.scale));
        let fill = (fallback && !empty).then(|| {
            let r = u(radius());
            let (fx, fy, fw, fh) = if unified_solid {
                let x0 = physical_glass[0].round();
                let y0 = physical_glass[1].round();
                let x1 = (physical_glass[0] + physical_glass[2]).round();
                let y1 = (physical_glass[1] + physical_glass[3]).round();
                (px(x0 / env.scale), px(y0 / env.scale), px((x1 - x0) / env.scale), px((y1 - y0) / env.scale))
            } else {
                // (flush on a solid bar in the app's theme the fill starts one pixel further in: `host::bar_line_side`)
                let mut at = [glass_x, glass_y, glass_w, glass_down];
                if let Some(side) = host::bar_line_side(cx) {
                    if side < 2 {
                        at[side] = at[side] + px(1.);
                    }
                    at[2 + side % 2] = at[2 + side % 2] - px(1.);
                }
                (at[0], at[1], at[2], at[3])
            };
            div()
                .absolute()
                .left(fx)
                .top(fy)
                .w(fw)
                .h(fh)
                // (the full-width bar is square, as its window's region is: see `hit_radius`)
                .when(!unified_solid, |d| d.rounded(r))
                .when(unified_solid && !vertical, |d| d.rounded_l(r))
                .when(unified_solid && vertical, |d| d.rounded_t(r))
                .bg(pal.fallback_fill().hsla())
        });
        div()
            .size_full()
            .text_size(u(13.))
            .text_color(pal.text().hsla())
            .children(fill)
            .children(snow)
            .child(super::drop_hint::end_lost_drag())
            // where an icon in the hand can go: outlined while it is held, lit under the pointer (nothing at rest: `drop_hint.rs`)
            .children(super::drop_hint::overlay(super::drop_hint::middle(cx), pal, Some([glass_x, glass_y, glass_w, glass_down]), u(radius()), false))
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
                        let strength = cx.global::<Settings>().dock_hover().strength();
                        // (dock units from the rest island's left edge)
                        let k = host::size_on(mon, cx);
                        // (the pointer is on the dock: a thin dock grows now, not at the next look at the cursor)
                        super::thin::pointer_on_island(mon, cx);
                        let (p, margin) = if vertical { (ev.position.y, 1) } else { (ev.position.x, 0) };
                        let x = (f32::from(p) - host::insets_on(mon, Kind::Middle, cx).margins[margin]) / k - (compact_shift + prefix_base);
                        me.pointer_moved(x, strength, ev.pressed_button.is_some(), cx);
                    }))
                    .on_mouse_down(MouseButton::Right, cx.listener(|me, _, _, cx| me.right_down(cx)))
                    .on_scroll(cx.listener(|me, ev: &ScrollEvent, _, cx| me.island_scrolled(ev, cx)))
                    .on_mouse_up(MouseButton::Right, cx.listener(|me, ev: &MouseUpEvent, _, cx| me.row_right_click(ev.position, ev.modifiers.shift, cx)))
                    .on_mouse_up(MouseButton::Middle, cx.listener(|me, ev: &MouseUpEvent, _, cx| me.row_middle_click(ev.position, cx)))
                    .on_mouse_down(MouseButton::Left, cx.listener(|me, ev: &MouseDownEvent, _, cx| me.pressed_at(ev.position, ev.click_count, cx)))
                    .on_mouse_up(MouseButton::Left, cx.listener(|me, ev: &MouseUpEvent, _, cx| me.released_at(ev.position, ev.modifiers.shift, cx)))
                    .on_mouse_up_out(MouseButton::Left, cx.listener(|me, ev: &MouseUpEvent, _, cx| me.released_at(ev.position, ev.modifiers.shift, cx)))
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
                        let strength = cx.global::<Settings>().dock_hover().strength();
                        let k = host::size_on(mon, cx);
                        super::thin::pointer_on_island(mon, cx);
                        let (p, margin) = if vertical { (ev.event.position.y, 1) } else { (ev.event.position.x, 0) };
                        let x = (f32::from(p) - host::insets_on(mon, Kind::Middle, cx).margins[margin]) / k - (compact_shift + prefix_base);
                        me.pointer_moved(x, strength, false, cx);
                    }))
                    .children(leading)
                    .children(cells),
            )
    }
}

/// The "Highlight" plate's margins around an icon of side `w` (dock units): along the dock, toward the screen edge the dock stands at,
/// and away from it. Windows' taskbar puts a 24 px icon on a 40 px plate, so the margin is about a third of the icon; along the dock it
/// stops short of the next icon (`icon_gap()` apart). The icon stands `baseline` above the glass's edge and the glass is `glass_h` high:
/// across the dock the plate keeps `PLATE_INSET` inside the glass, as Windows' plate keeps inside the taskbar, and what would stand out
/// of the glass would not be shown anyway (a thin dock leaves little room).
fn highlight_pads(w: f32, baseline: f32, glass_h: f32) -> (f32, f32, f32) {
    const PLATE_INSET: f32 = 2.0;
    let along = (w * 0.33).clamp(4.0, (rf_win::dock::layout::icon_gap() * 0.8).max(4.0));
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

/// The places one monitor's middle island leaves out. With `dock_places_main_only` a dock that is not on the main monitor has
/// neither, whatever the two hide switches say; the main dock only follows those switches.
fn hidden_places(s: &Settings, home: bool) -> model::HiddenPlaces {
    if !home && s.dock_places_main_only {
        return model::HiddenPlaces::ALL;
    }
    model::HiddenPlaces { recycle_bin: s.dock_hide_recycle_bin, downloads: s.dock_hide_downloads }
}

/// Where the left island's launcher `from` lands when it is let go at `to`: within its own kind, the `own_n` launchers that are the
/// island's own or the idle pins behind them. `None` when that is where it is.
fn left_destination(own_n: usize, len: usize, from: usize, to: usize) -> Option<usize> {
    if from >= len {
        return None;
    }
    let (first, last) = if from < own_n { (0, own_n - 1) } else { (own_n, len - 1) };
    Some(to.clamp(first, last)).filter(|to| *to != from)
}

/// Computes the new permutation of `pins` indices when `left_apps[from]` is moved to `left_apps[to]`,
/// keeping every running pin (and any pin not in `left_apps`) at its original slot.
fn left_pin_order(pins: &[PinnedApp], left_apps: &[rf_win::dock::DockApp], from: usize, to: usize) -> Option<Vec<usize>> {
    if from >= left_apps.len() || to >= left_apps.len() || from == to {
        return None;
    }
    let mut slots: Vec<usize> = Vec::with_capacity(left_apps.len());
    let mut search_from = 0usize;
    for app in left_apps {
        let rel = pins[search_from..].iter().position(|p| p.name == app.name && Some(&p.launch) == app.launch.as_ref())?;
        let idx = search_from + rel;
        slots.push(idx);
        search_from = idx + 1;
    }
    let mut moved = slots.clone();
    super::reorder::move_item(&mut moved, from, to);
    let mut order: Vec<usize> = (0..pins.len()).collect();
    for (&slot, &picked) in slots.iter().zip(&moved) {
        order[slot] = picked;
    }
    Some(order)
}

/// The Windows File Explorer pin and the file manager it opens have different app ids. With no Explorer window the pin
/// would start again and add a Home tab (6700). Ask the window now: a quick click can beat the next task list.
fn explorer_restore(
    app: &rf_win::dock::DockApp,
    default_fm: bool,
    catch: bool,
    pin: impl FnOnce() -> Option<PinnedApp>,
    groups: &[(String, Vec<Task>)],
    minimized_browser: impl Fn(isize) -> bool,
) -> Option<isize> {
    if !(default_fm || catch) || !app.pinned || app.running() || app.key != "microsoft.windows.explorer" {
        return None;
    }
    // The shell pin has no file target. Never take over a shortcut to a particular folder or command.
    if pin()?.exe.is_some() {
        return None;
    }
    // The Store can group the same windows by package id. Match the Dock's own executable then, so an
    // installed copy and a portable one running beside it do not restore each other's windows.
    let (_, tasks) = groups.iter().find(|(id, _)| id == crate::installer::window_app_id()).or_else(|| {
        let exe = std::env::current_exe().ok()?;
        groups.iter().find(|(_, tasks)| tasks.iter().any(|t| t.exe.as_ref() == Some(&exe)))
    })?;
    let windows: Vec<_> = tasks.iter().map(|t| t.hwnd).filter(|&h| minimized_browser(h)).collect();
    rf_win::switcher::mru::last_used_first(&windows).first().copied()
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

/// The pins a dock merges its windows with: the whole list less the pins another screen's dock holds (`elsewhere`). The list itself when
/// there are none, which is nearly always: this runs at every change of the windows.
fn pins_here<'a>(pins: &'a [PinnedApp], elsewhere: &[&PinnedApp]) -> std::borrow::Cow<'a, [PinnedApp]> {
    if elsewhere.is_empty() { pins.into() } else { pins.iter().filter(|p| !elsewhere.iter().any(|e| *e == *p)).cloned().collect() }
}

/// Settings › Dock › "Pinned apps on the main screen only" (`dock_pins_main_only`, issue 1644).
fn pins_main_only(cx: &App) -> bool {
    cx.try_global::<Settings>().is_some_and(|s| s.dock_pins_main_only)
}

/// The pins given to one screen (`given`, each with the dock that holds it), told apart for one dock, the main one (`home`) or the
/// one on the monitor `name`: the ones it holds, and the ones another dock holds. With the pins on the main screen only
/// (`main_only`, issue 1644) none of either: that setting says where every pin is, the ones given to another screen too, so the
/// main dock has the whole list and the others have no idle pin. The screens stay in the file for when it is switched off.
fn split_given<'a>(given: &'a [(PinnedApp, Option<String>)], home: bool, name: Option<&str>, main_only: bool) -> (Vec<&'a PinnedApp>, Vec<&'a PinnedApp>) {
    if main_only {
        return (Vec::new(), Vec::new());
    }
    // borrowed, not cloned: this runs at every change of the windows, and a pin is several strings
    let (mut here, mut elsewhere) = (Vec::new(), Vec::new());
    for (pin, dock) in given {
        if if home { dock.is_none() } else { dock.is_some() && dock.as_deref() == name } {
            here.push(pin);
        } else {
            elsewhere.push(pin);
        }
    }
    (here, elsewhere)
}

/// Whether an app of the island is this pin's (`model::merge` gives a pin's app the pin's name and what it starts).
fn is_pin(app: &rf_win::dock::DockApp, pin: &PinnedApp) -> bool {
    app.name == pin.name && app.launch.as_ref() == Some(&pin.launch)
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
    use super::pins_here;
    use super::split_idle_pins;
    use super::split_own_left;
    use super::take_idle_pins;

    #[test]
    fn a_thin_island_at_the_screens_edge_keeps_its_left_end() {
        // Start and search take 260 at rest; thin, they give back 32 and the apps 272
        assert_eq!(super::apps_start(260.0, 32.0, 272.0, true), 228.0);
        assert_eq!(super::apps_start(260.0, 32.0, 272.0, false), 380.0, "the island in the middle gets narrower on both sides");
        // the shift of the glass itself
        assert_eq!(super::apps_start(0.0, 0.0, 304.0, true), 0.0);
        assert_eq!(super::apps_start(0.0, 0.0, 304.0, false), 152.0);
        assert_eq!(super::apps_start(260.0, 0.0, 0.0, true), super::apps_start(260.0, 0.0, 0.0, false), "the full dock is the same");
    }

    #[test]
    fn the_places_are_on_the_main_docks_only_when_asked() {
        use super::{Settings, hidden_places, model::HiddenPlaces};
        let off = Settings::default();
        assert_eq!(hidden_places(&off, true), HiddenPlaces::NONE);
        assert_eq!(hidden_places(&off, false), HiddenPlaces::NONE, "off: every dock has both");
        let on = Settings { dock_places_main_only: true, ..Default::default() };
        assert_eq!(hidden_places(&on, true), HiddenPlaces::NONE);
        assert_eq!(hidden_places(&on, false), HiddenPlaces::ALL);
        let no_bin = Settings { dock_hide_recycle_bin: true, ..on };
        assert_eq!(hidden_places(&no_bin, true), HiddenPlaces { recycle_bin: true, downloads: false }, "the main dock still follows the hide switches");
        assert_eq!(hidden_places(&no_bin, false), HiddenPlaces::ALL);
    }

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
    fn a_window_with_another_title_is_another_picture_and_another_order_is_not() {
        use rf_win::tasklist::Task;
        let task = |hwnd: isize, title: &str| Task { hwnd, title: title.into(), pid: 1, exe: None, app_id: None, minimized: false, relaunch: None };
        let before = vec![("a".to_string(), vec![task(1, "one"), task(2, "two")]), ("b".to_string(), vec![task(3, "three")])];
        // the same windows in another order (another one came to the front): nothing to paint again
        let reordered = vec![("b".to_string(), vec![task(3, "three")]), ("a".to_string(), vec![task(2, "two"), task(1, "one")])];
        assert!(super::same_titles(&before, &reordered));
        // one window has another title
        let renamed = vec![("a".to_string(), vec![task(1, "one"), task(2, "2")]), ("b".to_string(), vec![task(3, "three")])];
        assert!(!super::same_titles(&before, &renamed));
        // a window more or less is another list
        assert!(!super::same_titles(&before, &before[..1]));
    }

    #[test]
    fn task_button_title_shows_window_title_and_app_name() {
        assert_eq!(format_task_title(Some("notes.rs - Visual Studio Code"), "Visual Studio Code"), "notes.rs - Visual Studio Code");
        assert_eq!(format_task_title(Some("draft.md"), "Notepad"), "draft.md - Notepad");
        assert_eq!(format_task_title(Some("DRAFT.MD - notepad"), "Notepad"), "DRAFT.MD - notepad");
        assert_eq!(format_task_title(Some("   "), "Explorer"), "Explorer");
        assert_eq!(format_task_title(None, "Explorer"), "Explorer");
    }

    #[test]
    fn a_left_launcher_stays_among_its_own_kind() {
        use super::left_destination;
        // two of the island's own, then three idle pins
        assert_eq!(left_destination(2, 5, 0, 1), Some(1));
        assert_eq!(left_destination(2, 5, 0, 4), Some(1), "past its own kind it stops at the last one");
        assert_eq!(left_destination(2, 5, 1, 3), None);
        assert_eq!(left_destination(2, 5, 4, 0), Some(2));
        assert_eq!(left_destination(2, 5, 2, 0), None);
        assert_eq!(left_destination(0, 3, 2, 0), Some(0));
        assert_eq!(left_destination(0, 0, 0, 0), None);
    }

    #[test]
    fn left_pin_order_reorders_idle_pins_around_running_slots_and_same_names() {
        use rf_win::dock::{DockApp, IconSource, Launch, PinnedApp};
        let app_pin = |name: &str, exe: &str| PinnedApp {
            name: name.into(),
            aumid: None,
            exe: Some(exe.to_lowercase()),
            launch: Launch::Exe { path: std::path::PathBuf::from(exe), args: String::new() },
            icon: IconSource::File(std::path::PathBuf::from(exe)),
        };
        let to_dock = |p: &PinnedApp| DockApp {
            key: p.exe.clone().unwrap_or_else(|| p.name.to_lowercase()),
            name: p.name.clone(),
            pinned: true,
            launch: Some(p.launch.clone()),
            icon: p.icon.clone(),
            windows: Vec::new(),
            active: false,
        };
        let p0 = app_pin("Browser", r"C:\apps\browser_a.exe");
        let running = app_pin("Discord", r"C:\apps\discord.exe");
        let p1 = app_pin("Browser", r"C:\apps\browser_b.exe");
        let p2 = app_pin("Calc", r"C:\apps\calc.exe");
        let pins = vec![p0.clone(), running.clone(), p1.clone(), p2.clone()];
        let left = vec![to_dock(&p0), to_dock(&p1), to_dock(&p2)];
        // Move third left pin (Calc, pin index 3) before first left pin (Browser A, pin index 0); Discord stays at index 1.
        let order = super::left_pin_order(&pins, &left, 2, 0).expect("valid reorder");
        assert_eq!(order, vec![3, 1, 0, 2]);
        assert_eq!(super::left_pin_order(&pins, &left, 1, 1), None);
        assert_eq!(super::left_pin_order(&pins, &left, 5, 0), None);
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
    fn a_click_that_waited_finds_its_own_item_again() {
        use super::same_item;
        use rf_win::dock::IconSource;
        let app = |key: &str, name: &str| DockItem::App(rf_win::dock::DockApp { key: key.into(), name: name.into(), pinned: false, launch: None, icon: IconSource::Packaged(key.into()), windows: Vec::new(), active: false });
        assert!(same_item(&app("a", "A"), &app("a", "A - changed")));
        assert!(!same_item(&app("a", "A"), &app("b", "A")));
        let (bin, downloads) = (DockItem::Place(Place::RecycleBin), DockItem::Place(Place::Downloads));
        assert!(same_item(&bin, &bin) && !same_item(&bin, &downloads), "the places have no key of their own, but are told apart");
        assert!(!same_item(&bin, &DockItem::Separator));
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
    fn a_pin_given_to_one_screen_is_only_a_running_app_on_another_screens_dock() {
        use rf_win::dock::{IconSource, Launch, PinnedApp};
        let pin = |id: &str| PinnedApp { name: id.into(), aumid: Some(id.into()), exe: None, launch: Launch::Packaged(id.into()), icon: IconSource::Packaged(id.into()) };
        let task = |hwnd: isize, id: &str| Task { hwnd, title: id.into(), pid: hwnd as u32, exe: None, app_id: Some(id.into()), minimized: false, relaunch: None };
        let apps = |items: &[DockItem]| items.iter().filter_map(|i| match i { DockItem::App(a) => Some((a.key.clone(), a.pinned)), _ => None }).collect::<Vec<_>>();
        let elsewhere_pin = pin("b");
        let (pins, elsewhere) = (vec![pin("a"), pin("b"), pin("c")], [&elsewhere_pin]);
        // "b" is another screen's: idle it is not on this dock; a window of it here is a running app after the pinned ones, not the pin
        assert_eq!(apps(&model::merge(&pins_here(&pins, &elsewhere), Vec::new(), 0)), [("a".to_string(), true), ("c".to_string(), true)]);
        let open = vec![("b".to_string(), vec![task(2, "b")])];
        assert_eq!(apps(&model::merge(&pins_here(&pins, &elsewhere), open, 0)), [("a".to_string(), true), ("c".to_string(), true), ("b".to_string(), false)]);
        // with no such pin the list is the island's own
        assert!(matches!(pins_here(&pins, &[]), std::borrow::Cow::Borrowed(_)));
    }

    #[test]
    fn the_pins_on_the_main_screen_only_are_all_on_the_main_dock_whatever_screen_they_were_given_to() {
        use rf_win::dock::{IconSource, Launch, PinnedApp};
        let pin = |id: &str| PinnedApp { name: id.into(), aumid: Some(id.into()), exe: None, launch: Launch::Packaged(id.into()), icon: IconSource::Packaged(id.into()) };
        let apps = |items: &[DockItem]| items.iter().filter_map(|i| match i { DockItem::App(a) => Some(a.key.clone()), _ => None }).collect::<Vec<_>>();
        // "a" is every dock's, "b" the left monitor's, "c" the main one's
        let pins = vec![pin("a"), pin("b"), pin("c")];
        let given = [(pin("b"), Some("left".to_string())), (pin("c"), None)];
        // what a dock shows with nothing running: the pins it merges, less the idle ones the setting takes from another monitor's
        let shown = |home: bool, name: Option<&str>, main_only: bool| {
            let (_, elsewhere) = super::split_given(&given, home, name, main_only);
            let mut items = model::merge(&pins_here(&pins, &elsewhere), Vec::new(), 0);
            let _ = split_idle_pins(&mut items, home, false, main_only);
            apps(&items)
        };
        // off: every monitor has its own and the shared one
        assert_eq!(shown(true, None, false), ["a", "c"]);
        assert_eq!(shown(false, Some("left"), false), ["a", "b"]);
        assert_eq!(shown(false, Some("right"), false), ["a"]);
        // on: all of them on the main dock, in the list's order, and none on another, the left monitor's own included
        assert_eq!(shown(true, None, true), ["a", "b", "c"]);
        assert!(shown(false, Some("left"), true).is_empty());
        assert!(shown(false, Some("right"), true).is_empty());
        // and no pin counts as this screen's while it is on: the menu's screen rows have nothing to say
        assert_eq!(super::split_given(&given, false, Some("left"), true), (Vec::new(), Vec::new()));
        assert_eq!(super::split_given(&given, false, Some("left"), false), (vec![&pin("b")], vec![&pin("c")]));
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
    fn a_load_asked_with_other_sources_than_the_icon_has_now_is_not_its_picture() {
        use rf_win::dock::IconSource;
        let f = |p: &str| IconSource::File(p.into());
        let w = IconSource::Window;
        // two pins of one program share a key while idle, and the first is the one that is loaded
        let item = |key: &str, srcs: Vec<IconSource>| Some((key.to_string(), srcs));
        let now = [item("app:b", vec![f("b.exe")]), None, item("app:b", vec![f("other.ico")]), item("app:g", vec![f("g.exe"), w(1), w(2)])];
        let stands = |key: &str, asked: &[IconSource]| super::load_stands(&now, key, asked);
        // a window stood under the app while the load ran and has left it: this load may end after the one asked for since
        assert!(!stands("app:b", &[f("b.exe"), w(7)]));
        assert!(stands("app:b", &[f("b.exe")]), "the second item with the key does not make the first one's load another icon");
        assert!(stands("app:b", &[f("full.ico"), f("b.exe")]), "a source put in front (the bin's state) is the same icon");
        assert!(stands("app:g", &[f("g.exe"), w(2), w(1)]), "a group's windows in another order");
        assert!(!stands("app:g", &[f("g.exe"), w(1)]), "a lone window became a group");
        assert!(stands("app:gone", &[f("b.exe"), w(7)]), "no item has the icon now: it is asked for again when one comes");
    }

    #[test]
    fn a_button_that_comes_back_is_asked_for_its_icon_again() {
        use rf_win::dock::IconSource;
        let f = |p: &str| IconSource::File(p.into());
        let w = IconSource::Window;
        // A browser's site is born under the browser's id. The browser's button was not in the island (its pin stands idle on the
        // left island, or it is not pinned): it comes with the site's window and its picture is made from that window's icon. The
        // window gets its own id and the button goes. Then the browser's own window comes, under the same key.
        let own = [f("b.exe"), w(8)];
        assert!(super::asks_again(None, &own), "it was not there a moment ago: what is kept for it was made from other windows");
        // a button that stays: only what its icon can come from counts, not its place or the order of a group's windows
        let two = [f("b.exe"), w(8), w(9)];
        assert!(!super::asks_again(Some(&icon_shape(&own)), &own));
        assert!(!super::asks_again(Some(&icon_shape(&two)), &[f("b.exe"), w(9), w(8)]));
        assert!(super::asks_again(Some(&icon_shape(&own)), &two), "a lone window became a group");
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

    /// Two pinned games of one launcher: the pins had their own icons in dock-pins.json, and the Dock showed one of them twice.
    #[test]
    fn two_pins_of_one_program_each_have_their_own_icon() {
        use rf_win::dock::{IconSource, Launch, PinnedApp};
        use std::path::PathBuf;
        let pin = |name: &str| PinnedApp {
            name: name.into(),
            aumid: None,
            exe: Some(r"c:\riot games\riot client\riotclientservices.exe".into()),
            launch: Launch::Link(PathBuf::from(format!(r"C:\pins\{name}.lnk"))),
            icon: IconSource::Resource { file: PathBuf::from(format!(r"C:\icons\{name}.ico")), index: 0 },
        };
        let keys = |pins: &[PinnedApp]| -> Vec<String> { icon_sources(&model::merge(pins, Vec::new(), 0)).into_iter().flatten().map(|(k, _)| k).filter(|k| k.starts_with("app:")).collect() };
        let both = keys(&[pin("League"), pin("Valorant")]);
        assert_eq!(both.len(), 2);
        assert_ne!(both[0], both[1]);
        // dragged to the other place each keeps its picture, and a program pinned once is kept under its own key as before
        assert_eq!(keys(&[pin("Valorant"), pin("League")]), [both[1].clone(), both[0].clone()]);
        assert_eq!(keys(&[pin("League")]), [r"app:c:\riot games\riot client\riotclientservices.exe"]);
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
        assert_eq!(Settings::default().dock_scroll_volume_anywhere, false, "the new switch is off until asked for");
        assert!(!super::scroll_volume_anywhere_on(None));
        assert!(!super::scroll_volume_anywhere_on(Some(&Settings::default())));
        assert!(super::scroll_volume_anywhere_on(Some(&Settings { dock_scroll_volume_anywhere: true, ..Default::default() })));
    }

    /// What a middle click on an app's icon does: another instance as always, unless `dock_middle_click_end_task` is on and the app
    /// is running — then its task ends, as the app menu's "End task" row ends it (issue 4209).
    #[test]
    fn a_middle_click_ends_the_task_only_with_its_switch_on_and_a_running_app() {
        use super::{MiddleClick, middle_click_job};
        use crate::settings::Settings;
        let s = |end_task: bool| Settings { dock_middle_click_end_task: end_task, ..Default::default() };
        assert_eq!(middle_click_job(None, true), MiddleClick::AnotherInstance, "without settings the middle click is another instance, as it always was");
        assert_eq!(middle_click_job(None, false), MiddleClick::AnotherInstance);
        assert_eq!(middle_click_job(Some(&s(false)), true), MiddleClick::AnotherInstance, "the switch off keeps the middle click as it was");
        assert_eq!(middle_click_job(Some(&s(false)), false), MiddleClick::AnotherInstance);
        assert_eq!(middle_click_job(Some(&s(true)), true), MiddleClick::EndTask, "on, a running app's task ends");
        assert_eq!(middle_click_job(Some(&s(true)), false), MiddleClick::AnotherInstance, "a pinned app that is not running has no task to end: another instance");
        let both = Settings { dock_middle_click_close: true, ..s(true) };
        assert_eq!(middle_click_job(Some(&both), true), MiddleClick::AnotherInstance, "both on: its window is asked to close, no task ends");
        assert_eq!(Settings::default().dock_middle_click_end_task, false, "the new switch is off until asked for");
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
        // issue 6649: the program chosen as Task Manager shows its own icon, with Windows' one behind it
        crate::settings::TASK_MANAGER_PROGRAM.write().push_str(r"C:\Argus\argus.exe");
        let chosen = item_icons(&DockItem::Place(Place::TaskManager));
        crate::settings::TASK_MANAGER_PROGRAM.write().clear();
        assert_eq!(chosen, Some(vec![rf_win::dock::model::IconSource::File(r"C:\Argus\argus.exe".into()), Place::TaskManager.icon_source()]));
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

    #[test]
    fn file_explorer_restores_a_minimized_browser_without_launching_home_again() {
        use rf_win::dock::{ClickAction, IconSource, Launch, PinnedApp};
        let pin = PinnedApp {
            name: "File Explorer".into(), aumid: Some("microsoft.windows.explorer".into()), exe: None,
            launch: Launch::Link("File Explorer.lnk".into()), icon: IconSource::File("explorer.exe".into()),
        };
        let id = crate::installer::window_app_id();
        let mut browser = task(7, "Home", "rustyfiles.exe");
        browser.app_id = Some(id.into());
        // The last snapshot still shows it up. The picker belongs to the same program and is not a restore target.
        let groups = vec![(id.to_string(), vec![task(6, "Open", "rustyfiles.exe"), browser])];
        let items = model::merge(std::slice::from_ref(&pin), groups.clone(), 0);
        let DockItem::App(app) = &items[0] else { panic!() };
        assert_eq!(model::click_action(&app.windows, 0, false, false), ClickAction::Start);
        let restore = |app, enabled, pin: &PinnedApp| super::explorer_restore(app, enabled, false, || Some(pin.clone()), &groups, |h| h == 7);
        let mut click = app.clone();
        click.windows.extend(restore(app, true, &pin));
        assert_eq!(model::click_action(&click.windows, 0, false, false), ClickAction::Raise(7));
        assert_eq!(model::click_action(&click.windows, 7, true, false), ClickAction::Raise(7));
        assert_eq!(model::middle_click_action(), ClickAction::Start);
        assert_eq!(restore(app, false, &pin), None);
        assert_eq!(super::explorer_restore(app, false, true, || Some(pin.clone()), &groups, |h| h == 7), Some(7));
        assert_eq!(super::explorer_restore(app, true, true, || Some(pin.clone()), &groups, |_| false), None);
        let mut store = vec![("files_publisher!rustyfiles".into(), vec![task(7, "Home", "other/rustyfiles.exe")])];
        assert_eq!(super::explorer_restore(app, true, false, || Some(pin.clone()), &store, |_| true), None);
        store[0].1[0].exe = Some(std::env::current_exe().unwrap());
        assert_eq!(super::explorer_restore(app, true, false, || Some(pin.clone()), &store, |_| true), Some(7));
        let targeted = PinnedApp { exe: Some("explorer.exe".into()), ..pin.clone() };
        assert_eq!(restore(app, true, &targeted), None);
        let mut other = app.clone();
        other.key = "microsoft.windows.controlpanel".into();
        assert_eq!(restore(&other, true, &pin), None);
        let mut running = app.clone();
        running.windows.push(9);
        assert_eq!(restore(&running, true, &pin), None);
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
        assert_eq!(rf_win::dock::thin::Squeeze::FULL.foot(), BASELINE, "the full dock's icons stand where the previews expect them");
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

    #[test]
    fn hover_reaches_the_last_pixel_without_widening_the_icon() {
        let (w, h) = super::hover_size(44.0, 44.0, 22.0, false);
        let hit = |x, y| rf_win::dock::empty_spot::contains([20.0, 10.0, w, h], (x, y));
        assert!(hit(42.0, 53.0) && hit(42.0, 54.0) && hit(42.0, 75.0));
        assert!(!hit(42.0, 76.0) && !hit(64.0, 75.0) && !hit(19.0, 75.0));
        assert_eq!(super::hover_size(44.0, 44.0, 22.0, true), (66.0, 44.0));
        assert_eq!(super::hover_size(140.0, 32.0, 4.0, false), (140.0, 36.0));
        assert_eq!(super::hover_size(24.0, 24.0, 0.0, false), (24.0, 24.0));
    }

    #[test]
    fn edge_boxes_are_transformed_once_into_physical_device_pixels() {
        let icon = super::super::empty::IconBox { ix: 0, icon: [20.0, 10.0, 44.0, 44.0], mark: [20.0, 54.0, 44.0, 7.0] };
        let out_of_glass = [[10.0, 2.0, 44.0, 44.0]];
        let posed = [[30.0, 4.0, 44.0, 44.0]];
        let edge = 76.0; // 22 dock units below the icon's bottom (54.0)

        // the strip under an icon is as wide as its room: half a gap more on each side
        let side = rf_win::dock::layout::icon_gap() / 2.0;
        let (sx, sw) = ((20.0 - side) * 1.5, (44.0 + 2.0 * side) * 1.5);

        // 150 % horizontal: scaled once by 1.5 (not twice by 2.25)
        let horiz = super::region_boxes(&out_of_glass, &posed, &[icon], edge, 1.5, |b| b);
        assert_eq!(horiz, vec![[15.0, 3.0, 66.0, 66.0], [45.0, 6.0, 66.0, 66.0], [sx, 81.0, sw, 33.0]]);

        // 150 % vertical: scaled once by 1.5 and swapped once onto the physical axes (not swapped back)
        let vert = super::region_boxes(&out_of_glass, &posed, &[icon], edge, 1.5, |b| [b[1], b[0], b[3], b[2]]);
        assert_eq!(vert, vec![[3.0, 15.0, 66.0, 66.0], [6.0, 45.0, 66.0, 66.0], [81.0, sx, 33.0, sw]]);

        // the top edge: the strip reaches the top of the window. Turned over twice it lay at the bottom, below the glass, and took the
        // clicks of the window under it (a browser's address bar)
        let top = super::region_boxes(&[], &[], &[icon], edge, 1.5, |b| rf_win::dock::layout::view_box(b, (300.0, edge * 1.5), rf_win::dock::layout::DockEdge::Top));
        assert_eq!(top, vec![[sx, 0.0, sw, 33.0]]);
    }
}
