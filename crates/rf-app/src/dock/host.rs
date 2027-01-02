//! The dock process's centre: the docks (one per monitor), their island windows, their places, the system events they react to (display,
//! DPI, theme, full-screen, time), the settings file, and the clean exit.
//!
//! ONE DOCK PER MONITOR. The host holds a list of [`Dock`]s: a value that is everything ONE monitor has (the monitor, its layout, its three
//! windows and their glass, its widths, its pointer region, what it holds, whether it is hidden for a full-screen program there). The first
//! one, [`MonId::HOME`], is the dock the process always had: it follows the primary monitor, takes its band and holds everything (the
//! weather, the tray strip, the network and volume buttons). The others are the secondary monitors' docks, found by the monitors'
//! DEVICE NAMES (`rf_win::dock::monitors`), opened and closed as monitors come and go, and only there while "Dock'u her ekranda göster"
//! is on. Everything else (the settings, the glass engine, the system watcher, the panels, the icon cache) is shared. With one monitor, or
//! the switch off, the list holds the home dock only and the code below does exactly what it did before the list existed.
//!
//! WHICH MONITOR A QUESTION IS ABOUT. An island's own view always knows its monitor ([`MonId`], asked with the `_on` functions). The
//! panels, the app menu and the previews are shared by all monitors (one at a time), so the functions they use (`visible_glass_rect`,
//! `monitor_work`, `island_window`, ...) answer for the ACTIVE monitor: the one whose island was pressed or hovered last, which an open
//! panel keeps until it is gone ([`set_active`]).
//!
//! THE WINDOWS ARE BIGGER THAN THE GLASS. Each island's window holds its glass plus a transparent margin (a few px; room for the shadow only with `RUSTYFILES_DOCK_SHADOW=1`; for the middle
//! island also headroom for the icons that grow out of the glass and room for the glass to widen). `layout::placements` works out
//! both rectangles; the host keeps the result (`Dock::geo`) for the views, tells the glass engine where the glass is inside its window
//! (`IslandGlass::set_shape`) and gives every window a REGION (`rf_win::dock::hit`) so that the margin lets the pointer through to
//! other programs' windows.
//!
//! WHY WIN32 CALLS GO THROUGH A TASK. Moving or styling a GPUI window sends it messages (`WM_SIZE`, `WM_WINDOWPOSCHANGED`) that GPUI
//! answers by updating the window. When that happens while the app is being updated (inside a click handler, a render, a
//! `cx.update`), the answer cannot be taken and the window keeps its old size in GPUI's eyes. So every call that moves, styles,
//! shows or hides a window is made from a foreground-executor task, which runs from the message loop with nothing borrowed (this is
//! also how GPUI's own `Window::resize` does it).

use crate::settings::SettingsExt as _;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant, SystemTime};

use futures::StreamExt;
use futures::channel::mpsc::UnboundedReceiver;
use gpui::*;
use rf_ui::FluentBuilder as _;
use rf_win::dock::hit;
use rf_win::dock::island;
use rf_win::dock::layout::{self, DockEdge, Islands, Placement, Placements, radius, Rect, Widths};
use rf_win::dock::monitors::{self, Change, Content, Search, Wants};
use rf_win::dock::size_live::{self, Act, File as SizeFile, Live as SizeLive, Msg as SizeMsg, Redo, Step};
use rf_win::dock::thin::Squeeze;
use rf_win::dock::{DockSystem, MonitorInfo, SystemEvent};

use super::backdrop::{self, IslandGlass};
use super::control::{self, Command};
use super::left::LeftIsland;
use super::look::{Env, Palette};
use super::middle::MiddleIsland;
use super::plan;
use super::right::RightIsland;
use crate::settings::Settings;

/// How often the islands look at the brightness behind their glass: no faster than four times a second.
const TONE_EVERY: Duration = Duration::from_millis(250);
/// How often an active incoming remote-desktop session is checked while HyperGlass is enabled on the Dock.
const REMOTE_WATCH_EVERY: Duration = Duration::from_secs(2);

/// How often a full-screen program on a secondary monitor is looked for (the home dock's is the system watcher's, which looks as often).
const SECONDARY_FULLSCREEN_EVERY: Duration = Duration::from_millis(500);
/// How long a full-screen program has to be there before a secondary monitor's dock hides for it. WHY: something of Windows' own
/// covers the monitors for 50 to 150 ms as the Windows key opens our Start, and both secondary docks went away and came back at
/// every press (issue 6110). A game or a video stays longer than that.
const FULLSCREEN_SETTLES: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Left,
    Middle,
    Right,
}

/// A dock (one monitor's three islands). Numbers are never reused while the process runs, so a view that outlives its dock by a moment
/// asks for a dock that is not there and gets the answer "none", never another monitor's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MonId(pub u32);

impl MonId {
    /// The dock the process always had: the primary monitor's.
    pub const HOME: MonId = MonId(0);

    pub fn is_home(self) -> bool {
        self == MonId::HOME
    }
}

/// The settings the running dock acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prefs {
    /// Desktop only (`desktop_only`): the islands stay hidden and nothing of the Dock runs but the desktop cover.
    pub desktop_only: bool,
    /// Keep other windows from going under the dock (the application desktop toolbar).
    pub reserve: bool,
    /// Backdrop strip behind the Dock while a window is maximised and space is reserved.
    pub maximized_backdrop: crate::settings::DockMaximizedBackdrop,
    /// Keep the chosen backdrop strip active even without a maximised window (issue 984).
    pub backdrop_always: bool,
    /// Step the strip back while a window is maximised, and keep it up the rest of the time.
    pub hide_maximized: bool,
    pub position: DockEdge,
    /// The weather city, trimmed. Empty: no weather from a city.
    pub city: String,
    /// The weather from the PC's position (Windows' location service); the city is the fallback.
    pub location: bool,
    /// Show the dock's weather temperature in Fahrenheit instead of Celsius (issue 3632).
    pub fahrenheit: bool,
    /// How big the whole dock is.
    pub size: super::size_pref::DockSizePref,
    /// A dock on every monitor.
    pub all_monitors: bool,
    /// Which dock shows which running app.
    pub apps_where: crate::settings::DockAppsWhere,
    /// The pinned apps that are not running in the left island (the middle islands sort their items again).
    pub pins_left: bool,
    /// The windows of the other virtual desktops too (`Settings::dock_all_desktops`): the apps are listed again.
    pub all_desktops: bool,
    /// Pinned apps that are not running stay on the main screen's dock only (`Settings::dock_pins_main_only`, issue 1644).
    pub pins_main_only: bool,
    /// The bottom dock's apps beside Start and search instead of in the middle (issue 2004).
    pub apps_left: bool,
    /// The space between the bottom dock's left island and the apps when the two stand side by side: centred together (issue 971),
    /// or with `apps_left` (issue 3158). `None`: the centred Dock.
    pub left_centre: Option<u8>,
    /// The middle island stays as low as the side ones for good (`dock_middle_low`), and is drawn narrower than its full width then.
    pub low: bool,
    /// The three islands are drawn as one Dock: the side islands stand against the middle one ("Tek ada", issues 1864 and 3385).
    pub unified: bool,
    pub merge_left: bool,
    /// The side islands are as tall as the middle one.
    pub side_tall: bool,
    /// When true, side islands follow `size`; when false, they use `side_size`.
    pub side_same: bool,
    /// Independent side-island scale in percent (75..=150).
    pub side_size: u8,
    /// When true, the docks on the other monitors have `size`; when false, they use `other_size`.
    pub other_same: bool,
    /// The size on the other monitors in percent.
    pub other_size: u8,
    /// The right island's own buttons: their order and the hidden ones (the island draws them from the settings; kept here to see a change).
    pub status: [Vec<String>; 2],
    /// The left island's search: a field, a button, or none.
    pub search: crate::settings::DockSearch,
    /// Start is the main screen's only (`Settings::dock_start_main_only`).
    pub start_main_only: bool,
    /// The dock hides at the bottom edge until the pointer reaches it.
    pub autohide: bool,
    /// ... and its band stays reserved meanwhile (`Settings::dock_autohide_keep_room`).
    pub keep_room: bool,
    /// Screens whose dock does not hide (`Settings::dock_autohide_shown_on`).
    pub shown_on: Vec<String>,
    /// The islands on a solid fill, without glass.
    pub opaque: bool,
    /// The One bar's task buttons with window titles (`thin::titles_wanted`): the middle islands lay their items out again.
    pub window_titles: bool,
    /// Optional island opacity override (`0..=100`, `None` = shipped defaults).
    pub opacity: Option<u8>,
    /// The One bar follows the app's theme ([`follows_app_theme`]): the bar, its islands and the dock's panels take its palette.
    pub app_theme: bool,
    /// ... and that theme has no glass (OLED black, the Solid material, or the Solid backdrop): the islands are a solid fill too.
    pub theme_solid: bool,
    /// ... and the app's material is not HyperGlass: the dock's panels take the theme's surface instead of glass.
    pub popup_no_glass: bool,
    /// The islands' corner radius (logical px).
    pub radius: u8,
    /// The corners of the panels (read when one opens) and of the search field, which the islands draw.
    pub panel_corners: (u8, u8),
    pub edge_gap: u8,
    /// The gap between the middle island's icons (logical px, issue 3197): the middle islands give their widths again.
    pub icon_gap: u8,
    /// How much the middle island icons grow under the pointer. Kept here so a change redraws them at once (issue 2431).
    pub magnify: crate::settings::DockMagnify,
    /// The Dock's text colour (`dock_text_color`, 0xRRGGBB; `None`: the look's own). A change draws the islands again.
    pub text_color: Option<u32>,
    /// The mark of the app in front is drawn in the accent colour (`dock_active_accent`). A change draws the islands again.
    pub active_accent: bool,
    /// Colorized weather icon and temperature readout (`dock_weather_colors`). A change draws the islands again.
    pub weather_colors: bool,
    /// App font family, so changing it refreshes dock islands, clock width, and panels.
    pub font: Option<String>,
    /// rustyfiles' chosen app icon (Settings › Appearance › App icon; issue #4891).
    pub app_icon: Option<String>,
}

/// Settings > Dock > "One bar follows the app's theme", which only counts in the One bar style (`dock_backdrop_always` with a
/// backdrop chosen, as `thin.rs` reads it).
pub fn follows_app_theme(s: &Settings) -> bool {
    s.dock_bar_app_theme && !s.dock_unified && s.dock_backdrop_always && s.dock_maximized_backdrop.is_on()
}

impl Prefs {
    pub fn of(s: &Settings) -> Prefs {
        let app_theme = follows_app_theme(s);
        // (the pop-ups above the icons leave room for the icon's growth: only as much as this setting lets it grow)
        rf_win::dock::preview::set_magnify_peak(s.dock_hover().strength().peak());
        Prefs {
            desktop_only: s.desktop_only,
            reserve: s.dock_reserve,
            maximized_backdrop: if s.dock_unified { crate::settings::DockMaximizedBackdrop::Off } else { s.dock_maximized_backdrop },
            backdrop_always: s.dock_backdrop_always && !s.dock_unified,
            // (the solid bar while a window is maximised is a One bar setting: left on in One island it made the islands
            // plain with rounded ends over the glass pill, dark wedges at the joint, issue 8948)
            hide_maximized: s.dock_backdrop_hide_maximized && !s.dock_unified,
            position: s.dock_position.edge(),
            city: s.dock_weather_city.trim().to_string(),
            location: s.dock_weather_location,
            fahrenheit: s.dock_weather_fahrenheit,
            size: s.dock_size,
            all_monitors: s.dock_all_monitors && !s.desktop_only,
            apps_where: s.dock_apps_where,
            pins_left: s.dock_pins_left,
            pins_main_only: s.dock_pins_main_only,
            all_desktops: s.dock_all_desktops,
            apps_left: s.dock_apps_left,
            // (the space also counts with the apps on the left, which stand beside Start too: issue 3158)
            left_centre: (s.dock_left_centre || s.dock_apps_left).then_some(s.dock_left_centre_space),
            low: s.dock_middle_low && !super::thin::titles_wanted(s),
            unified: s.dock_unified,
            // One island merges Start/search into the main island automatically so icons share magnification;
            // Always one bar keeps its existing layout (issue 1939).
            merge_left: (s.dock_merge_left || s.dock_unified) && !(s.dock_backdrop_always && !s.dock_unified),
            side_tall: s.dock_side_tall,
            side_same: s.dock_side_same,
            side_size: s.dock_side_size,
            other_same: s.dock_other_same,
            other_size: s.dock_other_size,
            status: [s.dock_status_order.clone(), s.dock_status_hidden.clone()],
            search: s.dock_search,
            start_main_only: s.dock_start_main_only,
            autohide: s.dock_autohide && !s.desktop_only,
            keep_room: s.dock_autohide_keep_room,
            shown_on: s.dock_autohide_shown_on.clone(),
            opaque: s.dock_opaque || s.dock_performance,
            window_titles: super::thin::titles_wanted(s),
            opacity: s.dock_opacity.map(|v| v.min(100)),
            app_theme,
            theme_solid: app_theme
                && (s.theme == crate::settings::ThemePref::Black
                    || s.backdrop == crate::settings::BackdropPref::Solid
                    || s.dock_maximized_backdrop == crate::settings::DockMaximizedBackdrop::Solid),
            popup_no_glass: app_theme && s.backdrop != crate::settings::BackdropPref::Glass,
            radius: s.dock_corner_radius,
            panel_corners: (s.dock_panel_radius, s.dock_search_radius),
            edge_gap: s.dock_edge_gap,
            icon_gap: s.dock_icon_gap,
            magnify: s.dock_hover(),
            // (what is not a colour, as a hand-edited "white", is the look's own colour)
            text_color: rf_win::accent::parse_hex(&s.dock_text_color),
            active_accent: s.dock_active_accent,
            weather_colors: s.dock_weather_colors,
            font: crate::settings::effective_dock_font(s),
            app_icon: s.app_icon.clone(),
        }
    }

    /// The islands paint a solid fill: the "solid background" switch, or a followed theme without glass.
    pub fn effective_plain(&self) -> bool {
        self.opaque || self.theme_solid
    }

    /// Whether the dock keeps windows from going under it: never while it hides itself (it comes up over them), unless its room is to be kept.
    pub fn reserves(&self) -> bool {
        self.reserves_on(None)
    }

    /// [`Self::reserves`] for one screen (`name`: a secondary dock's device name, `None` for the home dock).
    pub fn reserves_on(&self, name: Option<&str>) -> bool {
        self.reserve && (!self.hides_on(name) || self.keep_room) && !self.desktop_only
    }

    /// Whether the dock of this screen hides itself.
    pub fn hides_on(&self, name: Option<&str>) -> bool {
        self.autohide && !self.shown_on.iter().any(|n| n == name.unwrap_or(MAIN_SCREEN))
    }

    /// The side of an island (as `DockEdge::inward_margin` counts them) on which its own fill starts one pixel further in. A solid
    /// bar in the app's theme has a line along its inner edge (pull request 2608). Flush with the screen edge (issue 4359), an
    /// island as high as the bar covered that line with its fill, so it showed only beside the islands. What the pixel frees beyond
    /// the line is the bar's fill, the same colour, while the bar stands: not for a bar that is there only while a window is
    /// maximised. A Dock grown under the pointer is one pixel lower at its top with it.
    fn bar_line_side(&self) -> Option<usize> {
        (self.reserve && self.theme_solid && !self.hide_maximized && self.edge_gap == 0).then(|| self.position.inward_margin())
    }

    /// The size setting that counts on the main monitor (`home`) or on another one.
    fn size_for(&self, home: bool) -> super::size_pref::DockSizePref {
        super::size_pref::monitor_size(self.size, self.other_same, self.other_size, home)
    }

    /// The Dock is one piece of glass whenever it is up: the One bar style with the merged look, the only one that takes the islands'
    /// own glass or fill away (`band_backdrop.rs`; under a blurred or solid bar, and under a followed theme without glass, each
    /// island still draws its own, and two rounded pieces would lie over each other), and nothing that takes the bar away again
    /// (`band_backdrop::wanted`: no room kept for the Dock, or the bar stepping back for a maximised window).
    fn one_bar(&self) -> bool {
        self.reserve && self.backdrop_always && !self.hide_maximized && !self.theme_solid && self.maximized_backdrop == crate::settings::DockMaximizedBackdrop::MergeBar
    }

    /// The bar always stands behind the islands while the dock is up, in any of its looks: then it slides away and up with them. (A bar
    /// that is there for a maximised window only still goes as the slide begins.)
    fn bar_slides(&self) -> bool {
        self.reserve && !self.unified && self.backdrop_always && !self.hide_maximized && self.maximized_backdrop != crate::settings::DockMaximizedBackdrop::Off
    }

    /// The space between the left island and the apps as the layout takes it, in dock units, for a dock of `unit` device px per unit
    /// whose side islands have `side_unit`. It is the chosen one, but "Touching" (0) in the One bar is less than nothing (issue
    /// 3158): the bar is one piece of glass there, and with the two parts' glass merely meeting, the padding each keeps at that seam
    /// would still stand between Start's side and the apps as a gap of 20. So the two overlap, by [`touch_overlap_px`].
    fn start_space(&self, unit: f32, side_unit: f32) -> Option<f32> {
        let space = f32::from(self.left_centre?);
        Some(if space == 0.0 && self.one_bar() { -(touch_overlap_px(unit, side_unit) as f32) / unit.max(0.01) } else { space })
    }
}

/// How far the left island's glass and the middle one's overlap at "Touching" in the One bar, device px: as far as BOTH have nothing
/// but padding there, the smaller of the left one's end padding and the middle one's start padding. Both windows are topmost and
/// the one placed or raised last lies above the other, so whatever stood in the strip (a button's edge, an icon, its highlight)
/// would be under the other window by chance. 2 px less: an island's click region reaches up to that far beyond its glass
/// (`hit::EDGE_SLACK`, and the pixel the system's rounded region adds).
fn touch_overlap_px(unit: f32, side_unit: f32) -> i32 {
    ((plan::SIDE_PAD * side_unit).min(layout::DOCK_PADDING * unit).floor() as i32 - 2).max(0)
}

/// What differs between two readings of the settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Changes {
    pub desktop_only: bool,
    pub reserve: bool,
    /// The weather's source changed: the city or the switch for the PC's position.
    pub city: bool,
    pub weather_unit: bool,
    pub size: bool,
    /// The switch for a dock on every monitor.
    pub monitors: bool,
    /// Which dock shows which app.
    pub apps: bool,
    /// The side islands' height.
    pub side: bool,
    /// The side islands' independent scale.
    pub side_size: bool,
    /// The right island's own buttons (order, hidden).
    pub status: bool,
    /// The left island's search.
    pub search: bool,
    pub autohide: bool,
    pub opaque: bool,
    pub magnify: bool,
    pub opacity: bool,
    pub font: bool,
    /// The edge the dock stands at changed: the secondary docks' geometry and bands must be refreshed BEFORE the layout
    /// (they are placed from their cached monitor and the bands they were told at the old edge; a layout that runs first
    /// puts them back where they were until the next system look).
    pub position: bool,
    /// rustyfiles' own app icon changed: update the linkicon override, rebuild the Start menu cache, and refresh app icons.
    pub app_icon: bool,
    /// The three islands are drawn as one Dock or back: their windows stand in other places.
    pub unified: bool,
}

pub fn changes(old: &Prefs, new: &Prefs) -> Changes {
    Changes {
        desktop_only: old.desktop_only != new.desktop_only,
        reserve: old.reserve != new.reserve || old.keep_room != new.keep_room || old.position != new.position || old.edge_gap != new.edge_gap,
        city: old.city != new.city || old.location != new.location,
        weather_unit: old.fahrenheit != new.fahrenheit,
        size: old.size != new.size || old.position != new.position || old.other_same != new.other_same || old.other_size != new.other_size,
        monitors: old.all_monitors != new.all_monitors,
        apps: old.apps_where != new.apps_where || old.pins_left != new.pins_left || old.pins_main_only != new.pins_main_only || old.all_desktops != new.all_desktops || old.window_titles != new.window_titles || old.icon_gap != new.icon_gap,
        // (a new corner radius: the islands' windows take new regions and their glass new corners, as when their height changes)
        side: old.side_tall != new.side_tall || old.radius != new.radius || old.edge_gap != new.edge_gap || old.position != new.position || old.apps_left != new.apps_left || old.left_centre != new.left_centre || old.low != new.low || old.one_bar() != new.one_bar(),
        side_size: old.side_same != new.side_same || old.side_size != new.side_size,
        status: old.status != new.status || old.position != new.position,
        search: old.search != new.search || old.start_main_only != new.start_main_only || old.position != new.position,
        autohide: old.autohide != new.autohide || old.shown_on != new.shown_on,
        opaque: old.effective_plain() != new.effective_plain(),
        magnify: old.magnify != new.magnify,
        opacity: old.opacity != new.opacity,
        font: old.font != new.font,
        position: old.position != new.position,
        app_icon: old.app_icon != new.app_icon,
        unified: old.unified != new.unified,
    }
}

/// Whether the settings file is new since last looked at (its modification time differs; a file that appears or disappears counts).
pub fn file_changed(before: Option<SystemTime>, now: Option<SystemTime>) -> bool {
    before != now
}

struct Placed {
    kind: Kind,
    handle: AnyWindowHandle,
    hwnd: isize,
    glass: Rc<RefCell<IslandGlass>>,
}

/// Everything the host works out from the display and the islands' widths: the glass rectangles, the windows around them, and how far
/// the middle island's glass may widen. Device px. Kept (see `Dock::geo`) so the views do not ask Windows for it on every frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geo {
    /// The monitor's DPI scale: device px per logical px of a window's own coordinates.
    pub scale: f32,
    /// Device px per dock unit (the monitor's scale times the dock's size): what the layout was worked out with. Equal to `scale` at the
    /// default size.
    pub unit: f32,
    /// Device px per dock unit for the left and right islands (equal to `unit` when `dock_side_same` is on).
    pub side_unit: f32,
    pub islands: Islands,
    pub placements: Placements,
    /// How far the middle glass may widen on each side.
    pub growth_px: i32,
    /// How much narrower than its rectangle here the middle island is drawn, on each side: a low dock beside Start ([`geo_for`]).
    pub slack_px: i32,
    pub merged: bool,
    /// The width of the area the islands were placed in (device px): the display's room, kept so that the left island can tell whether
    /// the weather's condition line fits without asking Windows about the monitor on every frame.
    pub area_width: i32,
}

impl Geo {
    pub fn placement(&self, kind: Kind) -> Placement {
        match kind {
            Kind::Left => self.placements.left,
            Kind::Middle => self.placements.middle,
            Kind::Right => self.placements.right,
        }
    }

    /// An island's visible glass at rest, screen coordinates (device px): see [`visible_glass_rect`].
    pub fn glass(&self, kind: Kind) -> Rect {
        self.placement(kind).glass
    }
}

/// What a view needs to know about its window, logical px: the distances from the window's edges to the glass at rest (left, top, right,
/// bottom) and how far the glass may widen to each side (the middle island's).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Insets {
    pub margins: [f32; 4],
    pub growth: f32,
}

impl Insets {
    pub fn of(geo: &Geo, kind: Kind) -> Insets {
        let m = geo.placement(kind).margins();
        Insets { margins: m.map(|v| v as f32 / geo.scale), growth: geo.growth_px as f32 / geo.scale }
    }

    /// What a window has before the host has worked out the real numbers (the first frame): the margins the layout wants, all round,
    /// for a dock of this size factor (logical px of the window's own coordinates).
    pub fn assumed(kind: Kind, size: f32) -> Insets {
        let shadow = layout::shadow_on();
        let (edge, head) = (if shadow { layout::SHADOW_MARGIN } else { layout::EDGE_MARGIN }, layout::window_headroom(shadow));
        let (side, top) = match kind {
            Kind::Middle => (edge + layout::MIDDLE_RESERVE, head),
            _ => (edge, edge),
        };
        let grow = if kind == Kind::Middle { layout::MIDDLE_RESERVE } else { 0.0 };
        Insets { margins: [side * size, top * size, side * size, edge * size], growth: grow * size }
    }
}

/// The insets of an island window of the dock on this monitor, from the host's last layout (real logical px of the window; a view that
/// lays itself out in dock units divides them by the size factor).
///
/// A side island's top margin is to its glass AS IT IS DRAWN NOW: a tall side island of a dock that is thin at the moment has its glass
/// lower than at rest ([`set_side_squeeze`]), and its view is laid out in that glass.
pub fn insets_on(mon: MonId, kind: Kind, cx: &App) -> Insets {
    let Some((geo, drop)) = cx.try_global::<Host>().and_then(|h| h.dock(mon)).and_then(|d| d.geo.map(|g| (g, d.side_drop))) else {
        return Insets::assumed(kind, if kind == Kind::Middle { size_on(mon, cx) } else { side_size_on(mon, cx) });
    };
    let mut insets = Insets::of(&geo, kind);
    if kind != Kind::Middle {
        insets.margins[dock_edge(cx).inward_margin()] += drop as f32 / geo.scale;
    }
    insets
}

/// ONE MONITOR'S DOCK: the value the host keeps a list of. See the top of this file.
struct Dock {
    id: MonId,
    /// The device name of a secondary dock's monitor (`None` for the home dock, which follows the primary monitor whatever it is called).
    name: Option<String>,
    /// The monitor as this dock was last placed for. The home dock's is only kept for the rectangle lists; it asks the system watcher for
    /// its area (the band) every time.
    monitor: MonitorInfo,
    placed: Vec<Placed>,
    left: Option<Entity<LeftIsland>>,
    /// The middle island, told when the dock's size changes (its icons are asked for again at the new size).
    middle: Option<Entity<MiddleIsland>>,
    right: Option<Entity<RightIsland>>,
    /// The islands' logical widths (what their contents need).
    widths: Widths,
    /// How much narrower the middle island is drawn while the dock is low (dock units, see [`geo_for`]).
    low_saving: f32,
    /// The last layout (see [`Geo`]); `None` until a monitor has been seen.
    geo: Option<Geo>,
    /// What the islands hold at this width (see `rf_win::dock::monitors::content`).
    content: Content,
    /// How many launchers stand at the left island's right end (the pinned apps that are not running, with `dock_pins_left`): what the
    /// island wants is that much wider, on every dock (issue 3072).
    left_pins: usize,
    /// A full-screen program is in front on this monitor: the islands are hidden.
    fullscreen: bool,
    /// Full-screen parking (issue 3200): the islands' home client rectangles while they are moved clear of the whole virtual screen
    /// instead of being hidden with `ShowWindow` (empty when not parked). Windows 10 can bring an island's glass back black after a
    /// hide and show; a window that was never hidden keeps its glass. Only used while the glass is drawn from the capture.
    parked: Vec<(isize, Rect)>,
    /// Counts queued visibility updates for this monitor so a delayed message-loop closure cannot show, raise, or hide its islands
    /// after a newer update or window teardown.
    visibility_gen: Rc<Cell<u64>>,
    /// Remembers that a stopped slide still needs its islands moved back home if the visibility update that stopped it is superseded
    /// before running.
    home_pending: Rc<Cell<bool>>,
    /// Since when a full-screen program has been seen on this secondary monitor ([`settled_fullscreen`]).
    fullscreen_since: Option<Instant>,
    /// The dock was brought up over a full-screen program for the Start panel ([`peek_over_fullscreen`]): until then it stays up
    /// whatever is said about the program in front.
    peek_until: Option<Instant>,
    /// The latest region requested for the middle window. Placing the window again cancels any pending retry.
    region: Option<Rc<MiddleRegion>>,
    /// How far (device px) the side islands' glass is lowered inside their windows now ([`side_drop`]): nothing for the usual side
    /// islands and for a dock at its full height.
    side_drop: i32,
    /// The bands (device px) told to this monitor's work area lately, newest first (`monitors::remember_band`); empty for the home dock,
    /// whose band is the desktop toolbar's.
    told_bands: Vec<i32>,
    /// Auto-hide: the islands are away below the screen's edge ([`autohide_step`]).
    tucked: bool,
    /// Auto-hide: when the pointer was last over the dock (or a panel of it was open).
    inside_at: Option<Instant>,
    /// Auto-hide's slide ([`slide_tuck`]): counts the slides begun, so that a later one (or a show or hide at once) stops the one under
    /// way; and whether one is under way now (the windows are off their places).
    slide_gen: u32,
    sliding: bool,
    /// Where each island of the slide under way has got to (0 up, 1 away; a little past either end while it rises before going
    /// or settles on its spring): a slide the other way begins there, not at its own start.
    slide_each: Vec<(isize, f32)>,
    /// Auto-hide: since when the pointer has been at the screen's edge without leaving it (`Settings::dock_reveal_delay`).
    edge_since: Option<Instant>,
    /// Live screen-space glass rect reported by `MiddleIsland` (used by One island to track thin/compact/hover frames).
    live_middle_glass: Option<Rect>,
    /// Live `(dx, dy)` pixel shift applied to `RightIsland` in One island compact mini mode so the whole pill stays centred.
    right_shift: (i32, i32),
    /// How far (device px, along the edge) the middle island's glass begins after the layout's: a low dock sets its icons close
    /// together. Kept over a new layout, until the next frame says it anew.
    lead_shift: i32,
    /// Current `(dx, dy)` pixel offset while an autohide slide is active (used by HyperGlass One island backdrop).
    slide_offset: (i32, i32),
}

impl Dock {
    fn placed_of(&self, kind: Kind) -> Option<&Placed> {
        self.placed.iter().find(|p| p.kind == kind)
    }
}

pub struct Host {
    system: Option<DockSystem>,
    /// The docks: the home dock first, then the secondary monitors' in the order of `monitors::order`.
    docks: Vec<Dock>,
    /// The next number for a secondary dock.
    next_id: u32,
    /// The monitor the panels, the app menu and the previews work on (see the top of this file).
    active: MonId,
    /// The width of the clock block (dock units): the secondary right islands are made of it and the bell.
    clock_width: f32,
    prefs: Prefs,
    settings_stamp: Option<SystemTime>,
    /// The Dock's switch (`dock_enabled`) as this host last read it: a host that has seen it on stops when it reads it off
    /// ([`switch_stops`]).
    switch_on: bool,
    /// The size the Dock page's slider gives while it is dragged (see `rf_win::dock::size_live`): the dock follows the slider's messages
    /// and keeps the settings file from overruling it until the drag is over.
    live: SizeLive,
    /// Looks for a full-screen program on the secondary monitors; there only while one exists.
    secondary_watch: Option<Task<()>>,
    /// Auto-hide: watches the pointer at the screen's bottom edge; there only while the setting is on.
    autohide_watch: Option<Task<()>>,
    /// The primary monitor as the last layout saw it: a layout event that comes from another monitor's change does not move the home
    /// dock, and a panel open on the home dock stays where it is for it.
    last_primary: Option<MonitorInfo>,
    /// Incremented on each display wake so at most one delayed band-backdrop recovery retry stays active.
    wake_gen: u64,
    /// Polls backdrop brightness for adaptive tone; runs only while `Settings::dock_adaptive_tone` is on.
    tone_watch: Option<Task<()>>,
    /// True while an active incoming remote-desktop host session forces the Dock off capture-excluded HyperGlass (#1046).
    remote_plain: bool,
    /// True while the graphics card does not keep up with HyperGlass (`glass::watch_slow_card`): the Dock has its solid fill meanwhile.
    slow_plain: bool,
    /// Polls for incoming remote-desktop host sessions; runs only while the Dock uses HyperGlass.
    remote_watch: Option<Task<()>>,
}

impl Global for Host {}

impl Host {
    fn effective_plain(&self) -> bool {
        self.prefs.effective_plain() || self.remote_plain || self.slow_plain
    }

    fn dock(&self, mon: MonId) -> Option<&Dock> {
        self.docks.iter().find(|d| d.id == mon)
    }

    fn dock_mut(&mut self, mon: MonId) -> Option<&mut Dock> {
        self.docks.iter_mut().find(|d| d.id == mon)
    }

    fn home(&self) -> &Dock {
        &self.docks[0]
    }

    /// The dock the panels work on (the home dock when it is gone).
    fn active_dock(&self) -> &Dock {
        self.dock(self.active).unwrap_or_else(|| self.home())
    }

    /// The monitor and the area a dock's islands are placed in. The home dock: the work area with our own toolbar band put back, so the
    /// islands do not climb the screen by the band's height. A secondary dock: its monitor's work area, with the band it keeps there put
    /// back, whether Explorer's taskbar is shown (a toolbar of the dock's own) or hidden by us (`monitors::placement_area`).
    fn area_of(&self, dock: &Dock) -> Option<(MonitorInfo, Rect)> {
        if dock.id.is_home() {
            self.system.as_ref().and_then(|s| s.placement_area()).or_else(|| rf_win::dock::primary_monitor().map(|m| (m, m.work)))
        } else {
            Some(secondary_area(dock.monitor, self.prefs.position, &dock.told_bands))
        }
    }

    /// The monitor and the area the HOME dock's islands are placed in.
    fn area(&self) -> Option<(MonitorInfo, Rect)> {
        self.area_of(self.home())
    }

    /// The layout for a dock's display as it is now.
    fn compute_geo(&self, dock: &Dock) -> Option<Geo> {
        // Keep positioning the windows we have if making the separate left window failed during a settings change.
        self.compute_geo_for(dock, dock.geo.map_or(self.prefs.merge_left, |g| g.merged))
    }

    fn compute_geo_for(&self, dock: &Dock, merged: bool) -> Option<Geo> {
        let (mon, area) = self.area_of(dock)?;
        let size = fitted_factor(&self.prefs, &mon, dock.id.is_home());
        let side_size = fitted_side_factor(&self.prefs, &mon, dock.id.is_home());
        Some(geo_for(&mon, area, dock.widths, if self.prefs.low { dock.low_saving } else { 0.0 }, size, side_size, self.prefs.side_tall, self.prefs.apps_left, self.prefs.start_space(rf_win::dock::size::unit(mon.scale(), size), rf_win::dock::size::unit(mon.scale(), side_size)), self.prefs.position, self.prefs.unified, merged))
    }

    /// The scale and the size factor a dock is drawn at.
    fn scale_size_of(&self, dock: &Dock) -> Option<(f32, f32)> {
        let (mon, _) = self.area_of(dock)?;
        Some((mon.scale(), fitted_factor(&self.prefs, &mon, dock.id.is_home())))
    }

    /// The scale and the side-island size factor a dock is drawn at.
    fn scale_side_size_of(&self, dock: &Dock) -> Option<(f32, f32)> {
        let (mon, _) = self.area_of(dock)?;
        Some((mon.scale(), fitted_side_factor(&self.prefs, &mon, dock.id.is_home())))
    }

    /// What a dock holds at its width now (the home dock: everything, at every width).
    fn content_of(&self, dock: &Dock) -> Content {
        if dock.id.is_home() {
            return Content::HOME;
        }
        let Some((mon, area)) = self.area_of(dock) else { return dock.content };
        let unit = rf_win::dock::size::unit(mon.scale(), fitted_factor(&self.prefs, &mon, false)).max(0.01);
        let side_unit = rf_win::dock::size::unit(mon.scale(), fitted_side_factor(&self.prefs, &mon, false)).max(0.01);
        // (on a side edge the side islands stand, and are measured along it: issue 2192)
        let vertical = self.prefs.position.is_vertical();
        let (left_field, right_with_bell) = plan::secondary_lengths(vertical, Search::Field, self.clock_width, true);
        let (left_button, _) = plan::secondary_lengths(vertical, Search::Button, self.clock_width, true);
        // (the launchers at the left island's right end are part of what it wants, so the search field gives way before the middle
        // island is squeezed: issue 3072)
        let pins = super::left::pins_extra(dock.left_pins);
        let (left_field, left_button) = (left_field + pins, left_button + pins);
        monitors::content(
            false,
            &Wants {
                area: layout::edge_axes(area, self.prefs.position).width() as f32 / side_unit,
                left_field,
                left_button,
                right_with_bell,
                middle: dock.widths.middle * (unit / side_unit),
            },
        )
    }

    /// Whether there is more than the home dock (apps shown where their windows are only make sense then).
    fn has_secondary(&self) -> bool {
        self.docks.len() > 1
    }
}

/// The area a secondary dock is placed in: its monitor's work area, with the band the dock keeps there put back when the work area is
/// the monitor less that band ([`monitors::placement_area`]). Whether Explorer's taskbar is shown or hidden by us makes no difference:
/// the band is kept either way (a toolbar of the dock's own while the taskbar is shown, the guard's work area while it is hidden), and
/// the islands stand inside it (issue 2191).
fn secondary_area(monitor: MonitorInfo, edge: DockEdge, told: &[i32]) -> (MonitorInfo, Rect) {
    let area = monitors::placement_area(layout::edge_axes(monitor.rect, edge), layout::edge_axes(monitor.work, edge), told);
    (monitor, layout::edge_axes_back(area, edge))
}

/// The layout for a monitor, the area the islands are placed in, the islands' widths (dock units) and the dock's size factors. Every
/// length of the layout is a number of dock units, so the layout is given the unit (the monitor's scale times the size) where it used
/// to be given the monitor's scale: the one place the size enters.
/// `side_size`: the independent size factor for the left and right islands (equal to `size` when `dock_side_same` is on).
/// `side_tall`: the side islands are as tall as the middle one (the setting); the layout then gives them at least that height at rest.
/// `apps_left`: the middle island beside the left one (the bottom edge only, issue 2004).
/// `left_centre`: the left island this many design units before the middle one, the two centred together (the bottom edge only,
/// issue 971), or with `apps_left` only that space between the two ([`Prefs::start_space`], issue 3158).
/// `low_saving`: how much narrower (dock units) a dock that stays low draws its middle island, around its centre. Start and the apps
/// stand beside each other as they are DRAWN: placed by the full width, half of it stood between them on top of the chosen space.
fn geo_for(mon: &MonitorInfo, area: Rect, widths: Widths, low_saving: f32, size: f32, side_size: f32, side_tall: bool, apps_left: bool, left_centre: Option<f32>, edge: DockEdge, unified: bool, merged: bool) -> Geo {
    let scale = mon.scale();
    let unit = rf_win::dock::size::unit(scale, size);
    let side_unit = rf_win::dock::size::unit(scale, side_size);
    let side_tall = side_tall || unified || edge.is_vertical();
    let place = |widths| if merged { layout::two_islands_on_edge(area, unit, side_unit, widths, side_tall, edge, apps_left) }
        else { layout::islands_sized_on_edge(area, unit, side_unit, widths, side_tall, edge, apps_left, left_centre) };
    // (one island follows its drawn glass by itself, and without the chosen space the apps are in the middle whatever their width)
    let beside = left_centre.is_some() && !merged && !unified && !edge.is_vertical();
    let drawn = Widths { middle: widths.middle - low_saving, ..widths };
    let low = (beside && low_saving > 0.0).then(|| place(drawn));
    // (with no room even for the low row its icons are squeezed, and save less than `low_saving`: the full width it is)
    let low = low.filter(|i| i.middle.width() >= layout::px(drawn.middle, unit));
    let slack_px = if low.is_some() { layout::px(low_saving / 2.0, unit) } else { 0 };
    let islands = low.unwrap_or_else(|| place(widths));
    // "Tek ada": join the islands edge-to-edge and centre the combined pill along the screen edge
    let islands = if unified { layout::joined_centred(islands, area, unit, edge) } else { islands };
    let growth_px = layout::growth_room_on_edge(&islands, unit, edge);
    // The island's window and the row in it keep the full width, which the view contracts around the centre.
    let islands = Islands { middle: Rect { left: islands.middle.left - slack_px, right: islands.middle.right + slack_px, ..islands.middle }, ..islands };
    let mut placements = layout::placements_on_edge(&islands, mon.rect, unit, layout::shadow_on(), edge);
    // That width may begin before the monitor (few things on Start's side, many apps): the window still ends where its monitor does,
    // and nothing is drawn beyond (the margin to the full width is less than nothing there).
    if slack_px > 0 {
        let w = &mut placements.middle.window;
        *w = Rect { left: w.left.max(mon.rect.left), right: w.right.min(mon.rect.right), ..*w };
    }
    Geo {
        scale,
        unit,
        side_unit,
        islands,
        placements,
        growth_px,
        slack_px,
        merged,
        area_width: layout::edge_axes(area, edge).width(),
    }
}

/// The size factor the dock is drawn at on this monitor: the setting, cut to what the screen's width can hold (`size_live::fit_to_width`).
/// The ONE place the setting becomes a factor, so the layout, the band and the views cannot disagree about it.
/// `home`: the main monitor's dock; the others may have a size of their own.
fn fitted_factor(prefs: &Prefs, mon: &MonitorInfo, home: bool) -> f32 {
    size_live::factor(size_live::fit_to_width(prefs.size_for(home).permille(), layout::edge_axes(mon.work, prefs.position).width() as f32 / mon.scale()))
}

/// The size factor the left and right islands are drawn at on this monitor: `dock_side_size` (or `dock_size` when `dock_side_same`
/// is on), cut to what the screen's width can hold so the two side islands never overlap on a narrow display.
fn fitted_side_factor(prefs: &Prefs, mon: &MonitorInfo, home: bool) -> f32 {
    if prefs.unified {
        return fitted_factor(prefs, mon, home);
    }
    let permille = super::size_pref::side_permille(prefs.side_same, prefs.side_size, prefs.size_for(home));
    size_live::factor(size_live::fit_to_width(permille, layout::edge_axes(mon.work, prefs.position).width() as f32 / mon.scale()))
}

/// Whether a size slider is at work: the islands follow it but the deferred work (the band, the icons) has not been done yet.
pub fn dock_edge(cx: &App) -> DockEdge {
    cx.try_global::<Host>().map_or_else(|| cx.try_global::<Settings>().map_or(DockEdge::Bottom, |s| s.dock_position.edge()), |h| h.prefs.position)
}

/// The device names of the secondary monitors that have a dock right now: the host keeps their work areas itself when no shell window
/// exists, so a secondary dock whose monitor still carries an old taskbar band stops floating inside it.
pub(crate) fn secondary_dock_monitors(cx: &App) -> Vec<String> {
    cx.try_global::<Host>()
        .map(|h| h.docks.iter().filter_map(|d| d.name.clone()).collect())
        .unwrap_or_default()
}

/// Start and search stand in the middle with the apps ("Start and search in the middle"): on a bottom dock, apps not on the left.
pub fn start_in_middle(cx: &App) -> bool {
    cx.try_global::<Host>().is_some_and(|h| h.prefs.left_centre.is_some() && !h.prefs.apps_left && !h.prefs.position.is_vertical())
}

pub fn vertical(cx: &App) -> bool {
    dock_edge(cx).is_vertical()
}

/// A screen point in the dock's logical axes (along the edge, inward): the point form of [`layout::edge_axes`], for the pointer
/// checks that compare a cursor with logical rectangles. The PIXEL under the pointer is converted, not a point without a size: on the
/// left and top edges the axes are mirrored, and there a bare point on the outermost row fell just outside the monitor, so a dock that
/// had hidden itself did not come back when the pointer was pushed against its edge (issue 1996).
pub fn logical_point(cursor: (i32, i32), edge: DockEdge) -> (i32, i32) {
    let r = layout::edge_axes(Rect::new(cursor.0, cursor.1, cursor.0 + 1, cursor.1 + 1), edge);
    (r.left, r.top)
}

pub fn size_drag_active(cx: &App) -> bool {
    cx.try_global::<Host>().is_some_and(|h| h.live.dragging())
}

fn host_mut(cx: &mut App) -> Option<&mut Host> {
    if cx.has_global::<Host>() { Some(cx.global_mut::<Host>()) } else { None }
}

// ---------------------------------------------------------------- what the views and the panels ask

/// The screen rectangle (device px) of an island's VISIBLE glass at rest, on the ACTIVE monitor: what a panel is put above and lined up
/// with, and what a click on the island's own button is told from a click outside. NOT the island's window: that is larger (a transparent
/// margin, the middle island's headroom and widening room) and, besides, keeps the system's invisible resize frame. The numbers are the
/// layout's own (`Placement::glass`), the very rectangle the glass is drawn in, so they cannot disagree with it and do not ask Windows
/// anything.
pub fn visible_glass_rect(kind: Kind, cx: &App) -> Option<Rect> {
    let h = cx.try_global::<Host>()?;
    visible_glass_rect_on(h.active_dock().id, kind, cx)
}

fn shift_rect(r: Rect, d: (i32, i32)) -> Rect {
    Rect::new(r.left + d.0, r.top + d.1, r.right + d.0, r.bottom + d.1)
}

/// How far the one bar goes with a slide at `offset`: never away from the screen's edge. The islands rise a little before they go; the
/// bar would leave a gap under it. Pure.
fn bar_offset(edge: DockEdge, (dx, dy): (i32, i32)) -> (i32, i32) {
    match edge {
        DockEdge::Bottom => (0, dy.max(0)),
        DockEdge::Top => (0, dy.min(0)),
        DockEdge::Right => (dx.max(0), 0),
        DockEdge::Left => (dx.min(0), 0),
    }
}

/// True when One island is active in solid/plain mode (painted natively by GPUI with square touching inner seam).
pub fn unified_solid(cx: &App) -> bool {
    cx.try_global::<Host>().is_some_and(|h| h.prefs.unified && (h.effective_plain() || !crate::settings::glass_available()))
}

/// True while an active incoming remote-desktop session is temporarily forcing the Dock onto its solid fill.
pub(super) fn is_remote_plain(cx: &App) -> bool {
    cx.try_global::<Host>().is_some_and(|h| h.remote_plain || h.slow_plain)
}

/// [`visible_glass_rect`] for the dock on this monitor.
pub fn visible_glass_rect_on(mon: MonId, kind: Kind, cx: &App) -> Option<Rect> {
    let d = cx.try_global::<Host>()?.dock(mon)?;
    let g = d.geo?;
    (kind != Kind::Left || !g.merged).then(|| {
        let r = g.glass(kind);
        if kind == Kind::Right && d.right_shift != (0, 0) {
            shift_rect(r, d.right_shift)
        } else {
            r
        }
    })
}

/// The middle glass a pop-up of this monitor's dock is placed from: [`visible_glass_rect_on`], as low as it is drawn while the dock
/// stays low under the pointer (`rf_win::dock::thin::popup_glass`).
pub fn popup_glass_rect_on(mon: MonId, cx: &App) -> Option<Rect> {
    let (glass, unit, edge) = (visible_glass_rect_on(mon, Kind::Middle, cx)?, dock_unit_on(mon, cx)?, dock_edge(cx));
    // (task buttons with titles are drawn thin for good, see the middle island's `render`)
    let titles = super::thin::window_titles();
    let sq = if titles { Squeeze::at(0.0) } else { super::thin::squeeze(mon, cx) };
    let stays_low = titles || super::thin::keep_thin_on_hover(mon, cx);
    Some(layout::edge_axes_back(rf_win::dock::thin::popup_glass(layout::edge_axes(glass, edge), stays_low, &sq, unit), edge))
}

/// Whether this monitor's dock is away from the screen (auto-hide tucked, or hidden for a full-screen program): no icon of it is on
/// screen to fly a minimized window to (issue 2759). `false` while the host or the dock is unknown, which tells nothing about away.
pub fn dock_away_on(mon: MonId, cx: &App) -> bool {
    cx.try_global::<Host>().and_then(|h| h.dock(mon)).is_some_and(|d| d.tucked || d.fullscreen)
}

/// Whether an island can be seen now or is still moving during an auto-hide slide. Yes for a dock that is still being made, so that
/// nothing that changes meanwhile is left undrawn.
pub fn dock_frame_visible_on(mon: MonId, cx: &App) -> bool {
    cx.try_global::<Host>().and_then(|h| h.dock(mon)).is_none_or(|d| dock_frame_visible(d.tucked, d.fullscreen, d.sliding))
}

fn dock_frame_visible(tucked: bool, fullscreen: bool, sliding: bool) -> bool {
    sliding || (!tucked && !fullscreen)
}

fn notify_right_island(mon: MonId, cx: &mut App) {
    if let Some(right) = right_island_on(mon, cx) {
        right.update(cx, |_, cx| cx.notify());
    }
}

/// A side island's glass as it is DRAWN NOW on this monitor's dock (device px, screen coordinates): [`visible_glass_rect_on`] with its
/// top where a thin dock's tall side island has it at the moment. For what is placed on the island's own content (the tray strip's
/// cells, which are centred in the glass) and for the panels above it: an open panel leaves a thin dock thin (`thin::open_anything`).
pub fn current_glass_rect_on(mon: MonId, kind: Kind, cx: &App) -> Option<Rect> {
    let dock = cx.try_global::<Host>()?.dock(mon)?;
    let glass = visible_glass_rect_on(mon, kind, cx)?;
    Some(if kind == Kind::Middle { glass } else { lowered_on(glass, dock.side_drop, dock_edge(cx)) })
}

/// [`current_glass_rect_on`] for the dock in use.
pub fn current_glass_rect(kind: Kind, cx: &App) -> Option<Rect> {
    current_glass_rect_on(active(cx), kind, cx)
}

pub(super) fn leading_is_merged(mon: MonId, cx: &App) -> bool {
    cx.try_global::<Host>().and_then(|h| h.dock(mon)).and_then(|d| d.geo).is_some_and(|g| g.merged)
}

pub(super) fn leading_kind(cx: &App) -> Kind {
    if leading_is_merged(active(cx), cx) { Kind::Middle } else { Kind::Left }
}

/// The last length the host accepted; a view can be created before its dock is registered (issue 1939).
pub(super) fn left_width_on(mon: MonId, cx: &App) -> Option<f32> {
    cx.try_global::<Host>().and_then(|h| h.dock(mon)).map(|d| d.widths.left)
}

/// The one island of Start and the apps stands at the screen's left end ("Everything at the left" with the left island merged): it
/// gets narrower and wider at its other end only. It did so around its centre, and a thin Dock began far from the edge.
pub(super) fn starts_at_the_edge(mon: MonId, cx: &App) -> bool {
    let Some(host) = cx.try_global::<Host>() else { return false };
    let p = &host.prefs;
    p.apps_left && !p.unified && !p.position.is_vertical() && host.dock(mon).and_then(|d| d.geo).is_some_and(|g| g.merged)
}

/// The leading row's share of the rest glass. Space is reserved for apps even when there are many idle pins (issue 1939).
pub(super) fn leading_width_on(mon: MonId, cx: &App) -> f32 {
    let Some(d) = cx.try_global::<Host>().and_then(|h| h.dock(mon)) else { return 0.0 };
    let Some(g) = d.geo.filter(|g| g.merged) else { return 0.0 };
    let width = layout::edge_axes(g.glass(Kind::Middle), dock_edge(cx)).width() as f32 / g.unit;
    plan::leading_width(d.widths.left, d.widths.middle, width)
}

/// START is placed by its leading row, not the right edge of the app row or a missing left window (issue 1939).
pub(super) fn start_anchor(cx: &App) -> Option<Rect> {
    let mon = active(cx);
    let kind = leading_kind(cx);
    let glass = visible_glass_rect_on(mon, kind, cx)?;
    if kind == Kind::Left { return Some(glass); }
    // A dock that stays low while Start is open is narrower than the layout's (`compact_wanted`): placed from the layout's glass, the
    // panel stood far to the left of the island. One that grows is as wide as the layout says by the time the panel is open.
    let shift = if super::thin::keep_thin_on_hover(mon, cx) { cx.try_global::<Host>()?.dock(mon)?.lead_shift } else { 0 };
    let glass = plan::begun_later(glass, dock_edge(cx), shift);
    Some(plan::leading_rect(glass, dock_edge(cx), leading_width_on(mon, cx), dock_unit_on(mon, cx)?))
}

/// The glass of this monitor's dock that is FULL height, as one rectangle: what a window docked to the band's edge is measured against
/// (`rf_win::dock::thin::docked_under`: a window that lies under it makes the dock thin, because the full glass reaches into the work
/// area). The middle island's glass; with side islands as tall as the dock it reaches from the left island's left edge to the right
/// island's right edge, so a window snapped beside the middle island counts too (a tall side island would lie on its lowest rows).
pub fn full_glass_span_on(mon: MonId, cx: &App) -> Option<Rect> {
    let host = cx.try_global::<Host>()?;
    let geo = host.dock(mon)?.geo?;
    let edge = host.prefs.position;
    let axes = |r| layout::edge_axes(r, edge);
    let logical = Islands { left: axes(geo.islands.left), middle: axes(geo.islands.middle), right: axes(geo.islands.right) };
    Some(layout::edge_axes_back(full_glass_span(&logical, host.prefs.side_tall || edge.is_vertical()), edge))
}

fn full_glass_span(islands: &Islands, side_tall: bool) -> Rect {
    if side_tall {
        let left = if islands.left.width() == 0 && islands.left.height() == 0 { islands.middle.left } else { islands.left.left };
        Rect { left, right: islands.right.right, ..islands.middle }
    } else { islands.middle }
}

/// How high the side islands' glass is on this monitor's dock at this moment, in side-island dock units: the usual height, the middle
/// island's with the setting for tall side islands, and between the two while such a dock goes thin or grows back.
pub fn side_height_on(mon: MonId, cx: &App) -> f32 {
    let Some(host) = cx.try_global::<Host>() else { return layout::SIDE_HEIGHT };
    match host.dock(mon).and_then(|d| d.geo.map(|g| (g, d.side_drop))) {
        Some((g, drop)) => (layout::edge_axes(g.glass(Kind::Right), host.prefs.position).height() - drop) as f32 / g.side_unit.max(0.01),
        None => layout::side_height(host.prefs.side_tall),
    }
}

/// The active monitor's scale and work area (device px): what a panel is kept inside.
pub fn monitor_work(cx: &App) -> Option<(f32, Rect)> {
    let h = cx.try_global::<Host>()?;
    let (mon, _) = h.area_of(h.active_dock())?;
    Some((mon.scale(), mon.work))
}

/// The home (primary) monitor's scale and work area: what the tray strip, which is the home dock's, works from.
pub fn home_work(cx: &App) -> Option<(f32, Rect)> {
    let (mon, _) = cx.try_global::<Host>()?.area()?;
    Some((mon.scale(), mon.work))
}

/// Device px per dock unit (the monitor's scale times the dock's size) as of the last layout, for the dock on this monitor.
/// `None` before a layout.
pub fn dock_unit_on(mon: MonId, cx: &App) -> Option<f32> {
    cx.try_global::<Host>()?.dock(mon)?.geo.map(|g| g.unit)
}

/// Device px per side-island dock unit on the active monitor (equal to `unit` when `dock_side_same` is on).
pub fn side_unit(cx: &App) -> Option<f32> {
    let h = cx.try_global::<Host>()?;
    h.active_dock().geo.map(|g| g.side_unit)
}

/// [`side_unit`] for the dock on this monitor.
pub fn side_unit_on(mon: MonId, cx: &App) -> Option<f32> {
    cx.try_global::<Host>()?.dock(mon)?.geo.map(|g| g.side_unit)
}

/// What the left island needs to decide whether its weather has room for the condition line: the display's width (the work area) and
/// the right and the middle islands' widths, all in side-island dock units. From the last layout the host worked out, so no question is
/// asked of Windows (the left island asks at every frame). `None` before the host has seen a monitor. The weather is the home dock's.
pub fn weather_room(cx: &App) -> Option<(f32, f32, f32)> {
    let host = cx.try_global::<Host>()?;
    let home = host.home();
    let geo = home.geo?;
    let u = if geo.merged { geo.unit } else { geo.side_unit }.max(0.01);
    Some((geo.area_width as f32 / u, home.widths.right * geo.side_unit / u, home.widths.middle * geo.unit / u))
}

/// An island's window on the home monitor: for the tray strip, which takes the keyboard for the home dock's right island.
pub fn home_island_window(kind: Kind, cx: &App) -> Option<(AnyWindowHandle, isize)> {
    cx.try_global::<Host>()?.home().placed_of(kind).map(|p| (p.handle, p.hwnd))
}

/// An island's window on this monitor's dock: for the grown glass, which raises the island it grew from (its own monitor's, whatever
/// the pointer has made the active one since).
pub fn island_window_on(mon: MonId, kind: Kind, cx: &App) -> Option<(AnyWindowHandle, isize)> {
    cx.try_global::<Host>()?.dock(mon)?.placed_of(kind).map(|p| (p.handle, p.hwnd))
}

/// An island's glass on the active monitor (its tone is the panel's).
/// The dock in use: its monitor and its left island's glass (what the Start button's menu opens from). With Start and the apps on one
/// island there is no left one and the logo is on the middle one: Win+X then said that there was no Dock (Discord, 1.3.5-beta.3).
pub fn active_left_glass(cx: &App) -> Option<(MonId, Rc<RefCell<IslandGlass>>)> {
    let h = cx.try_global::<Host>()?;
    let d = h.active_dock();
    Some((d.id, d.placed_of(Kind::Left).or_else(|| d.placed_of(Kind::Middle))?.glass.clone()))
}

pub fn island_glass(kind: Kind, cx: &App) -> Option<Rc<RefCell<IslandGlass>>> {
    let h = cx.try_global::<Host>()?;
    h.active_dock().placed_of(kind).map(|p| p.glass.clone())
}

/// The right island's view of the dock on this monitor (a panel that grows out of it tells it to draw again when the growth starts and ends).
pub fn right_island_on(mon: MonId, cx: &App) -> Option<Entity<RightIsland>> {
    cx.try_global::<Host>()?.dock(mon)?.right.clone()
}

/// Every dock's right island (the bell's badge is on all of them).
pub fn right_islands(cx: &App) -> Vec<Entity<RightIsland>> {
    cx.try_global::<Host>().map(|h| h.docks.iter().filter_map(|d| d.right.clone()).collect()).unwrap_or_default()
}

/// Every dock's left island (what is typed in the Start panel is shown on the one whose panel it is, and kept on the others).
pub fn left_islands(cx: &App) -> Vec<Entity<LeftIsland>> {
    cx.try_global::<Host>().map(|h| h.docks.iter().filter_map(|d| d.left.clone()).collect()).unwrap_or_default()
}

/// The left island's view of the dock on this monitor.
pub fn left_island_on(mon: MonId, cx: &App) -> Option<Entity<LeftIsland>> {
    cx.try_global::<Host>()?.dock(mon)?.left.clone()
}

/// Whether this window is one of the islands' windows, on any monitor.
pub fn is_island_window(hwnd: isize, cx: &App) -> bool {
    cx.try_global::<Host>().is_some_and(|h| h.docks.iter().any(|d| d.placed.iter().any(|p| p.hwnd == hwnd)))
}

/// The middle island's view of the dock on this monitor.
pub(super) fn middle_island_on(mon: MonId, cx: &App) -> Option<Entity<MiddleIsland>> {
    cx.try_global::<Host>()?.dock(mon)?.middle.clone()
}

/// The device name of the monitor this dock is on (`\\.\DISPLAY2`); `None` for the home dock, which follows the primary monitor
/// whatever it is called, and for a dock that is not there.
pub(super) fn monitor_name_on(mon: MonId, cx: &App) -> Option<String> {
    cx.try_global::<Host>()?.dock(mon)?.name.clone()
}

/// Every dock's middle island (the thin dock, a new size and the settings tell them all).
pub(super) fn middle_islands(cx: &App) -> Vec<(MonId, Entity<MiddleIsland>)> {
    cx.try_global::<Host>().map(|h| h.docks.iter().filter_map(|d| d.middle.clone().map(|m| (d.id, m))).collect()).unwrap_or_default()
}

/// Whether a full-screen application is in front on the ACTIVE monitor (its islands are hidden): what the panels and the pop-ups ask.
pub fn is_fullscreen(cx: &App) -> bool {
    cx.try_global::<Host>().is_some_and(|h| h.active_dock().fullscreen)
}

/// Whether the active monitor's dock is up for a moment over a full-screen program ([`peek_over_fullscreen`]), the moment not yet
/// looked at again.
pub fn is_peeking(cx: &App) -> bool {
    cx.try_global::<Host>().is_some_and(|h| h.active_dock().peek_until.is_some())
}

/// Whether a full-screen application is in front on ANY monitor that has a dock: the keyboard layer stands down for it.
pub fn any_fullscreen(cx: &App) -> bool {
    cx.try_global::<Host>().is_some_and(|h| h.docks.iter().any(|d| d.fullscreen))
}

/// What the dock on this monitor holds.
pub fn content_on(mon: MonId, cx: &App) -> Content {
    cx.try_global::<Host>().and_then(|h| h.dock(mon)).map_or(Content::HOME, |d| d.content)
}

/// The dock's size factor on this monitor (1.0 before the dock has published its environment). The home dock's is the global `Env`'s.
pub fn size_on(mon: MonId, cx: &App) -> f32 {
    env_on(mon, cx).size
}

/// The left and right islands' size factor on this monitor: follows [`size_on`] when `dock_side_same` is on, otherwise the
/// independent side-island scale fitted to this monitor's width.
pub fn side_size_on(mon: MonId, cx: &App) -> f32 {
    let Some(h) = cx.try_global::<Host>() else { return size_on(mon, cx) };
    if h.prefs.side_same || h.prefs.unified {
        return size_on(mon, cx);
    }
    h.dock(mon)
        .and_then(|d| h.scale_side_size_of(d))
        .map_or_else(|| rf_win::dock::size::sane(size_live::factor(super::size_pref::side_permille(h.prefs.side_same, h.prefs.side_size, h.prefs.size_for(mon.is_home())))), |(_, s)| rf_win::dock::size::sane(s))
}

/// The environment of the dock on this monitor: the system's look (shared) with this monitor's scale and size. The home dock's is the
/// global one, bit for bit.
pub fn env_on(mon: MonId, cx: &App) -> Env {
    let env = cx.try_global::<Env>().copied().unwrap_or_else(|| Env::read_sized(1.0, 1.0));
    if mon.is_home() {
        return env;
    }
    let Some(h) = cx.try_global::<Host>() else { return env };
    match h.dock(mon).and_then(|d| h.scale_size_of(d)) {
        Some((scale, size)) => Env { scale: if scale > 0.0 { scale } else { 1.0 }, size: rf_win::dock::size::sane(size), ..env },
        None => env,
    }
}

/// The docks' monitors: the number of each dock and its monitor as it was last placed for. The home dock's is the primary monitor's.
pub fn dock_monitors(cx: &App) -> Vec<(MonId, MonitorInfo)> {
    let Some(h) = cx.try_global::<Host>() else { return Vec::new() };
    h.docks.iter().filter_map(|d| h.area_of(d).map(|(m, _)| (d.id, m))).collect()
}

/// What apps the dock on this monitor shows: the rule and the monitor (its handle) it is applied for. Everywhere (nothing is asked about
/// any window) when there is only one dock: a single monitor, or the switch off, is the dock of before.
pub fn apps_rule(mon: MonId, cx: &App) -> (monitors::AppsWhere, isize) {
    let Some(h) = cx.try_global::<Host>() else { return (monitors::AppsWhere::Everywhere, 0) };
    let handle = h.dock(mon).and_then(|d| h.area_of(d)).map_or(0, |(m, _)| m.handle);
    monitors::rule_for(h.docks.len(), h.prefs.apps_where.rule_on(mon == MonId::HOME), handle)
}

/// How many docks there are (1: today's single dock).
pub fn dock_count(cx: &App) -> usize {
    cx.try_global::<Host>().map_or(1, |h| h.docks.len())
}

/// The dock whose monitor the pointer is on (the home dock when it is on none).
pub fn monitor_at_pointer(cx: &App) -> MonId {
    let pointer = rf_win::dock::zoomwatch::pointer().map(|(x, y, _)| (x, y));
    let rects: Vec<(MonId, Rect)> = dock_monitors(cx).into_iter().map(|(id, m)| (id, m.rect)).collect();
    monitors::panel_target(None, pointer, &rects, &MonId::HOME)
}

/// The monitor the panels, the app menu and the previews work on now.
pub fn active(cx: &App) -> MonId {
    cx.try_global::<Host>().map_or(MonId::HOME, |h| h.active_dock().id)
}

/// An island of this monitor was pressed or hovered: the pop-ups work there from now on. Ignored while a panel is open (it keeps its
/// monitor until it is gone).
pub fn set_active(mon: MonId, cx: &mut App) {
    if super::panel::is_open(cx) {
        return;
    }
    force_active(mon, cx);
}

/// An island of this monitor wants a pop-up (a preview, a menu) placed on its own monitor: true when the pop-ups work there now. False
/// while a panel is open on another monitor's dock: everything the pop-ups ask (work area, glass, unit) would answer for that other
/// monitor, so the pop-up would be placed from the wrong monitor's numbers.
pub fn claim_active(mon: MonId, cx: &mut App) -> bool {
    set_active(mon, cx);
    active(cx) == mon
}

/// Whether the dock on this monitor is hidden for a full-screen program.
pub(super) fn is_fullscreen_on(mon: MonId, cx: &App) -> bool {
    cx.try_global::<Host>().and_then(|h| h.dock(mon)).is_some_and(|d| d.fullscreen)
}

/// A panel is being opened on this monitor.
pub(super) fn force_active(mon: MonId, cx: &mut App) {
    if let Some(h) = host_mut(cx)
        && h.dock(mon).is_some()
    {
        h.active = mon;
    }
}

/// The base of every island view: the window-sized box, text colour, and - only while the glass is not running - the island's own
/// rounded translucent fill, so the dock is never invisible. The colours are the island's palette at this moment (see `tone.rs`);
/// `size` is the dock's size factor (the lengths here are dock units). `line`: [`bar_line_side`].
pub fn island_box(pal: Palette, fallback: bool, size: f32, line: Option<usize>) -> Div {
    div()
        .size_full()
        .text_size(px(13. * size))
        .text_color(pal.text().hsla())
        .when(fallback, |d| match line {
            None => d.bg(pal.fallback_fill().hsla()).rounded(px(radius() * size)),
            // (a fill of its own, one pixel short on that side: the box and what stands in it stay where they are)
            Some(side) => {
                let fill = div().absolute().inset_0().bg(pal.fallback_fill().hsla()).rounded(px(radius() * size));
                d.child(match side { 0 => fill.left(px(1.)), 1 => fill.top(px(1.)), 2 => fill.right(px(1.)), _ => fill.bottom(px(1.)) })
            }
        })
}

/// The side on which the islands' fill leaves the bar's line free, if any ([`Prefs::bar_line_side`]).
pub fn bar_line_side(cx: &App) -> Option<usize> {
    cx.try_global::<Host>()?.prefs.bar_line_side()
}

/// What a view needs of its island's glass for one frame: the palette now, and a request for another frame while the foreground is
/// still turning from one look to the other.
pub fn frame_palette(glass: &RefCell<IslandGlass>, window: &mut Window) -> (Palette, bool) {
    let now = backdrop::now_ms();
    let (pal, settled, fallback) = {
        let g = glass.borrow();
        // (a solid island paints its own fill like one whose glass is not running, unless handed off to a unified merged bar or set to 0%)
        (g.palette(now), g.tone_settled(now), !g.merged() && !g.opacity_zero() && (g.fallback() || g.plain()))
    };
    if !settled {
        window.request_animation_frame();
    }
    (pal, fallback)
}

/// Effective font family for the dock islands and panels (follows rustyfiles' `font`).
pub(super) fn dock_font(cx: &App) -> Option<String> {
    cx.try_global::<Settings>().and_then(crate::settings::effective_dock_font)
}

/// Font family for dock text inputs: follows Settings' `font` when set, otherwise the system font.
pub(super) fn dock_input_font(cx: &App) -> SharedString {
    dock_font(cx).map(Into::into).unwrap_or_else(|| rf_ui::theme::system_font(cx))
}

/// The root of the left and the right island's window: the island's own view, inset by its margin, so that the view
/// sees a box exactly as big as the glass (which is how it was laid out when the window was as big as the glass). The middle island lays
/// itself out in the whole window.
struct Frame<V: Render + 'static> {
    inner: Entity<V>,
    mon: MonId,
    kind: Kind,
    /// Inset the view by the margins (the left and the right island); the middle island lays itself out in the whole window.
    inset: bool,
}

impl<V: Render + 'static> Render for Frame<V> {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let [l, t, r, b] = if self.inset { insets_on(self.mon, self.kind, cx).margins } else { [0.0; 4] };
        let font = dock_font(cx);
        div().size_full().when_some(font, |d, f| d.font_family(f)).pl(px(l)).pt(px(t)).pr(px(r)).pb(px(b)).child(self.inner.clone())
    }
}

/// Runs `job` from the message loop, outside any update of the app (see the module docs).
pub(super) fn on_message_loop(cx: &App, job: impl FnOnce() + 'static) {
    cx.foreground_executor()
        .spawn(async move {
            job();
        })
        .detach();
}

/// An island view reports that its contents need another width (logical px): the islands are placed again. False when the width was
/// not taken: this monitor's dock is not in the host yet (an island is made before its dock is, `make_islands`), so the island must
/// not remember it as sent (issue 2192).
pub fn set_width(mon: MonId, kind: Kind, width: f32, cx: &mut App) -> bool {
    let Some(host) = host_mut(cx) else { return false };
    let Some(dock) = host.dock_mut(mon) else { return false };
    let slot = match kind {
        Kind::Left => &mut dock.widths.left,
        Kind::Middle => &mut dock.widths.middle,
        Kind::Right => &mut dock.widths.right,
    };
    if (*slot - width).abs() < 0.5 {
        return true;
    }
    *slot = width;
    request_layout(cx);
    true
}

/// [`set_width`] for the middle island, with how much narrower a low dock draws it.
pub fn set_middle_width(mon: MonId, width: f32, low_saving: f32, cx: &mut App) -> bool {
    if let Some(dock) = host_mut(cx).and_then(|h| h.dock_mut(mon)) {
        dock.low_saving = low_saving;
    }
    set_width(mon, Kind::Middle, width, cx)
}

/// The left island of `mon`'s dock has `n` launchers at its right end now (issue 3072): the dock is placed again, because what the
/// island holds at this width may change with them. False when the host has no dock for it yet; the island tells it again with its
/// next width.
pub fn set_left_pins(mon: MonId, n: usize, cx: &mut App) -> bool {
    let Some(host) = host_mut(cx) else { return false };
    let Some(dock) = host.dock_mut(mon) else { return false };
    if dock.left_pins == n {
        return true;
    }
    dock.left_pins = n;
    request_layout(cx);
    true
}

/// What the system is told about one island's window for a layout: where it is, and which part of it takes the pointer (`None`: the
/// island's own view decides, see [`request_layout`]).
struct Job {
    hwnd: isize,
    window: Rect,
    parts: Option<Vec<hit::Part>>,
}

/// The pieces of a window that take the pointer when nothing sticks out of the glass: the glass itself.
fn rest_parts(pl: &Placement, unit: f32) -> Vec<hit::Part> {
    side_parts(pl, unit, 0, DockEdge::Bottom)
}

/// [`rest_parts`] for a side island whose glass is lowered by `drop` device px.
fn side_parts(pl: &Placement, unit: f32, drop: i32, edge: DockEdge) -> Vec<hit::Part> {
    side_parts_for(pl, unit, drop, edge, false)
}

fn side_parts_for(pl: &Placement, unit: f32, drop: i32, edge: DockEdge, square_leading: bool) -> Vec<hit::Part> {
    let g = lowered_on_edge(pl.glass_in_window(), drop, edge);
    let r = layout::px(radius(), unit) as f32;
    let extra: Vec<[f32; 4]> = if square_leading {
        let strip = if edge.is_vertical() {
            [g[0], g[1], g[2], r.min(g[3] * 0.5)]
        } else {
            [g[0], g[1], r.min(g[2] * 0.5), g[3]]
        };
        vec![strip]
    } else {
        Vec::new()
    };
    hit::parts(g, r, &extra, pl.window.width(), pl.window.height())
}

/// A glass rectangle (x, y, w, h) with its top `drop` px lower and its bottom where it was.
fn lowered(glass: [f32; 4], drop: i32) -> [f32; 4] {
    let d = (drop as f32).clamp(0.0, glass[3].max(0.0));
    [glass[0], glass[1] + d, glass[2], glass[3] - d]
}

fn lowered_on_edge(glass: [f32; 4], drop: i32, edge: DockEdge) -> [f32; 4] {
    // (the glass keeps the side towards its own edge and shrinks from the side facing the desktop: Bottom keeps its bottom,
    // Top its top, Right its right, Left its left; the vertical cases are the transposed `lowered`)
    let d = drop as f32;
    match edge {
        DockEdge::Bottom => lowered(glass, drop),
        DockEdge::Top => [glass[0], glass[1], glass[2], (glass[3] - d).max(0.0)],
        DockEdge::Right => [glass[0] + d, glass[1], (glass[2] - d).max(0.0), glass[3]],
        DockEdge::Left => [glass[0], glass[1], (glass[2] - d).max(0.0), glass[3]],
    }
}

fn lowered_rect(glass: Rect, drop: i32) -> Rect {
    Rect { top: glass.top + drop.clamp(0, glass.height().max(0)), ..glass }
}

/// A glass rectangle lowered by `drop` px on `edge`: lowered in the logical frame (its top moves down) and converted back.
/// The screen-coordinate form of [`lowered_on_edge`].
fn lowered_on(glass: Rect, drop: i32, edge: DockEdge) -> Rect {
    layout::edge_axes_back(lowered_rect(layout::edge_axes(glass, edge), drop), edge)
}

/// How far (device px) the side islands' glass is lowered at this moment. With the setting for side islands as tall as the dock the
/// layout makes their glass, and the window around it, as high as the middle island's (`full_px`); while the dock is thin the middle
/// glass is lower, and the side ones follow it pixel for pixel (`thin::glass_height_px`, the same numbers the middle island draws
/// with), so the three are one height at every moment of the motion. Without the setting the side islands never move: nothing.
#[cfg(test)]
pub fn side_drop(tall: bool, full_px: i32, unit: f32, sq: &Squeeze) -> i32 {
    side_drop_for(tall, full_px, unit, unit, sq)
}

/// [`side_drop`] when the side islands have their own `side_unit`: never shrinks a tall side island below its own scaled height
/// (`px(SIDE_HEIGHT, side_unit)`), so enlarged side contents are never clipped while the middle island goes thin.
pub fn side_drop_for(tall: bool, full_px: i32, unit: f32, side_unit: f32, sq: &Squeeze) -> i32 {
    if !tall || sq.is_full() {
        return 0;
    }
    let min_side = layout::px(layout::SIDE_HEIGHT, side_unit);
    let now = (rf_win::dock::thin::glass_height_px(sq, unit, full_px as f32).round() as i32).max(min_side);
    (full_px - now).clamp(0, full_px.max(0))
}

/// The middle island of this dock is drawn at this squeeze (called with every frame of it): side islands that are as tall as the dock
/// get their glass, the part of their window that takes the pointer and their view's box for it. Nothing is done when the height is the
/// one they have. Like the middle island's frame, the region and the glass go in one task from the message loop, the region first.
pub fn set_side_squeeze(mon: MonId, sq: &Squeeze, cx: &mut App) {
    let square_right = unified_solid(cx);
    let Some(host) = host_mut(cx) else { return };
    let edge = host.prefs.position;
    let unified = host.prefs.unified;
    // (a vertical dock's side islands are columns as wide as the middle island at rest and keep that width while the dock is thin:
    // the date needs it, see `size_pref::band_thickness_for`; as one island all of them follow the middle one)
    let tall = unified || (host.prefs.side_tall && !edge.is_vertical());
    let Some(dock) = host.dock_mut(mon) else { return };
    let Some(geo) = dock.geo else { return };
    let drop = side_drop_for(tall, layout::edge_axes(geo.glass(Kind::Right), edge).height(), geo.unit, geo.side_unit, sq);
    if drop == dock.side_drop {
        return;
    }
    dock.side_drop = drop;
    let jobs: Vec<(isize, Rc<RefCell<IslandGlass>>, [f32; 4], Vec<hit::Part>)> = dock
        .placed
        .iter()
        .filter(|p| p.kind != Kind::Middle)
        .map(|p| {
            let pl = geo.placement(p.kind);
            (p.hwnd, p.glass.clone(), lowered_on_edge(pl.glass_in_window(), drop, edge), side_parts_for(&pl, geo.side_unit, drop, edge, square_right && p.kind == Kind::Right))
        })
        .collect();
    let (left, right) = (dock.left.clone(), dock.right.clone());
    cx.spawn(async move |cx| {
        for (hwnd, glass, shape, parts) in jobs {
            hit::set_region(hwnd, &parts);
            glass.borrow_mut().set_shape(shape);
        }
        // the views are laid out in the glass as it is now (`insets_on`): they draw again
        cx.update(|cx| {
            if let Some(v) = &left {
                v.update(cx, |_, cx| cx.notify());
            }
            if let Some(v) = &right {
                v.update(cx, |_, cx| cx.notify());
            }
        });
    })
    .detach();
    // (the gaps beside a side island are as high as its glass, and so is the room beside its "Show desktop" strip)
    super::corners::refresh(cx);
    super::gaps::refresh(cx);
    // (and an open panel stands on its glass: it follows the top edge)
    super::panel::side_glass_moved(mon, cx);
    if cx.try_global::<Host>().is_some_and(|h| h.prefs.unified && !h.effective_plain()) {
        cx.defer(super::band_backdrop::refresh);
    }
}

/// Places the windows of every dock by the current work area, scale and widths. The rectangles are worked out now, the windows are moved
/// from the message loop. Each side island's glass is told where it is in its window, and its window's region is set to its glass.
/// The middle island is different: its region and its glass follow the icons that stand out of the glass, which only its view knows
/// (a rest region here would cut off an icon that is grown at this moment), so it is only told to draw again, and the region it was
/// last given is forgotten so that the view's next frame sets it for the new window even if its pieces came out the same.
pub fn request_layout(cx: &mut App) {
    // (how thin each dock is right now: a tall side island's glass is placed for it, see `side_drop`)
    let squeezes: Vec<(MonId, Squeeze)> = cx.try_global::<Host>().map(|h| h.docks.iter().map(|d| (d.id, super::thin::squeeze(d.id, cx))).collect()).unwrap_or_default();
    let square_right = unified_solid(cx);
    let Some(host) = host_mut(cx) else { return };
    let edge = host.prefs.position;
    let unified = host.prefs.unified;
    // (a vertical dock's side columns are not lowered: see `set_side_squeeze`)
    let tall = unified || (host.prefs.side_tall && !edge.is_vertical());
    let mut jobs: Vec<(Job, bool)> = Vec::new();
    for (id, sq) in squeezes {
        // (what the dock holds depends on the room it has, and the layout on what it holds: the content first)
        let content = host.dock(id).map(|d| host.content_of(d));
        let Some(dock) = host.dock(id) else { continue };
        let Some(geo) = host.compute_geo(dock) else { continue };
        if let Some(dock) = host.dock_mut(id) {
            if let Some(c) = content {
                dock.content = c;
            }
            dock.geo = Some(geo);
            let drop = side_drop_for(tall, layout::edge_axes(geo.glass(Kind::Right), edge).height(), geo.unit, geo.side_unit, &sq);
            dock.side_drop = drop;
            if !unified || sq.is_full() {
                dock.right_shift = (0, 0);
            }
            let rshift = dock.right_shift;
            let place = !dock.sliding;
            // (a parked island stays parked: a new layout moves its home, not the island onto the display while a full-screen program
            // is in front, and the homes kept while parked follow the new layout so coming back puts each island where the layout says
            // then — after a resolution, scale or monitor change: issue 3200)
            let parked = place && !dock.parked.is_empty();
            for p in &dock.placed {
                let pl = geo.placement(p.kind);
                let own = p.kind != Kind::Middle;
                if own {
                    p.glass.borrow_mut().set_shape(lowered_on_edge(pl.glass_in_window(), drop, edge));
                }
                let win = if p.kind == Kind::Right && rshift != (0, 0) { shift_rect(pl.window, rshift) } else { pl.window };
                // (set down again past the whole virtual screen: a resolution or monitor change can move its edge)
                let at = if parked { parked_rect(win, edge) } else { win };
                jobs.push((Job { hwnd: p.hwnd, window: at, parts: own.then(|| side_parts_for(&pl, geo.side_unit, drop, edge, square_right && p.kind == Kind::Right)) }, place));
            }
            if parked {
                let homes = island_windows(dock);
                dock.parked = homes;
            }
            dock.region = None;
            if place {
                dock.live_middle_glass = None;
            }
        }
    }
    on_message_loop(cx, move || {
        for (j, place) in jobs {
            if place {
                island::place(j.hwnd, j.window);
            }
            if let Some(parts) = &j.parts {
                hit::set_region(j.hwnd, parts);
            }
        }
    });
    // the views' margins follow, and the middle islands send their region and their glass for the new window
    cx.refresh_windows();
    // a panel grown out of an island works its glass out again for the island's new rectangle (nothing when none is grown)
    super::panel::layout_applied(cx);
    // where the thin dock's "near" is follows the rectangles
    super::thin::layout_applied(cx);
    // the corners follow the monitors, and the taskbar's hide
    super::corners::refresh(cx);
    super::gaps::refresh(cx);
    super::band_backdrop::refresh(cx);
}

/// A middle island's frame of the animation: where its glass is inside its window (device px) and which parts of the window take the
/// pointer: the glass, icons that stand out of it, and item-aligned strips to the window edge. Called for every frame while the icons are
/// from what was sent last. What is sent goes in ONE task from the message loop, the region first and then the glass: the window's
/// region only ever lags the scene by the task, and never lets the system clip a glass or an icon that has just grown (the region is
/// only a pixel larger than they are).
pub fn set_middle_frame(mon: MonId, glass: &Rc<RefCell<IslandGlass>>, shape: [f32; 4], parts: Vec<hit::Part>, cx: &mut App) {
    let (hwnd, shape_moved) = {
        let g = glass.borrow();
        (g.hwnd(), g.shape() != shape)
    };
    if hwnd == 0 {
        return;
    }
    let (region, pill_moved, move_right, lead_moved) = {
        let Some(host) = host_mut(cx) else { return };
        let unified = host.prefs.unified;
        let use_glass_pill = unified && !host.effective_plain() && crate::settings::glass_available();
        let edge = host.prefs.position;
        let Some(dock) = host.dock_mut(mon) else { return };
        let live = dock.geo.map(|g| {
            let w = g.placement(Kind::Middle).window;
            Rect::new(
                w.left + shape[0].round() as i32,
                w.top + shape[1].round() as i32,
                w.left + (shape[0] + shape[2]).round() as i32,
                w.top + (shape[1] + shape[3]).round() as i32,
            )
        });
        let lead_shift = dock.geo.zip(live).map_or(0, |(g, live)| layout::edge_axes(live, edge).left - layout::edge_axes(g.glass(Kind::Middle), edge).left);
        let lead_moved = std::mem::replace(&mut dock.lead_shift, lead_shift) != lead_shift;
        let mut move_right: Option<(isize, Rect)> = None;
        if unified {
            if let (Some(g), Some(live_r)) = (dock.geo, live) {
                let rest_m = layout::edge_axes(g.glass(Kind::Middle), edge);
                let live_m = layout::edge_axes(live_r, edge);
                let delta = live_m.right - rest_m.right;
                let next_shift = if edge.is_vertical() { (0, delta) } else { (delta, 0) };
                if next_shift != dock.right_shift {
                    dock.right_shift = next_shift;
                    if !dock.sliding && !dock.tucked && !dock.fullscreen {
                        if let Some(rp) = dock.placed_of(Kind::Right) {
                            move_right = Some((rp.hwnd, shift_rect(g.placement(Kind::Right).window, next_shift)));
                        }
                    }
                }
            }
        } else if dock.right_shift != (0, 0) {
            dock.right_shift = (0, 0);
            if !dock.sliding && !dock.tucked && !dock.fullscreen {
                if let (Some(g), Some(rp)) = (dock.geo, dock.placed_of(Kind::Right)) {
                    move_right = Some((rp.hwnd, g.placement(Kind::Right).window));
                }
            }
        }
        let pill_moved = use_glass_pill && live.is_some() && (dock.live_middle_glass != live || move_right.is_some());
        if live.is_some() {
            dock.live_middle_glass = live;
        }
        (MiddleRegion::queue(&mut dock.region, parts), pill_moved, move_right, lead_moved)
    };
    if lead_moved {
        super::panel::lead_moved(mon, cx);
    }
    if region.is_none() && !shape_moved && !pill_moved && move_right.is_none() {
        return;
    }
    let glass = glass.clone();
    cx.spawn(async move |cx| {
        if let Some((rhwnd, rwin)) = move_right {
            island::place(rhwnd, rwin);
        }
        let apply = || region.as_ref().and_then(|r| MiddleRegion::apply(r, |parts| hit::set_region(hwnd, parts)));
        let taken = apply();
        glass.borrow_mut().set_shape(shape);
        // The pointer may have stopped on this frame. Give Windows one more chance even if no further frame comes (issue 6720).
        if taken == Some(false) {
            cx.background_executor().timer(Duration::from_millis(16)).await;
            // SetWindowRgn leaves repainting to the app. Redraw only if the retry actually replaced the region.
            if apply() == Some(true) {
                cx.update(|cx| {
                    if let Some(middle) = middle_island_on(mon, cx) {
                        middle.update(cx, |_, cx| cx.notify());
                    }
                });
            }
        }
    })
    .detach();
    if pill_moved {
        cx.defer(super::band_backdrop::refresh);
    }
}

struct MiddleRegion {
    parts: Vec<hit::Part>,
    refused: Cell<bool>,
}

impl MiddleRegion {
    /// Skip identical frames while the request is pending or accepted. A refusal leaves the same pieces eligible again.
    fn queue(last: &mut Option<Rc<Self>>, parts: Vec<hit::Part>) -> Option<Weak<Self>> {
        if last.as_ref().is_some_and(|r| !r.refused.get() && r.parts == parts) {
            return None;
        }
        let region = last.insert(Rc::new(Self { parts, refused: Cell::new(false) }));
        Some(Rc::downgrade(region))
    }

    /// A newer frame, a layout or closing the Dock drops the old request. It must never overwrite the new window region.
    fn apply(request: &Weak<Self>, set: impl FnOnce(&[hit::Part]) -> bool) -> Option<bool> {
        let region = request.upgrade()?;
        let taken = set(&region.parts);
        region.refused.set(!taken);
        Some(taken)
    }
}

/// The rectangle of the whole virtual screen: the union of every monitor's rectangle (device px), the room a full-screen program's
/// island is parked outside of. `None` when the system lists no monitor.
fn virtual_screen() -> Option<Rect> {
    let mut monitors = monitors::displays().into_iter().map(|d| d.info.rect);
    let first = monitors.next()?;
    Some(monitors.fold(first, |a, r| Rect::new(a.left.min(r.left), a.top.min(r.top), a.right.max(r.right), a.bottom.max(r.bottom))))
}

/// How far past the virtual screen's edge a parked island stands.
const PARK_GAP: i32 = 64;

/// Where a full-screen program parks an island: its client rectangle moved wholly past the dock edge of the whole virtual screen, so
/// the window stays shown (and keeps its glass) while no part of it touches any monitor. The union matters: past this monitor's edge
/// may be a neighbouring monitor's screen when one stands below or to the right.
fn parked_rect(r: Rect, edge: DockEdge) -> Rect {
    let Some(screen) = virtual_screen() else { return r };
    match edge {
        DockEdge::Bottom => {
            let dy = screen.bottom + PARK_GAP - r.top;
            Rect::new(r.left, r.top + dy, r.right, r.bottom + dy)
        }
        DockEdge::Top => {
            let dy = screen.top - PARK_GAP - r.bottom;
            Rect::new(r.left, r.top + dy, r.right, r.bottom + dy)
        }
        DockEdge::Right => {
            let dx = screen.right + PARK_GAP - r.left;
            Rect::new(r.left + dx, r.top, r.right + dx, r.bottom)
        }
        DockEdge::Left => {
            let dx = screen.left - PARK_GAP - r.right;
            Rect::new(r.left + dx, r.top, r.right + dx, r.bottom)
        }
    }
}

/// Shows or hides the islands of one dock (a full-screen application is in front on its monitor, or left it).
fn next_gen(counter: &Cell<u64>) -> u64 {
    let next = counter.get().wrapping_add(1);
    counter.set(next);
    next
}

fn is_current_gen(queued: u64, current: u64) -> bool {
    queued == current
}

fn next_home_pending(was_pending: bool, leaving: bool, stopped_slide: bool) -> bool {
    if leaving {
        false
    } else {
        was_pending || stopped_slide
    }
}

fn apply_visibility(mon: MonId, cx: &mut App) {
    // A slide that takes the dock away is left to run: it hides the islands at its end anyway. Stopped here, the dock vanished in the
    // middle of its slide whenever a full-screen program came in front during it: the Windows key that put the Start panel away over
    // a game gives the game the keyboard back only after the panel has shrunk into its island, by which time auto-hide's slide has
    // begun (a click on the game brings the game in front before the slide begins, and the dock slid away in full).
    let leaving = host_mut(cx).and_then(|h| h.dock_mut(mon)).is_some_and(|d| slide_ends_hidden(d.sliding, d.tucked));
    // any other slide under way stops here, and its windows go back to their places
    let stopped = if leaving {
        None
    } else {
        host_mut(cx).and_then(|h| h.dock_mut(mon)).map(|d| {
            d.slide_gen = d.slide_gen.wrapping_add(1);
            std::mem::replace(&mut d.sliding, false)
        })
    };
    // (the middle island tells the shell hook again where minimized windows go: at the icon that is on screen, or nowhere while the
    // dock is away (issue 2759); taken out first so the borrow of the host below is free)
    let middle = host_mut(cx).and_then(|h| h.dock_mut(mon)).and_then(|d| d.middle.take());
    if let Some(middle) = &middle {
        middle.update(cx, |v, cx| v.visibility_changed(cx));
    }
    if let Some(middle) = middle
        && let Some(h) = host_mut(cx)
        && let Some(d) = h.dock_mut(mon)
    {
        d.middle = Some(middle);
    }
    if mon.is_home()
        && let Some(right) = host_mut(cx).and_then(|h| h.dock(mon)).and_then(|d| d.right.clone())
    {
        right.update(cx, |v, cx| v.language_setting_changed(cx));
    }
    let Some(host) = cx.try_global::<Host>() else { return };
    // Update topmost suppression before any island/corner/gap/backdrop work is queued so no
    // secondary-monitor window re-asserts HWND_TOPMOST while a full-screen app is active on any monitor.
    island::set_topmost_suppressed(host.docks.iter().any(|d| d.fullscreen));
    let Some(dock) = host.dock(mon) else { return };
    let visible = !host.prefs.desktop_only && !dock.fullscreen && !dock.tucked;
    let for_fullscreen = dock.fullscreen;
    // (with the info level on in log-filter.txt: which window sent the dock away, issue 6110)
    if log::log_enabled!(log::Level::Info) {
        let seen = if for_fullscreen { rf_win::dock::fullscreen::seen_on(dock.monitor.rect) } else { String::new() };
        log::info!("dock: {} on {}: full screen {for_fullscreen}, auto-hidden {} {seen}", if visible { "shown" } else { "hidden" }, dock.name.as_deref().unwrap_or("the main monitor"), dock.tucked);
    }
    // (a slide left to run hides and puts back the islands itself)
    let vis_gen_cell = dock.visibility_gen.clone();
    let vis_gen = next_gen(&vis_gen_cell);
    let home_pending = dock.home_pending.clone();
    home_pending.set(next_home_pending(home_pending.get(), leaving, stopped == Some(true)));
    let already_parked = !dock.parked.is_empty();
    let islands: Vec<(isize, Rc<RefCell<IslandGlass>>)> = if leaving { Vec::new() } else { dock.placed.iter().map(|p| (p.hwnd, p.glass.clone())).collect() };
    let home: Vec<(isize, Rect)> = if home_pending.get() && !already_parked && !leaving { island_windows(dock) } else { Vec::new() };
    let panel_here = host.active_dock().id == mon;
    // Full-screen parking (issue 3200, Windows 10): hiding an island with ShowWindow and showing it again after the full-screen
    // program leaves can leave its glass backdrop black (the reopened Desktop Duplication capture presents a broken picture, and
    // neither a new duplication nor a whole new device brings it back). Keep the windows shown and only move them past the whole
    // virtual screen while the program is in front, then put them back at their home rectangles. Only when the glass is drawn from
    // the capture: with the plain fill or Performance mode hiding works and costs nothing. Off every monitor the glass engine counts
    // a window as not seen (rf-glass `measure`), so its capture still closes after the grace and a game does not pay for them.
    let edge = host.prefs.position;
    let glass_drawn = !host.effective_plain() && crate::settings::glass_available();
    // (Windows 10 only for now: it was tried there and nowhere else)
    let windows_10 = (1..rf_win::osver::WIN11_BUILD).contains(&rf_win::osver::build());
    let stay_parked = windows_10 && !visible && for_fullscreen && glass_drawn && !dock.tucked;
    let park = stay_parked && !leaving && !already_parked && dock.geo.is_some();
    let parked_homes: Vec<(isize, Rect)> = if park || already_parked { island_windows(dock) } else { Vec::new() };
    let (park_move, coming_back): (Vec<(isize, Rect)>, Vec<(isize, Rect)>) = if park {
        let moved: Vec<(isize, Rect)> = parked_homes.iter().map(|(h, r)| (*h, parked_rect(*r, edge))).collect();
        if let Some(d) = host_mut(cx).and_then(|h| h.dock_mut(mon)) {
            d.parked = parked_homes;
        }
        (moved, Vec::new())
    } else if already_parked && !stay_parked {
        // (the program left, the dock hides another way now, or the glass is no longer drawn from the capture: the islands come back
        // to where the layout puts them now, not to rectangles kept from before a resolution, scale or monitor change)
        let kept = host_mut(cx).and_then(|h| h.dock_mut(mon)).map(|d| std::mem::take(&mut d.parked)).unwrap_or_default();
        let back = if parked_homes.is_empty() { kept } else { parked_homes };
        (Vec::new(), back)
    } else {
        (Vec::new(), Vec::new())
    };
    let restored = !coming_back.is_empty();
    let clears_home = !park_move.is_empty() || !coming_back.is_empty() || !home.is_empty();
    on_message_loop(cx, move || {
        if !is_current_gen(vis_gen, vis_gen_cell.get()) {
            return;
        }
        // (hidden before they are put back: a slide away stopped by a full-screen program moved the islands back while they were
        // still shown, and the dock flashed up at its place for a frame before it went (issue 2718))
        if !visible && park_move.is_empty() && !already_parked {
            for (h, g) in &islands {
                island::set_visible(*h, false);
                g.borrow_mut().end_opening_cloak();
            }
        }
        // (parked straight from where the stopped slide left them: put back first, they flashed up while still shown)
        for (h, r) in home.into_iter().filter(|_| park_move.is_empty()) {
            island::place(h, r);
        }
        for (h, r) in park_move {
            island::place(h, r);
        }
        for (h, r) in coming_back {
            island::place(h, r);
            if visible {
                island::raise(h);
            } else {
                island::set_visible(h, false);
            }
        }
        if clears_home {
            home_pending.set(false);
        }
        if !visible {
            // Also clear any opening cloak after parking off-screen or hiding a formerly parked island (#3394).
            for (_, g) in &islands {
                g.borrow_mut().end_opening_cloak();
            }
        }
        if visible && !restored {
            for (h, _) in islands {
                island::set_visible(h, true);
            }
        }
    });
    if visible {
        // Tray snapshots are kept while the dock is away; redraw once it returns (issue 5354).
        notify_right_island(mon, cx);
    }
    // a panel above an island hidden for a full-screen program would float on its own. Not for an auto-hidden dock: a panel opens
    // above it and the auto-hide watch brings the dock up for it (`kept`); closing here closed the Start panel opened over a game
    // whenever Windows' "no full-screen program" came before that watch (issue 2718)
    if for_fullscreen && panel_here {
        super::panel::close(rf_win::dock::panel::CloseCause::FullScreen, cx);
    }
    // (a full-screen program takes the screen's corners too)
    super::corners::refresh(cx);
    super::gaps::refresh(cx);
    super::band_backdrop::refresh(cx);
    super::thin::sync_poller(cx);
}

/// Per-monitor inputs for the maximised-dock backdrop animator (`band_backdrop.rs`).
/// Returns `None` when the host is missing or the backdrop setting is `Off` so `refresh` can retract cleanly (issue 1065).
pub(super) fn backdrop_inputs(cx: &App) -> Option<Vec<super::band_backdrop::MonInput>> {
    let host = cx.try_global::<Host>()?;
    if host.prefs.desktop_only {
        return None;
    }
    let plain = host.effective_plain();
    // "Tek ada" (issues 1864, 3385): in solid mode GPUI paints the seamless unified pill directly on Middle+Right;
    // in HyperGlass mode `band_backdrop` supplies the continuous refracting glass pill behind them.
    let unified = host.prefs.unified;
    let style = if unified {
        if plain || !crate::settings::glass_available() {
            return None;
        }
        rf_win::dock::band_backdrop::Style::MergeBar
    } else {
        match host.prefs.maximized_backdrop {
            crate::settings::DockMaximizedBackdrop::Off => return None,
            // (a followed theme without glass, or a remote session where glass would vanish from capture: the bar is solid too)
            _ if host.prefs.theme_solid || host.remote_plain || host.slow_plain => rf_win::dock::band_backdrop::Style::Solid,
            crate::settings::DockMaximizedBackdrop::MergeBar => rf_win::dock::band_backdrop::Style::MergeBar,
            crate::settings::DockMaximizedBackdrop::Blur => rf_win::dock::band_backdrop::Style::Blur,
            crate::settings::DockMaximizedBackdrop::Solid => rf_win::dock::band_backdrop::Style::Solid,
        }
    };
    let always = host.prefs.backdrop_always;
    let hide_maximized = host.prefs.hide_maximized;
    let read_pending = !unified && (!always || hide_maximized) && super::thin::is_read_pending(cx);
    let sys_dark = cx.try_global::<Env>().is_none_or(|e| e.dark);
    // (the One bar following the app's theme takes the theme's tone and fill, not the system's)
    let app_pal = host.prefs.app_theme.then(|| super::look::app_theme(sys_dark));
    let dark = app_pal.as_ref().map_or(sys_dark, |p| p.dark);
    let solid_theme = app_pal.as_ref().map(super::look::solid_bar_rgb);
    let edge = host.prefs.position;
    let bar_slides = host.prefs.bar_slides();
    let glass_avail = crate::settings::glass_available();
    let use_glass = match style {
        rf_win::dock::band_backdrop::Style::MergeBar => !plain && glass_avail,
        rf_win::dock::band_backdrop::Style::Blur => glass_avail,
        rf_win::dock::band_backdrop::Style::Solid => false,
    };
    let mons = host.docks
        .iter()
        .filter_map(|d| {
            let hwnds: Vec<isize> = d.placed.iter().map(|p| p.hwnd).collect();
            let behind_hwnd = rf_win::dock::band_backdrop::lowest_island(&hwnds);
            let middle_hwnd = d.placed_of(Kind::Middle).map_or(0, |p| p.hwnd);
            let (mon, area) = host.area_of(d).unwrap_or((d.monitor, d.monitor.rect));
            let (scale, size) = host.scale_size_of(d)?;
            let unit = rf_win::dock::size::unit(scale, size);
            let fallback = rf_win::dock::thin::reserved_thickness(unit, super::thin::band_is_thin_on(d.id, cx));
            let band = rf_win::dock::band_backdrop::band_rect(area, mon.work, edge, fallback);
            let maximized = (!always || hide_maximized) && super::thin::is_maximized_on(d.id, cx);
            // (the switch hides the bar for a MAXIMISED window, not for one merely snapped to the band)
            let stands = if hide_maximized { super::thin::is_zoomed_on(d.id, cx) } else { maximized };
            // (the bar that slides with its islands is up until they are away)
            let tucked = d.tucked && !(bar_slides && d.sliding);
            let wanted = if unified {
                // one Dock is a look at rest too: it stands while the dock is up (and while sliding out) and hides with it
                rf_win::dock::band_backdrop::wanted_unified(d.fullscreen, d.tucked && !d.sliding)
            } else {
                rf_win::dock::band_backdrop::wanted(host.prefs.reserve, d.fullscreen, tucked, stands, always, hide_maximized)
            };
            let rest_side = |kind: Kind| {
                let g = d.geo?.glass(kind);
                Some(lowered_on(g, d.side_drop, edge))
            };
            let left_glass = d.placed_of(Kind::Left).and_then(|_| rest_side(Kind::Left));
            let sq = super::thin::squeeze(d.id, cx);
            let rest_middle = d.geo.map(|g| {
                let raw = layout::edge_axes(g.glass(Kind::Middle), edge);
                let cur_h = if sq.is_full() {
                    raw.height()
                } else {
                    rf_win::dock::thin::glass_height_px(&sq, unit, raw.height() as f32).round() as i32
                };
                let drop = (raw.height() - cur_h).max(0);
                lowered_on(layout::edge_axes_back(raw, edge), drop, edge)
            });
            let middle_glass = if unified { d.live_middle_glass.or(rest_middle) } else { rest_middle };
            let right_glass = rest_side(Kind::Right).map(|r| if unified && d.right_shift != (0, 0) { shift_rect(r, d.right_shift) } else { r });
            // the one Dock's glass: the bounding rectangle of the islands as they are drawn now
            let pill = if unified {
                rf_win::dock::band_backdrop::union_rects(&[left_glass, middle_glass, right_glass].into_iter().flatten().collect::<Vec<_>>()).map(|r| {
                    if d.sliding && d.slide_offset != (0, 0) { shift_rect(r, d.slide_offset) } else { r }
                })
            } else {
                None
            };
            let left_win = d.placed_of(Kind::Left).and(d.geo).map(|g| g.placement(Kind::Left).window);
            let middle_win = d.geo.map(|g| g.placement(Kind::Middle).window);
            let right_win = d.geo.map(|g| g.placement(Kind::Right).window);
            // A bar under way is where the slide has it, and so are the islands whose glass it takes over.
            let by = if bar_slides && d.sliding { bar_offset(edge, d.slide_offset) } else { (0, 0) };
            let moved = |r: Rect| shift_rect(r, by);
            let (band, left_glass, middle_glass, right_glass) = (moved(band), left_glass.map(moved), middle_glass.map(moved), right_glass.map(moved));
            let (left_win, middle_win, right_win) = (left_win.map(moved), middle_win.map(moved), right_win.map(moved));
            let radius_px = super::backdrop::radius_px(unit);
            let effective_dark = if app_pal.is_none() && use_glass && style == rf_win::dock::band_backdrop::Style::MergeBar {
                d.placed_of(Kind::Middle).map_or(dark, |p| p.glass.borrow().dark())
            } else {
                dark
            };
            Some(super::band_backdrop::MonInput {
                mon: d.id,
                wanted,
                fullscreen: d.fullscreen,
                tucked,
                sliding: d.sliding,
                monitor_rect: area,
                read_pending,
                style,
                dark: effective_dark,
                use_glass,
                edge,
                band,
                left_glass,
                middle_glass,
                right_glass,
                left_win,
                middle_win,
                right_win,
                radius_px,
                solid_theme,
                behind_hwnd,
                middle_hwnd,
                unified,
                pill,
            })
        })
        .collect();
    Some(mons)
}

/// Applies per-island HyperGlass shader effects (progressive pixel-by-pixel clip rects during `MergeBar`)
/// and per-island backdrop tone locks (`[Left, Middle, Right]`).
pub(super) fn sync_island_effects(
    states: &[(
        MonId,
        rf_win::glass::GlassEffects,
        rf_win::glass::GlassEffects,
        rf_win::glass::GlassEffects,
        [Option<bool>; 3],
    )],
    cx: &mut App,
) {
    let mut tone_changed = false;
    if let Some(host) = cx.try_global::<Host>() {
        let now = backdrop::now_ms();
        for d in &host.docks {
            let (l_fx, m_fx, r_fx, tone_locks) = states
                .iter()
                .find(|(id, ..)| *id == d.id)
                .map_or(
                    (Default::default(), Default::default(), Default::default(), [None; 3]),
                    |&(_, l, m, r, locks)| (l, m, r, locks),
                );
            for p in &d.placed {
                let (fx, lock) = match p.kind {
                    Kind::Left => (l_fx, tone_locks[0]),
                    Kind::Middle => (m_fx, tone_locks[1]),
                    Kind::Right => (r_fx, tone_locks[2]),
                };
                let mut g = p.glass.borrow_mut();
                g.set_effects(fx);
                tone_changed |= g.set_backdrop_dark(lock, now);
            }
        }
    }
    if tone_changed {
        crate::shell::cover::refresh_dock_windows(cx);
    }
}

/// Opens the Dock's own right-click menu (same as Shift+Right-Click on an island) when the user right-clicks anywhere on the
/// maximised backdrop strip (`Blur`, `Solid`, or `MergeBar`), or, with the setting for it, in the room between two islands (`gaps.rs`).
pub(super) fn open_backdrop_menu(mon: MonId, screen_x: i32, screen_y: i32, cx: &mut App) {
    let Some((kind, glass)) = cx.try_global::<Host>().and_then(|host| {
        let d = host.dock(mon)?;
        let p = d.placed_of(Kind::Middle).or_else(|| d.placed.first())?;
        Some((p.kind, p.glass.clone()))
    }) else {
        return;
    };
    let anchor = if vertical(cx) { screen_y } else { screen_x };
    super::island_menu::open(
        super::island_menu::MenuRequest {
            kind,
            spot: super::island_menu::Spot::Glass,
            mon,
            offered: Vec::new(),
            tray: false,
            anchor_x: anchor as f32,
            glass,
            ime: None,
        },
        cx,
    );
}

/// Applies per-island merged hand-off states (`(mon, left, middle, right)`) from `band_backdrop.rs` (used for solid-mode fallback).
/// Any monitor not listed is released.
pub(super) fn sync_merged_islands(states: &[(MonId, bool, bool, bool)], cx: &mut App) {
    let mut changed = false;
    if let Some(host) = cx.try_global::<Host>() {
        for d in &host.docks {
            let (hl, hm, hr) = states.iter().find(|(id, ..)| *id == d.id).map_or((false, false, false), |&(_, l, m, r)| (l, m, r));
            for p in &d.placed {
                let want = match p.kind {
                    Kind::Left => hl,
                    Kind::Middle => hm,
                    Kind::Right => hr,
                };
                changed |= p.glass.borrow_mut().set_merged(want);
            }
        }
    }
    if changed {
        cx.refresh_windows();
    }
}

/// Immediately polls every island's adaptive tone (called when a Solid backdrop finishes retracting so the tint updates right away
/// instead of waiting up to `TONE_EVERY`).
pub(super) fn poll_tones_now(cx: &mut App) {
    let Some(host) = cx.try_global::<Host>() else { return };
    let now = backdrop::now_ms();
    let mut changed = false;
    for d in &host.docks {
        // the islands of one dock settle on their tones together (issue 4994); another monitor's dock has its own
        let measured: Vec<_> = d.placed.iter().map(|p| p.glass.borrow().measured()).collect();
        let mut tones = super::tone::shared_tones(&measured.iter().flatten().copied().collect::<Vec<_>>()).into_iter();
        for (p, m) in d.placed.iter().zip(&measured) {
            let mut glass = p.glass.borrow_mut();
            changed |= match m.and_then(|_| tones.next()) {
                Some(light) => glass.take_tone(light, now),
                None => glass.poll_tone(now),
            };
        }
    }
    if changed {
        crate::shell::cover::refresh_dock_windows(cx);
    }
}

/// What [`sync_tone_watch`] should do with the 250 ms adaptive-tone poller given the setting and whether it is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToneWatchAct {
    Keep,
    Start,
    StopAndRevert,
}

/// Decides whether to start, stop, or keep the periodic adaptive-tone poller.
fn tone_watch_action(adaptive_on: bool, running: bool) -> ToneWatchAct {
    match (adaptive_on, running) {
        (true, false) => ToneWatchAct::Start,
        (false, true) => ToneWatchAct::StopAndRevert,
        _ => ToneWatchAct::Keep,
    }
}

/// Runs the periodic `TONE_EVERY` adaptive-tone poller only while `Settings::dock_adaptive_tone` is enabled.
/// When toggled off, cancels the timer and polls once immediately so islands ease back to the system tone
/// while preserving any active `backdrop_dark` lock.
fn sync_tone_watch(cx: &mut App) {
    let adaptive_on = cx.try_global::<Settings>().is_some_and(|s| s.dock_adaptive_tone);
    let Some(host) = cx.try_global::<Host>() else { return };
    match tone_watch_action(adaptive_on, host.tone_watch.is_some()) {
        ToneWatchAct::Keep => {}
        ToneWatchAct::StopAndRevert => {
            if let Some(h) = host_mut(cx) {
                h.tone_watch = None;
            }
            poll_tones_now(cx);
        }
        ToneWatchAct::Start => {
            // The brightness behind each glass, four times a second: the engine measures it at its draws and keeps the last value
            // per window; here an island only looks at it. Nothing is drawn unless an island's foreground has to turn.
            let task = cx.spawn(async move |cx| {
                loop {
                    cx.background_executor().timer(TONE_EVERY).await;
                    let alive = cx.update(|cx| {
                        if !cx.has_global::<Host>() {
                            return false;
                        }
                        poll_tones_now(cx);
                        true
                    });
                    if !alive {
                        break;
                    }
                }
            });
            if let Some(h) = host_mut(cx) {
                h.tone_watch = Some(task);
            }
        }
    }
}

/// The monitors whose bottom corners are ours now (see `rf_win::dock::corners`). An auto-hidden dock counts: its corners work while it
/// is away. The taskbar's state is read now, not from the last layout.
///
/// The room beside the "Show desktop" strip belongs to the strip (issue 3286) only while the dock is on show and "Reserve room" is on.
/// With it off a maximized window lies in that room for good, and would lose its clicks there. An auto-hidden dock keeps no room
/// either (`Prefs::reserves`), but it counts here while it is out: it is over the window then anyway, and goes away again.
pub(super) fn corner_monitors(cx: &App) -> Vec<rf_win::dock::corners::Want> {
    let Some(host) = cx.try_global::<Host>() else { return Vec::new() };
    if host.prefs.desktop_only {
        return Vec::new();
    }
    let hidden = crate::shell::taskbar_hide::in_force(cx) || crate::shell::live::holds_edges();
    let strip = super::right::show_desktop_on(cx);
    host.docks
        .iter()
        .filter(|d| rf_win::dock::corners::wanted(hidden, d.fullscreen))
        .map(|d| {
            let mon = host.area_of(d).map_or(d.monitor, |(m, _)| m);
            let beside = strip && d.id.is_home() && host.prefs.reserve && !d.tucked && !d.sliding;
            rf_win::dock::corners::Want {
                mon: d.id.0,
                monitor: mon.rect,
                scale: mon.scale(),
                edge: host.prefs.position,
                strip: beside
                    .then(|| current_glass_rect_on(d.id, Kind::Right, cx))
                    .flatten()
                    .and_then(|glass| rf_win::dock::corners::beside_strip(glass, mon.rect, host.prefs.position)),
            }
        })
        .collect()
}

/// The room between the islands of every dock that is on show, for the windows that take a right click there (see
/// `rf_win::dock::gaps`). None for a dock that is hidden by a full-screen program or by auto-hide, or whose islands are sliding. A
/// side island's glass is taken as it is DRAWN NOW ([`current_glass_rect_on`]): the gap beside a tall side island of a thin dock is as
/// low as that island, and does not lie on the maximized window above it. The strip between the dock and the edge it stands at comes
/// last (`gaps::under`): the edge of the area the islands were placed in, which is the taskbar's top while Windows' taskbar is there.
pub(super) fn gaps(cx: &App) -> Vec<rf_win::dock::gaps::Gap> {
    let Some(host) = cx.try_global::<Host>() else { return Vec::new() };
    if host.prefs.desktop_only {
        return Vec::new();
    }
    let edge = host.prefs.position;
    let mut out = Vec::new();
    for d in host.docks.iter().filter(|d| !d.fullscreen && !d.tucked && !d.sliding) {
        let Some(geo) = d.geo else { continue };
        let glass: Vec<Rect> = d
            .placed
            .iter()
            .map(|p| {
                let rest = geo.glass(p.kind);
                // (a low dock's as wide as it is drawn: the rest of its rectangle lies under Start)
                if p.kind == Kind::Middle { Rect { left: rest.left + geo.slack_px, right: rest.right - geo.slack_px, ..rest } } else { lowered_on(rest, d.side_drop, edge) }
            })
            .collect();
        let hwnds: Vec<isize> = d.placed.iter().map(|p| p.hwnd).collect();
        let behind = rf_win::dock::band_backdrop::lowest_island(&hwnds);
        let mut rects = rf_win::dock::gaps::between(&glass, edge);
        rects.extend(host.area_of(d).and_then(|(_, area)| rf_win::dock::gaps::under(&glass, area, edge)));
        out.extend(rects.into_iter().enumerate().map(|(slot, rect)| rf_win::dock::gaps::Gap { mon: d.id.0, slot, rect, behind }));
    }
    out
}

/// Auto-hide: brings `mon`'s dock up now, for a panel that is about to open above it.
pub(super) fn bring_up(mon: MonId, cx: &mut App) {
    let Some(dock) = host_mut(cx).and_then(|h| h.dock_mut(mon)) else { return };
    if !dock.tucked {
        return;
    }
    dock.tucked = false;
    dock.inside_at = Some(Instant::now());
    apply_visibility(mon, cx);
}

/// Puts the (re)read system facts where the views and the glass can see them. `scale` is the home monitor's.
fn publish_env(scale: f32, cx: &mut App) {
    let size = cx.try_global::<Host>().map_or(1.0, |h| h.area().map_or_else(|| h.prefs.size.factor(), |(m, _)| fitted_factor(&h.prefs, &m, true)));
    let env = Env::read_sized(scale, size);
    let old = cx.try_global::<Env>().copied();
    let changed = old != Some(env);
    cx.set_global(env);
    if let Some(host) = cx.try_global::<Host>() {
        for d in &host.docks {
            // (the glass's corner radius is in device px: it follows the monitor's scale AND the island's size)
            let unit = if d.id.is_home() { env.unit() } else { host.scale_size_of(d).map_or(env.unit(), |(s, z)| rf_win::dock::size::unit(s, z)) };
            let side_unit = host.scale_side_size_of(d).map_or(unit, |(s, z)| rf_win::dock::size::unit(s, z));
            for p in &d.placed {
                let u = if p.kind == Kind::Middle { unit } else { side_unit };
                p.glass.borrow_mut().sync(env.dark, u, backdrop::now_ms());
            }
        }
    }
    if old.is_some_and(|o| o.dark != env.dark) {
        // a Store app can have one icon for the dark theme and one for the light: the icons kept so far are the other theme's
        super::icons::forget_all_shared();
        crate::shell::switcher::forget_icons();
        for (_, middle) in middle_islands(cx) {
            middle.update(cx, |m, cx| m.theme_changed(cx));
        }
    }
    if changed {
        cx.refresh_windows();
        super::band_backdrop::refresh(cx);
    }
}

/// Reserved screen band thickness (device px): at least tall enough for the middle island's band, and also tall enough for independently
/// enlarged side islands so maximized windows never overlap them.
pub fn band_thickness_for(unit: f32, side_unit: f32, vertical: bool, thin: bool) -> i32 {
    super::size_pref::band_thickness_for(unit, side_unit, vertical, thin)
}

/// The band the home dock reserves is a desktop toolbar on the primary monitor (or, with Explorer's taskbar hidden by us, the primary
/// monitor's work area), and the bands of the docks on the other monitors follow it (`apply_secondary_bands`).
pub(super) fn apply_reserve(cx: &mut App) {
    apply_home_reserve(cx);
    apply_secondary_bands(cx);
}

/// Tells the band each secondary dock needs to both keepers of those monitors' work areas: while our hide of Explorer's taskbar is in
/// force the work area of such a monitor is the monitor less its dock's band, restored like the primary's on every way out
/// (`rf_shellguard::tbwork`); while the taskbar is shown the dock keeps a toolbar of its own there
/// (`rf_win::dock::system::set_other_bands`), so a maximised window on that monitor stops above the dock as on the primary one (issue
/// 2191). With one monitor, or the switch off, the list is empty and nothing is sent that was not sent before (a lock and a comparison).
pub(super) fn apply_secondary_bands(cx: &mut App) {
    let list: Vec<(String, i32)> = {
        let Some(host) = cx.try_global::<Host>() else { return };
        {
            host.docks
                .iter()
                .filter_map(|d| {
                    let name = d.name.clone()?;
                    if !host.prefs.reserves_on(Some(&name)) {
                        return None;
                    }
                    let (scale, size) = host.scale_size_of(d)?;
                    let unit = rf_win::dock::size::unit(scale, size);
                    let side_unit = host.scale_side_size_of(d).map_or(unit, |(s, z)| rf_win::dock::size::unit(s, z));
                    Some((name, band_thickness_for(unit, side_unit, host.prefs.position.is_vertical(), super::thin::band_is_thin_on(d.id, cx))))
                })
                .collect()
        }
    };
    if let Some(host) = host_mut(cx) {
        // (remembered: the work area follows the word a moment later, and the islands are placed from it)
        for d in &mut host.docks {
            if let Some(name) = &d.name {
                match list.iter().find(|(n, _)| n == name) {
                    Some((_, band)) => monitors::remember_band(&mut d.told_bands, *band),
                    None => d.told_bands.clear(),
                }
            }
        }
    }
    // Explorer's toolbar list on those monitors keeps the room while its taskbar is shown (the host sets no work area then), the
    // guard's controller while our hide of it is in force (the toolbar registrations are given back, see rf_win::dock::system).
    rf_win::dock::system::set_other_bands(list.clone());
    crate::shell::taskbar_hide::other_bands_changed(list, cx);
    // (with no shell the host keeps these monitors' work areas itself)
    crate::shell::live::layout_changed(cx);
}

fn apply_home_reserve(cx: &mut App) {
    let Some(host) = cx.try_global::<Host>() else { return };
    let Some(system) = host.system.as_ref() else { return };
    let band = if host.prefs.reserves() {
        // the band is the dock's own height and margins: it follows the size (and any enlarged side islands) too
        let (unit, side_unit) = host.area().map_or((1.0, 1.0), |(m, _)| {
            (
                rf_win::dock::size::unit(m.scale(), fitted_factor(&host.prefs, &m, true)),
                rf_win::dock::size::unit(m.scale(), fitted_side_factor(&host.prefs, &m, true)),
            )
        });
        // (the thin band while the thin dock's setting is on, whatever the windows do: see thin.rs)
        let thickness = band_thickness_for(unit, side_unit, host.prefs.position.is_vertical(), super::thin::band_is_thin(cx));
        system.reserve_on(Some(thickness), host.prefs.position);
        Some(thickness)
    } else {
        system.reserve_on(None, host.prefs.position);
        None
    };
    // with Explorer's taskbar hidden by us the host sets the work area itself, from this band (see shell::taskbar_hide)
    crate::shell::taskbar_hide::band_changed(band, cx);
    // (and with no shell at all: see shell::live)
    crate::shell::live::layout_changed(cx);
}

fn on_system_event(ev: SystemEvent, cx: &mut App) {
    match ev {
        SystemEvent::LayoutChanged => {
            let scale = cx.try_global::<Host>().and_then(|h| h.area()).map_or(1.0, |(m, _)| m.scale());
            let scale_changed = cx.try_global::<Env>().is_none_or(|e| (e.scale - scale).abs() > 0.001);
            publish_env(scale, cx);
            if scale_changed {
                // the reserved band is in device px
                apply_reserve(cx);
                // and so are the icons: they were asked for at the old scale's pixels (kept on show until the new arrive)
                if let Some(middle) = cx.try_global::<Host>().and_then(|h| h.home().middle.clone()) {
                    middle.update(cx, |v, cx| v.size_changed(cx));
                }
            }
            // the other monitors' docks: opened for a monitor that came, closed for one that went, placed again for one that changed
            let moved = sync_docks(cx);
            // the islands move; a panel that is open would be left where they were - the panel of a dock that moved, that is: a change of
            // another monitor does not move the island a panel on this monitor grew from
            let home_moved = host_mut(cx).is_none_or(|h| {
                let now = rf_win::dock::primary_monitor();
                std::mem::replace(&mut h.last_primary, now) != now
            });
            if panel_is_hit(active(cx), home_moved, &moved) {
                super::panel::close(rf_win::dock::panel::CloseCause::LayoutChanged, cx);
            }
            // the tray strip's room is a quarter of the new work area
            super::tray_strip::layout_changed(cx);
            request_layout(cx);
            // the desktop's windows follow the monitors, once they have been quiet (see shell::cover)
            crate::shell::cover::layout_changed(cx);
            // the work areas the host sets itself with no shell follow the bands and the monitors (see shell::live)
            crate::shell::live::layout_changed(cx);
        }
        SystemEvent::ThemeChanged => {
            let scale = cx.try_global::<Env>().map_or(1.0, |e| e.scale);
            publish_env(scale, cx);
        }
        SystemEvent::WallpaperSet => crate::shell::cover::wallpaper_set(cx),
        SystemEvent::Fullscreen(on) => {
            // Windows says a full-screen program is in front again while a panel or a menu of the dock is open over it (the click
            // that opened the tray handed the game the foreground back): the dock stays for a moment, and the look at the moment's end
            // ([`end_peek`]) keeps it as long as something of it is open, then hides it (issue 4790)
            let hold = on && ours_open(cx);
            if let Some(host) = host_mut(cx)
                && let Some(d) = host.dock_mut(MonId::HOME)
            {
                if hold {
                    d.peek_until = Some(Instant::now() + PEEK_FOR);
                }
                d.fullscreen = hidden_for_fullscreen(on, d.peek_until, Instant::now());
            }
            if hold {
                look_at_peek_end(MonId::HOME, cx);
            }
            apply_visibility(MonId::HOME, cx);
            look_for_fullscreen(cx);
        }
        SystemEvent::FullscreenHint => {
            look_for_fullscreen(cx);
        }
        SystemEvent::WindowChangedMonitor => super::task_feed::window_changed_monitor(),
        SystemEvent::ShellChanged(mode) => crate::shell::live::on_shell_changed(mode, cx),
        SystemEvent::TimeChanged => {
            for right in right_islands(cx) {
                right.update(cx, |v, cx| v.refresh_clock(cx));
            }
        }
        SystemEvent::DisplayWake => recover_glass_after_wake(cx),
    }
}

/// Delay before one follow-up backdrop glass retry after a display wake, covering monitors whose DisplayPort/HDMI link finishes
/// training slightly after `GUID_CONSOLE_DISPLAY_STATE` reports on (#4729).
const WAKE_RETRY_DELAY: Duration = Duration::from_secs(3);

/// Recovers dock island glass and the merged backdrop bar after a display wakes from power-off, system resume, or topology change.
fn recover_glass_after_wake(cx: &mut App) {
    let Some(wake_gen) = host_mut(cx).map(|h| {
        h.wake_gen = h.wake_gen.wrapping_add(1);
        h.wake_gen
    }) else {
        return;
    };
    let now = backdrop::now_ms();
    let mut recovered = false;
    if let Some(host) = cx.try_global::<Host>() {
        for p in host.docks.iter().flat_map(|d| &d.placed) {
            recovered |= p.glass.borrow_mut().recover_after_wake(now);
        }
    }
    if recovered {
        crate::shell::cover::refresh_dock_windows(cx);
        wake_glass_poll(cx);
    }
    on_message_loop(cx, || {
        let _ = rf_win::dock::band_backdrop::recover_after_wake();
    });
    super::band_backdrop::refresh(cx);
    cx.spawn(async move |cx| {
        cx.background_executor().timer(WAKE_RETRY_DELAY).await;
        cx.update(|cx| {
            if cx.try_global::<Host>().is_none_or(|h| h.wake_gen != wake_gen) {
                return;
            }
            if rf_win::dock::band_backdrop::needs_wake_retry() {
                on_message_loop(cx, || {
                    let _ = rf_win::dock::band_backdrop::recover_after_wake();
                });
                super::band_backdrop::refresh(cx);
            }
        });
    })
    .detach();
}

// ---------------------------------------------------------------- the other monitors' docks

/// Brings the list of secondary docks in line with the monitors and the switch (`rf_win::dock::monitors::reconcile` decides what to do;
/// this does it). Closes first, so a monitor that went does not keep a window while the next is built.
///
/// Costs, by case: the switch off and no secondary dock: nothing (no list is read). The switch on (the default) and one monitor: one read
/// of the list for each display-change message of the system, and no timer. A second monitor: the 2 s look of the system window too.
///
/// Returns the docks whose monitor changed under them (placed again), so that a panel open on one of them is put away.
fn sync_docks(cx: &mut App) -> Vec<MonId> {
    sync_docks_inner(cx, false)
}

/// `sync_docks` with the dock's edge just changed: every secondary dock is refreshed from the monitors as they are now and
/// forgets the bands it was told at the old edge, even when its monitor reads the same as before. Without this a position
/// change laid the other monitors' docks out from the geometry and the told bands of the old edge (the home dock reads its
/// work area fresh, the others do not), so they followed only at the next system look.
fn sync_docks_at_new_edge(cx: &mut App) {
    sync_docks_inner(cx, true);
}

fn sync_docks_inner(cx: &mut App, force_refresh: bool) -> Vec<MonId> {
    let Some(host) = cx.try_global::<Host>() else { return Vec::new() };
    let switch = host.prefs.all_monitors;
    let have_any = host.has_secondary();
    if !switch && !have_any {
        // today's single dock: no list of monitors is read at all
        rf_win::dock::system::watch_all_monitors(false);
        return Vec::new();
    }
    let displays = if switch { monitors::displays() } else { Vec::new() };
    // (the 2 s look at the other monitors runs only while there is one to look at; a monitor that is plugged in is the system's message)
    rf_win::dock::system::watch_all_monitors(monitors::watch_ticks(switch, have_any, &displays));
    let current: Vec<(String, MonitorInfo)> = host.docks.iter().filter_map(|d| d.name.clone().map(|n| (n, d.monitor))).collect();
    let mut changes = monitors::reconcile(&current, &displays, switch);
    if force_refresh {
        // (every secondary dock still wanted: its cached monitor is the old edge's world again, told bands included)
        let mut seen: Vec<String> = changes.iter().filter_map(|c| match c { Change::Close(n) | Change::Refresh(n) | Change::Open(n) => Some(n.clone()), }).collect();
        for (name, _) in &current {
            if displays.iter().any(|d| &d.name == name) && !seen.contains(name) {
                changes.push(Change::Refresh(name.clone()));
                seen.push(name.clone());
            }
        }
        if let Some(host) = host_mut(cx) {
            for d in &mut host.docks {
                d.told_bands.clear();
            }
        }
    }
    if changes.is_empty() {
        return Vec::new();
    }
    let mut moved = Vec::new();
    for change in changes {
        match change {
            Change::Close(name) => close_dock(&name, cx),
            Change::Refresh(name) => {
                let Some(d) = displays.iter().find(|d| d.name == name) else { continue };
                let mut dpi_changed = false;
                let mut middle = None;
                let mut id = None;
                if let Some(dock) = host_mut(cx).and_then(|h| h.docks.iter_mut().find(|k| k.name.as_deref() == Some(&name))) {
                    dpi_changed = dock.monitor.dpi != d.info.dpi;
                    dock.monitor = d.info;
                    middle = dock.middle.clone();
                    id = Some(dock.id);
                }
                if let Some(id) = id {
                    moved.push(id);
                    // (the glass's corner radius is in device px: it follows the monitor's new scale at once, not at the next theme event)
                    resync_glass_of(id, cx);
                }
                if dpi_changed && let Some(middle) = middle {
                    middle.update(cx, |v, cx| v.size_changed(cx));
                }
            }
            Change::Open(name) => {
                if let Some(d) = displays.iter().find(|d| d.name == name) {
                    open_dock(d, cx);
                }
            }
        }
    }
    sync_secondary_watch(cx);
    sync_autohide(cx);
    super::thin::docks_changed(cx);
    // the bands of the docks on the other monitors: one more, one fewer, or another scale
    apply_secondary_bands(cx);
    // the middle islands show the apps their monitor's rule asks for: the set of docks changed
    refresh_apps(cx);
    // (and a pin given to one screen stands on the main dock while that screen has no dock of its own: which dock holds it is
    // worked out again for the docks there are now)
    if let Some(home) = middle_island_on(MonId::HOME, cx) {
        home.update(cx, |m, cx| m.docks_changed(cx));
    }
    super::corners::refresh(cx);
    super::gaps::refresh(cx);
    super::band_backdrop::refresh(cx);
    moved
}

/// Tells the glass of each island of one dock the dock unit it has now (the monitor's scale times the dock's size) and the tone.
fn resync_glass_of(id: MonId, cx: &mut App) {
    let dark = cx.try_global::<Env>().is_some_and(|e| e.dark);
    let Some(host) = cx.try_global::<Host>() else { return };
    let Some(dock) = host.dock(id) else { return };
    let Some((scale, size)) = host.scale_size_of(dock) else { return };
    let unit = rf_win::dock::size::unit(scale, size);
    let side_unit = host.scale_side_size_of(dock).map_or(unit, |(s, z)| rf_win::dock::size::unit(s, z));
    for p in &dock.placed {
        let u = if p.kind == Kind::Middle { unit } else { side_unit };
        p.glass.borrow_mut().sync(dark, u, backdrop::now_ms());
    }
}

/// Whether a layout change puts away the panel that is open on `panel_on`: the home dock's panel when the primary monitor changed, any
/// other dock's when that dock's monitor did. (A change of one monitor does not move the islands of another.)
fn panel_is_hit(panel_on: MonId, home_moved: bool, moved: &[MonId]) -> bool {
    if panel_on.is_home() { home_moved } else { moved.contains(&panel_on) }
}

/// Opens the dock of a secondary monitor: its three windows, placed from the first layout, with the glass started.
fn open_dock(d: &monitors::Display, cx: &mut App) {
    let Some(host) = cx.try_global::<Host>() else { return };
    let id = MonId(host.next_id);
    let lines = super::right::clock_lines(super::right::clock_seconds_on(cx), cx);
    let widths = Widths { left: plan::left_width_secondary(Search::Field), middle: plan::middle_width_at_rest(2, 0), right: plan::right_width_secondary(plan::clock_width(&lines), true) };
    let mut dock = Dock {
        id,
        name: Some(d.name.clone()),
        monitor: d.info,
        placed: Vec::new(),
        left: None,
        middle: None,
        right: None,
        widths,
        low_saving: 0.0,
        geo: None,
        content: Content { primary: false, search: Search::Field, bell: true },
        left_pins: 0,
        fullscreen: rf_win::dock::fullscreen::on_monitor(d.info.rect),
        parked: Vec::new(),
        visibility_gen: Rc::new(Cell::new(0)),
        home_pending: Rc::new(Cell::new(false)),
        fullscreen_since: None,
        peek_until: None,
        tucked: false,
        slide_gen: 0,
        sliding: false,
        slide_each: Vec::new(),
        inside_at: None,
        edge_since: None,
        live_middle_glass: None,
        right_shift: (0, 0),
        lead_shift: 0,
        slide_offset: (0, 0),
        region: None,
        side_drop: 0,
        told_bands: Vec::new(),
    };
    dock.content = host.content_of(&dock);
    // (the islands are as wide as their content says: the search as a button on a narrow monitor, no bell when it has gone)
    let vertical = host.prefs.position.is_vertical();
    dock.widths.left = plan::left_length(false, dock.content.search, vertical, host.prefs.merge_left, None, None);
    dock.widths.right = plan::secondary_lengths(vertical, dock.content.search, plan::clock_width(&lines), dock.content.bell).1;
    let Some(geo) = host.compute_geo(&dock) else { return };
    let scale = d.info.scale();
    dock.geo = Some(geo);
    // A secondary dock that got only some of its windows would stay that way.
    if !make_islands(&mut dock, &geo, scale, &lines, "", false, cx) || dock.placed.len() < if geo.merged { 2 } else { 3 } {
        log::error!("dock: the islands could not be opened on {}", d.name);
        close_windows(&mut dock, cx);
        reopen_later(cx);
        return;
    }
    REOPEN_TRIES.store(0, std::sync::atomic::Ordering::Relaxed);
    log::info!("dock: a dock on {} ({}x{} at {} %)", d.name, d.info.rect.width(), d.info.rect.height(), d.info.dpi * 100 / 96);
    let setup = setup_jobs(&dock, &geo, cx.try_global::<Host>().is_some_and(|h| h.prefs.desktop_only));
    if let Some(h) = host_mut(cx) {
        h.next_id += 1;
        h.docks.push(dock);
    }
    let dark = cx.try_global::<Env>().is_some_and(|e| e.dark);
    on_message_loop(cx, move || start_windows(setup, dark));
    wake_glass_poll(cx);
    cx.refresh_windows();
}

/// The new tries made since a dock last opened (see `monitors::reopen_delay_ms`).
static REOPEN_TRIES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// A dock could not be opened (the graphics device is away while a display driver is updated): the docks are brought in line with the
/// monitors again a little later, a few times.
fn reopen_later(cx: &mut App) {
    let attempt = REOPEN_TRIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let Some(ms) = monitors::reopen_delay_ms(attempt) else {
        log::error!("dock: giving up on the dock that could not be opened, until the monitors change");
        return;
    };
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_millis(ms)).await;
        cx.update(|cx| {
            sync_docks(cx);
        });
    })
    .detach();
}

/// Closes the dock of a monitor that went (or that became the primary one, or whose switch went off): the dock leaves the list FIRST, then
/// its glass is taken off and its windows are closed, so nothing that runs in between finds a half-closed dock.
fn close_dock(name: &str, cx: &mut App) {
    let Some(host) = host_mut(cx) else { return };
    let Some(ix) = host.docks.iter().position(|d| d.name.as_deref() == Some(name)) else { return };
    if ix == 0 {
        return;
    }
    // a panel that stands above it goes with it - first, while the dock is still there for the panel to put its glass back on; a panel
    // on another monitor's dock is not this dock's business
    let id = host.docks[ix].id;
    if host.active == id {
        super::panel::close(rf_win::dock::panel::CloseCause::LayoutChanged, cx);
    }
    let Some(host) = host_mut(cx) else { return };
    let Some(ix) = host.docks.iter().position(|d| d.id == id) else { return };
    let mut dock = host.docks.remove(ix);
    if host.active == dock.id {
        host.active = MonId::HOME;
    }
    log::info!("dock: the dock on {name} is closed");
    close_windows(&mut dock, cx);
}

fn close_windows(dock: &mut Dock, cx: &mut App) {
    next_gen(&dock.visibility_gen);
    dock.home_pending.set(false);
    for p in dock.placed.drain(..) {
        p.glass.borrow_mut().release();
        let _ = p.handle.update(cx, |_, window, _| window.remove_window());
    }
}

/// The first styling, placing, region and glass of a dock's windows (the windows exist but are still being set up): one entry for each,
/// and the glass to start.
struct Setup {
    job: Job,
    glass: Rc<RefCell<IslandGlass>>,
    unit: f32,
    /// Whether the window is shown once it stands in its place ([`stands_on_screen`]).
    show: bool,
}

/// Whether the windows of a dock that is just made are shown.
///
/// The islands are MADE hidden and shown by [`start_windows`]. They were made shown, which had two faults on a second monitor
/// (SentaiBrad, on #6478): GPUI, told the main monitor, put a window whose place is on another one in the middle of the main monitor
/// first, where the three islands flashed one after the other; and a dock opened beside a full-screen video is marked as hidden from
/// its start, so nothing hid the windows that were on the video all the same. With desktop only (`desktop_only`) no island is ever shown.
fn stands_on_screen(desktop_only: bool, fullscreen: bool, tucked: bool) -> bool {
    !desktop_only && !fullscreen && !tucked
}

fn setup_jobs(dock: &Dock, geo: &Geo, desktop_only: bool) -> Vec<Setup> {
    let show = stands_on_screen(desktop_only, dock.fullscreen, dock.tucked);
    dock.placed
        .iter()
        .map(|p| {
            let pl = geo.placement(p.kind);
            let unit = if p.kind == Kind::Middle { geo.unit } else { geo.side_unit };
            p.glass.borrow_mut().set_shape(pl.glass_in_window());
            Setup { job: Job { hwnd: p.hwnd, window: pl.window, parts: Some(rest_parts(&pl, unit)) }, glass: p.glass.clone(), unit, show }
        })
        .collect()
}

/// Styles, places and gives a region to the windows, shows them (cloaked while HyperGlass attaches so they never flash plain),
/// then starts their glass (which needs a visible window). Called from the message loop (#3394).
fn start_windows(setup: Vec<Setup>, dark: bool) {
    let now = backdrop::now_ms();
    for s in &setup {
        if let Err(e) = island::make_island(s.job.hwnd) {
            log::warn!("dock: island style: {e:#}");
        }
        island::place(s.job.hwnd, s.job.window);
        if let Some(parts) = &s.job.parts {
            hit::set_region(s.job.hwnd, parts);
        }
        if s.show {
            // Cloak before showing so the plain fallback fill never paints on screen or into
            // Desktop Duplication before HyperGlass attaches and presents its first frame (#3394).
            s.glass.borrow_mut().begin_opening_cloak(s.job.hwnd, s.show, now);
            island::set_visible(s.job.hwnd, true);
        }
    }
    for s in &setup {
        s.glass.borrow_mut().start(s.job.hwnd, dark, s.unit, now);
    }
}

/// Opens the three windows of a dock. The home dock gets the weather source; a secondary one has no weather. False when no island could
/// be opened.
fn make_islands(dock: &mut Dock, geo: &Geo, scale: f32, lines: &rf_win::dock::clock::ClockLines, city: &str, locate: bool, cx: &mut App) -> bool {
    let mon = dock.id;
    let content = dock.content;
    let display = cx.primary_display().map(|d| d.id());
    let (middle_glass, right_glass) = (Rc::new(RefCell::new(IslandGlass::new())), Rc::new(RefCell::new(IslandGlass::new())));
    let left_glass = if geo.merged { middle_glass.clone() } else { Rc::new(RefCell::new(IslandGlass::new())) };
    let left = cx.new(|cx| LeftIsland::new(left_glass.clone(), mon, city, locate, content, cx));
    if geo.merged {
        dock.left = Some(left);
    } else if let Some(placed) = open_left_window(mon, geo, left_glass, left.clone(), cx) {
        dock.placed.push(placed);
        dock.left = Some(left);
    }
    let mg = middle_glass.clone();
    let middle = open_island(geo.placements.middle.window, scale, display, mon, Kind::Middle, false, move |_, cx| cx.new(|cx| MiddleIsland::new(mg, mon, cx)), cx);
    let (rg, right_lines) = (right_glass.clone(), lines.clone());
    let right = open_island(geo.placements.right.window, scale, display, mon, Kind::Right, true, move |_, cx| cx.new(|cx| RightIsland::new(rg, mon, right_lines, content, cx)), cx);
    if let Some((handle, hwnd, entity)) = middle {
        dock.placed.push(Placed { kind: Kind::Middle, handle, hwnd, glass: middle_glass });
        dock.middle = Some(entity);
    }
    if let Some((handle, hwnd, entity)) = right {
        dock.placed.push(Placed { kind: Kind::Right, handle, hwnd, glass: right_glass });
        dock.right = Some(entity);
    }
    !dock.placed.is_empty()
}

fn open_left_window(mon: MonId, geo: &Geo, glass: Rc<RefCell<IslandGlass>>, view: Entity<LeftIsland>, cx: &mut App) -> Option<Placed> {
    let display = cx.primary_display().map(|d| d.id());
    let (handle, hwnd, _) = open_island(geo.placements.left.window, geo.scale, display, mon, Kind::Left, true, move |_, _| view, cx)?;
    Some(Placed { kind: Kind::Left, handle, hwnd, glass })
}

/// Only the leading row changes windows (issue 1939); keep its weather and pins, and leave the right and app windows alone.
fn rehost_left(cx: &mut App) {
    super::panel::leading_layout_changed(cx);
    let Some(host) = cx.try_global::<Host>() else { return };
    let merged = host.prefs.merge_left;
    let edge = host.prefs.position;
    let jobs: Vec<_> = host.docks.iter()
        .filter(|d| d.geo.is_some_and(|g| g.merged != merged))
        .filter_map(|d| Some((d.id, host.compute_geo_for(d, merged)?, d.left.clone()?)))
        .collect();
    let dark = cx.try_global::<Env>().is_some_and(|e| e.dark);
    let mut setup = Vec::new();
    for (mon, geo, view) in jobs {
        if geo.merged {
            let Some(dock) = host_mut(cx).and_then(|h| h.dock_mut(mon)) else { continue };
            let Some(glass) = dock.placed_of(Kind::Middle).map(|p| p.glass.clone()) else { continue };
            dock.geo = Some(geo);
            let old = dock.placed.iter().position(|p| p.kind == Kind::Left).map(|ix| dock.placed.remove(ix));
            view.update(cx, |v, cx| v.rehost(glass, cx));
            if let Some(p) = old {
                cx.spawn(async move |cx| {
                    island::set_visible(p.hwnd, false);
                    p.glass.borrow_mut().release();
                    cx.update(|cx| {
                        let _ = p.handle.update(cx, |_, window, _| window.remove_window());
                    });
                }).detach();
            }
        } else {
            let glass = Rc::new(RefCell::new(IslandGlass::new()));
            let show = cx.try_global::<Host>().and_then(|h| Some((h.dock(mon)?, h.prefs.desktop_only))).is_some_and(|(d, desktop_only)| stands_on_screen(desktop_only, d.fullscreen, d.tucked));
            let Some(placed) = open_left_window(mon, &geo, glass.clone(), view.clone(), cx) else { continue };
            let pl = geo.placements.left;
            glass.borrow_mut().set_shape(pl.glass_in_window());
            // (a dock parked for a full-screen program keeps its new island parked too, and shown past the screens with the
            // others: a window shown for the first time off the screens never needs hiding and showing again — issue 3200)
            let parked = host_mut(cx).and_then(|h| h.dock_mut(mon)).is_some_and(|d| !d.parked.is_empty());
            let at = if parked { parked_rect(pl.window, edge) } else { pl.window };
            setup.push(Setup { job: Job { hwnd: placed.hwnd, window: at, parts: Some(rest_parts(&pl, geo.side_unit)) }, glass: glass.clone(), unit: geo.side_unit, show: show || parked });
            if let Some(dock) = host_mut(cx).and_then(|h| h.dock_mut(mon)) {
                dock.geo = Some(geo);
                dock.placed.push(placed);
            }
            view.update(cx, |v, cx| v.rehost(glass, cx));
        }
    }
    let has_setup = !setup.is_empty();
    on_message_loop(cx, move || start_windows(setup, dark));
    if has_setup {
        wake_glass_poll(cx);
    }
    request_layout(cx);
    apply_opaque(cx);
    let ids: Vec<_> = cx.try_global::<Host>().map(|h| h.docks.iter().map(|d| d.id).collect()).unwrap_or_default();
    for mon in ids {
        apply_visibility(mon, cx);
    }
}

/// The middle islands show the apps their monitor's rule asks for: look at the windows again (after the rule, or the set of docks,
/// changed).
fn refresh_apps(cx: &mut App) {
    for (_, middle) in middle_islands(cx) {
        middle.update(cx, |v, cx| v.refresh(cx));
    }
}

/// A full-screen program on a secondary monitor hides that monitor's dock only. The home dock's is the system watcher's; this looks at the
/// others, twice a second, only while there is a secondary dock.
fn sync_secondary_watch(cx: &mut App) {
    let Some(host) = cx.try_global::<Host>() else { return };
    let want = host.has_secondary();
    if want == host.secondary_watch.is_some() {
        return;
    }
    if !want {
        if let Some(h) = host_mut(cx) {
            h.secondary_watch = None;
        }
        return;
    }
    let task = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(SECONDARY_FULLSCREEN_EVERY).await;
            let alive = cx.update(look_for_fullscreen);
            if !alive {
                break;
            }
        }
    });
    if let Some(h) = host_mut(cx) {
        h.secondary_watch = Some(task);
    }
}

/// How long a dock that was brought up over a full-screen program stays up whatever is in front: within this time the Start panel
/// has taken the keyboard, and from then on the window in front is ours and no full-screen program's.
const PEEK_FOR: Duration = Duration::from_millis(1500);

/// Whether a dock is hidden for a full-screen program: when one is in front (`told`), unless the dock was just brought up over it
/// for the Start panel (`peek_until` still ahead of `now`).
/// Auto-hide: how long the pointer may be away from the dock before it goes down, unless the setting says otherwise
/// (`Settings::dock_autohide_delay`).
const AUTOHIDE_AFTER: Duration = Duration::from_millis(900);
/// Auto-hide: how often the pointer is looked at (only while the setting is on).
const AUTOHIDE_EVERY: Duration = Duration::from_millis(80);

/// The key of `monitor`'s screen in `Settings::dock_autohide_shown_on`.
pub(super) fn screen_key(mon: MonId, cx: &App) -> Option<String> {
    let dock = cx.try_global::<Host>()?.dock(mon)?;
    Some(dock.name.clone().unwrap_or_else(|| MAIN_SCREEN.to_string()))
}

const MAIN_SCREEN: &str = "main";

/// Auto-hide (Settings > Dock, issue 112): the watch runs only while the setting is on. Turned on, the docks stay up until the pointer
/// has been away from them for [`AUTOHIDE_AFTER`]; turned off, every dock comes back up.
fn sync_autohide(cx: &mut App) {
    let Some(host) = cx.try_global::<Host>() else { return };
    // a screen just set to "always shown" brings its dock back up
    let back: Vec<MonId> = host.docks.iter().filter(|d| d.tucked && !host.prefs.hides_on(d.name.as_deref())).map(|d| d.id).collect();
    if let Some(h) = host_mut(cx) {
        for d in h.docks.iter_mut().filter(|d| back.contains(&d.id)) {
            d.tucked = false;
            d.inside_at = None;
            d.edge_since = None;
        }
    }
    for id in back {
        apply_visibility(id, cx);
    }
    let Some(host) = cx.try_global::<Host>() else { return };
    let want = host.prefs.autohide;
    if want == host.autohide_watch.is_some() {
        return;
    }
    if !want {
        let tucked: Vec<MonId> = host.docks.iter().filter(|d| d.tucked).map(|d| d.id).collect();
        if let Some(h) = host_mut(cx) {
            h.autohide_watch = None;
            for d in &mut h.docks {
                d.tucked = false;
                d.inside_at = None;
                d.edge_since = None;
            }
        }
        for id in tucked {
            apply_visibility(id, cx);
        }
        return;
    }
    let now = Instant::now();
    if let Some(h) = host_mut(cx) {
        for d in &mut h.docks {
            d.inside_at = Some(now);
        }
    }
    let task = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(AUTOHIDE_EVERY).await;
            if !cx.update(autohide_step) {
                break;
            }
        }
    });
    if let Some(h) = host_mut(cx) {
        h.autohide_watch = Some(task);
    }
}

/// What auto-hide does with one dock: `Some(true)` puts it away, `Some(false)` brings it up, `None` leaves it as it is. `at_edge`: the
/// pointer touches its monitor's bottom edge; `near`: the pointer is over the dock's band; `kept`: a panel, the app menu or a preview of
/// this dock is open, or HyperSearch on its monitor (`Settings::dock_autohide_search`); `covered`: a window lies where the dock
/// stands (always true unless the dock hides only for windows, `Settings::dock_autohide_windows`: then it stays up while nothing covers
/// it and comes back when the last window there goes); `away_since`: since when the pointer has been away from it.
fn autohide_decision(tucked: bool, at_edge: bool, near: bool, kept: bool, covered: bool, away_since: Instant, now: Instant, after: Duration) -> Option<bool> {
    if tucked {
        return (at_edge || kept || !covered).then_some(false);
    }
    if near || kept || !covered {
        return None;
    }
    (now.duration_since(away_since) >= after).then_some(true)
}

/// Whether [`autohide_decision`] depends on `covered` at all: the windows are not walked through for an answer nobody uses (issue 8303).
fn cover_matters(tucked: bool, near: bool, kept: bool) -> bool {
    !kept && (tucked || !near)
}

/// Auto-hide's slide (`Settings::dock_autohide_slide`): how long going away takes, how long the spring that brings the dock up runs
/// (seconds), how far behind the lead island the other two move, and how often the windows move when the display's refresh cannot
/// be waited for (see `slide_tuck`).
const HIDE_FOR: f32 = 0.30;
const SHOW_FOR: f32 = rf_ui::tokens::motion::REVEAL.as_secs_f32();
const STAGGER: f32 = 0.04;
const SLIDE_FRAME: Duration = Duration::from_millis(15);
/// A wait for the display's refresh that returns faster than this did not wait for one (as `rf_glass` counts it).
const INSTANT_FLUSH: Duration = Duration::from_micros(500);

/// Each island window of `dock` with the rectangle it stands at when it is up (device px, from the last layout).
fn island_windows(dock: &Dock) -> Vec<(isize, Rect)> {
    let Some(geo) = dock.geo else { return Vec::new() };
    dock.placed
        .iter()
        .map(|p| {
            let r = geo.placement(p.kind).window;
            let r = if p.kind == Kind::Right && dock.right_shift != (0, 0) { shift_rect(r, dock.right_shift) } else { r };
            (p.hwnd, r)
        })
        .collect()
}

/// How far a slide has moved the islands at `p` (0 up, 1 away), device px: at 1 all of them are past the screen's edge. Along
/// the inward normal of the dock's edge: down for the bottom, right for the right, up for the top, left for the left.
/// A `p` a little below 0 puts them a little above their places (the rise before going, the spring's swing past its place coming up).
fn slide_offset(edge: DockEdge, screen: Rect, wins: &[(isize, Rect)], p: f32) -> (i32, i32) {
    let far = wins
        .iter()
        .map(|(_, r)| match edge {
            DockEdge::Bottom => screen.bottom - r.top,
            DockEdge::Top => r.bottom - screen.top,
            DockEdge::Right => screen.right - r.left,
            DockEdge::Left => r.right - screen.left,
        })
        .max()
        .unwrap_or(0)
        .max(0);
    let d = (far as f32 * p.clamp(-0.2, 1.0)).round() as i32;
    match edge {
        DockEdge::Bottom => (0, d),
        DockEdge::Top => (0, -d),
        DockEdge::Right => (d, 0),
        DockEdge::Left => (-d, 0),
    }
}

/// Whether sliding all the way would put an island on another monitor (`others`): past this dock's edge there is no void to
/// slide into where monitors are stacked (or side by side) — the islands would travel across the neighbour's screen, and
/// coming up they would start out standing on it. Then the dock goes at once instead (see `slide_tuck`).
fn slide_enters_other(edge: DockEdge, screen: Rect, wins: &[(isize, Rect)], others: &[Rect]) -> bool {
    let (dx, dy) = slide_offset(edge, screen, wins, 1.0);
    wins.iter().any(|(_, r)| {
        let moved = Rect::new(r.left + dx, r.top + dy, r.right + dx, r.bottom + dy);
        others.iter().any(|o| moved.left < o.right && moved.right > o.left && moved.top < o.bottom && moved.bottom > o.top)
    })
}

/// Where an island is `t` seconds into a slide that began with it at `from` (0 up, 1 away). The user asked for it to move like a
/// real thing (2026-12-20). Going away it first rises a little, the way something heavy is lifted before it drops, then falls ever
/// faster over the edge (a "back" ease-in: the rise is under 4 % of the way). Coming up it arrives on a spring ([`spring`]) that
/// does not swing past its place: the user tried a swing on the way in and wanted it only on the way out.
fn slide_at(down: bool, from: f32, t: f32) -> f32 {
    if t <= 0.0 {
        return from;
    }
    if down {
        let u = (t / HIDE_FOR).min(1.0);
        from + (1.0 - from) * (2.0 * u * u * u - u * u)
    } else {
        from * spring(t)
    }
}

/// A critically damped spring that starts at 1, already moving toward 0, and comes to rest at 0 without going past it (closed form,
/// so a frame that comes late takes the spring where it really is): most of the way in 150 ms, and at `SHOW_FOR` what is left is under
/// 1 % of the way, which the slide puts at 0.
fn spring(t: f32) -> f32 {
    rf_ui::motion::reveal_remaining(t, true)
}

/// How long after the slide begins an island starts: the middle island leads the dock up and the side islands follow; going away
/// the sides go first and the middle last. The three then move as a wave, not as one block.
fn slide_delay(down: bool, kind: Kind) -> f32 {
    if (kind == Kind::Middle) != down { 0.0 } else { STAGGER }
}

/// Auto-hide puts `mon`'s dock away or brings it up by sliding its islands over the screen's edge (Pa.One1 on Discord, 2026-12-05:
/// a fast slide instead of the islands vanishing). Only with `Settings::dock_autohide_slide`, and only while no full-screen program
/// hides the dock anyway; otherwise, and when there is no layout yet, the islands go at once as before — and on a monitor
/// with another past its edge, where the slide would cross the neighbour's screen (`slide_enters_other`). `tucked` is already set.
/// The windows are moved from the message loop, frame by frame; a later slide, or any show or hide at once ([`apply_visibility`]),
/// stops this one.
fn slide_tuck(mon: MonId, cx: &mut App) {
    // (its own switch alone decides, not `animations()`: with the Dock's performance mode or Windows' animation effects off the
    // slide played up to 1.3.3 and was asked for by turning it on, #5701)
    let on = cx.try_global::<Settings>().is_some_and(|s| s.dock_autohide_slide);
    // (the slide's own clock runs at the chosen speed; one that changes meanwhile counts from the next slide on)
    let speed = f32::from(super::plan::animation_speed(cx.try_global::<Settings>())) / 100.0;
    let active = cx.try_global::<Host>().map(|h| h.active_dock().id);
    let Some(host) = host_mut(cx) else { return };
    let edge = host.prefs.position;
    // (the islands on one bar go as one block too: they would slide out of the bar one after the other)
    let unified = host.prefs.unified || host.prefs.bar_slides();
    let screen = host.dock(mon).map(|d| host.area_of(d).map_or(d.monitor.rect, |(m, _)| m.rect));
    let wins = host.dock(mon).map(island_windows).unwrap_or_default();
    // Past this monitor's edge may be another monitor's screen: there the islands would stand on the neighbour for the
    // slide's length, so the dock goes at once, as without the slide.
    let others: Vec<Rect> = if on { monitors::displays().iter().map(|d| d.info.rect).filter(|r| Some(*r) != screen).collect() } else { Vec::new() };
    let blocked = on && screen.is_some_and(|s| slide_enters_other(edge, s, &wins, &others));
    let Some(dock) = host.dock_mut(mon) else { return };
    let (Some(screen), true, false, false, false) = (screen, on, wins.is_empty(), dock.fullscreen, blocked) else {
        apply_visibility(mon, cx);
        return;
    };
    let down = dock.tucked;
    // (a slide the other way under way: this one takes each island over where it is)
    let start = if down { 0.0 } else { 1.0 };
    let from: Vec<(isize, f32)> = wins
        .iter()
        .map(|(h, _)| (*h, if dock.sliding { dock.slide_each.iter().find(|(w, _)| w == h).map_or(start, |(_, p)| *p) } else { start }))
        .collect();
    let delays: Vec<(isize, f32)> = dock.placed.iter().map(|p| (p.hwnd, if unified { 0.0 } else { slide_delay(down, p.kind) })).collect();
    let began = Instant::now();
    dock.slide_gen = dock.slide_gen.wrapping_add(1);
    dock.sliding = true;
    let this_slide = dock.slide_gen;
    let init_p = from.first().map_or(start, |(_, p)| *p);
    dock.slide_offset = if unified { slide_offset(edge, screen, &wins, init_p) } else { (0, 0) };
    if !down {
        // (up: the windows wait past the edge, or where the slide down left them, and are shown there, then come in)
        let at: Vec<(isize, Rect)> = wins
            .iter()
            .map(|(h, r)| {
                let p = from.iter().find(|(w, _)| w == h).map_or(start, |(_, p)| *p);
                let (dx, dy) = slide_offset(edge, screen, &wins, p);
                (*h, Rect::new(r.left + dx, r.top + dy, r.right + dx, r.bottom + dy))
            })
            .collect();
        on_message_loop(cx, move || {
            for (h, r) in at {
                island::place(h, r);
                island::set_visible(h, true);
            }
        });
        notify_right_island(mon, cx);
    } else if active == Some(mon) {
        // a panel above a sliding island would float on its own
        super::panel::close(rf_win::dock::panel::CloseCause::FullScreen, cx);
    }
    // (the islands leave their places: the gaps between them go until the slide is over)
    super::gaps::refresh(cx);
    // (a dock that is away cannot grow under the pointer: nobody looks at the cursor for it, issue 8303)
    super::thin::sync_poller(cx);
    // (where the bar stands at rest, for the frames of the slide)
    let bar_rest = backdrop_inputs(cx).and_then(|all| all.into_iter().find(|i| i.mon == mon)).filter(|i| !i.unified).map(|i| {
        let by = host_mut(cx).and_then(|h| h.dock(mon).map(|d| bar_offset(edge, d.slide_offset))).unwrap_or((0, 0));
        (i.band.left - by.0, i.band.top - by.1)
    });
    // The one bar follows the dock: one that always stands slides with it, another goes as the dock tucks away and stands again as the
    // dock comes up.
    super::band_backdrop::refresh(cx);
    // (the minimize targets follow the dock's away state at once, slide or no slide (issue 2759))
    let middle = host_mut(cx).and_then(|h| h.dock_mut(mon)).and_then(|d| d.middle.take());
    if let Some(middle) = middle {
        middle.update(cx, |v, cx| v.visibility_changed(cx));
        if let Some(h) = host_mut(cx)
            && let Some(d) = h.dock_mut(mon)
        {
            d.middle = Some(middle);
        }
    }
    cx.spawn(async move |cx| {
        loop {
            // One step per refresh of the display (`DwmFlush` on a worker thread): a 15 ms timer, which Windows rounds to its own
            // 15.6 ms tick, gave at most 64 uneven steps a second, and the slide stuttered on a 120 Hz screen while the magnification
            // was smooth (cheyckit on Discord, 2026-12-13). The timer stays for when the wait does not wait.
            let waited = cx.background_spawn(async {
                let at = Instant::now();
                rf_win::dock::band_backdrop::wait_vsync();
                at.elapsed()
            })
            .await;
            if waited < INSTANT_FLUSH {
                cx.background_executor().timer(SLIDE_FRAME).await;
            }
            let t = began.elapsed().as_secs_f32() * speed;
            let going = cx.update(|cx| {
                let Some(host) = host_mut(cx) else { return false };
                let bar_now = host.prefs.bar_slides();
                let unified_now = host.prefs.unified || bar_now;
                let use_glass_pill = host.prefs.unified && !host.effective_plain() && crate::settings::glass_available();
                let Some(dock) = host.dock_mut(mon) else { return false };
                if dock.slide_gen != this_slide {
                    return false;
                }
                // (the places are read again each frame: a new layout during the slide is followed)
                let wins = island_windows(dock);
                let done = t >= (if down { HIDE_FOR } else { SHOW_FOR }) + if unified_now { 0.0 } else { STAGGER };
                if done {
                    dock.sliding = false;
                }
                let each: Vec<(isize, f32)> = wins
                    .iter()
                    .map(|(h, _)| {
                        let p0 = from.iter().find(|(w, _)| w == h).map_or(start, |(_, p)| *p);
                        let late = delays.iter().find(|(w, _)| w == h).map_or(0.0, |(_, d)| *d);
                        (*h, if done { 1.0 - start } else { slide_at(down, p0, t - late) })
                    })
                    .collect();
                let to: Vec<(isize, Rect, Rect)> = wins
                    .iter()
                    .map(|(h, r)| {
                        let p = each.iter().find(|(w, _)| w == h).map_or(0.0, |(_, p)| *p);
                        let (dx, dy) = slide_offset(edge, screen, &wins, p);
                        (*h, *r, Rect::new(r.left + dx, r.top + dy, r.right + dx, r.bottom + dy))
                    })
                    .collect();
                let pill_pos = if use_glass_pill && !done {
                    let p = each.first().map_or(0.0, |(_, p)| *p);
                    let (dx, dy) = slide_offset(edge, screen, &wins, p);
                    dock.slide_offset = (dx, dy);
                    let right_g = dock.geo.map(|g| {
                        let r = lowered_on(g.glass(Kind::Right), dock.side_drop, edge);
                        if dock.right_shift != (0, 0) { shift_rect(r, dock.right_shift) } else { r }
                    });
                    let mid_g = dock.live_middle_glass.or_else(|| dock.geo.map(|g| g.glass(Kind::Middle)));
                    rf_win::dock::band_backdrop::union_rects(&[mid_g, right_g].into_iter().flatten().collect::<Vec<_>>())
                        .map(|r| (r.left + dx, r.top + dy))
                } else if bar_now && !done {
                    let p = each.first().map_or(0.0, |(_, p)| *p);
                    dock.slide_offset = slide_offset(edge, screen, &wins, p);
                    None
                } else {
                    dock.slide_offset = (0, 0);
                    None
                };
                dock.slide_each = each;
                let bar_pos = bar_rest.filter(|_| bar_now && !done).map(|(x, y)| {
                    let by = bar_offset(edge, dock.slide_offset);
                    (x + by.0, y + by.1)
                });
                let hide_glasses: Vec<Rc<RefCell<IslandGlass>>> = if done && down { dock.placed.iter().map(|p| p.glass.clone()).collect() } else { Vec::new() };
                on_message_loop(cx, move || {
                    for (h, r, moved) in to {
                        if done && down {
                            // away: hidden, and put back at its place for whatever shows it next
                            island::set_visible(h, false);
                            island::place(h, r);
                        } else {
                            island::place(h, moved);
                        }
                    }
                    for g in hide_glasses {
                        g.borrow_mut().end_opening_cloak();
                    }
                    if let Some((px, py)) = pill_pos.or(bar_pos) {
                        rf_win::dock::band_backdrop::move_monitor_pos(mon.0, px, py);
                    }
                });
                if done {
                    super::corners::refresh(cx);
                    super::gaps::refresh(cx);
                    if use_glass_pill || bar_now {
                        super::band_backdrop::refresh(cx);
                    }
                }
                !done
            });
            if !going {
                break;
            }
        }
    })
    .detach();
}

/// Whether the pointer has stayed at the screen's edge long enough to bring a hidden dock up: `since` is when it got there (`None`:
/// it is not there now). A pointer that only passes the edge on its way to the buttons at the bottom of a window leaves it before
/// `wait` is over, and the dock stays down; with no wait it comes up at once, as it always did.
fn edge_held(since: Option<Instant>, now: Instant, wait: Duration) -> bool {
    since.is_some_and(|t| now.duration_since(t) >= wait)
}

/// The pointer's place on the screen in device px.
fn cursor_px() -> Option<(i32, i32)> {
    let mut p = windows::Win32::Foundation::POINT::default();
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) }.ok()?;
    Some((p.x, p.y))
}

/// Whether the pointer is over a dock's band or close above it (`r`: its monitor, `at`: the pointer, both along the dock's edge).
fn over_band(r: Rect, at: (i32, i32), band: i32) -> bool {
    at.0 >= r.left && at.0 < r.right && at.1 < r.bottom && at.1 >= r.bottom - band - 16
}

/// One look at the pointer for auto-hide (see [`autohide_decision`]). False when the watch is to stop.
fn autohide_step(cx: &mut App) -> bool {
    let Some(host) = cx.try_global::<Host>() else { return false };
    if !host.prefs.autohide {
        return false;
    }
    let Some((x, y)) = cursor_px() else { return true };
    let active = host.active_dock().id;
    let busy = super::panel::is_open(cx)
        || super::app_menu::is_open(cx)
        || super::island_menu::is_open(cx)
        || super::sys_menu::is_open(cx)
        || super::hover_preview::is_shown(cx);
    let wanting = rf_win::dock::attention::any_wanting();
    let for_windows = cx.try_global::<Settings>().is_some_and(|s| s.dock_autohide_windows);
    // (looked for only while the setting is on: issue 5321)
    let with_search = cx.try_global::<Settings>().is_some_and(|s| s.dock_autohide_search);
    let search = if with_search { rf_win::dock::searchmark::open_at() } else { None };
    let after = cx.try_global::<Settings>().map_or(AUTOHIDE_AFTER, |s| Duration::from_millis(u64::from(s.dock_autohide_delay) * 100));
    let reveal_after = Duration::from_millis(cx.try_global::<Settings>().map_or(0, |s| s.dock_reveal_delay as u64 * 10));
    let edge = host.prefs.position;
    let (px, py) = logical_point((x, y), edge);
    let mut cover_areas: Vec<Vec<Rect>> = Vec::new();
    // (the last two: whether the dock counts as covered before the windows are looked at, and whether something keeps it up)
    let looks: Vec<(MonId, rf_win::dock::layout::Rect, i32, bool, bool)> = host
        .docks
        .iter()
        .filter(|d| host.prefs.hides_on(d.name.as_deref()))
        .map(|d| {
            let unit = host.scale_size_of(d).map_or(1.0, |(s, z)| rf_win::dock::size::unit(s, z));
            let side_unit = host.scale_side_size_of(d).map_or(unit, |(s, z)| rf_win::dock::size::unit(s, z));
            let rect = host.area_of(d).map_or(d.monitor.rect, |(m, _)| m.rect);
            // (where the islands' glass stands when they are up: a window there covers the dock.
            // Only the glass counts, not the whole placement window: the halo margin around the glass
            // is transparent and lets the pointer through, so a window merely touching it must not hide the dock.
            // A dock without geometry counts as not covered: it must not tuck itself, let alone all docks.)
            // (only the dock of the monitor the search is on comes up with it)
            let searching = search.is_some_and(|(x, y)| x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom);
            let kept = (busy && d.id == active) || wanting || searching;
            let band = band_thickness_for(unit, side_unit, edge.is_vertical(), false);
            let near = over_band(layout::edge_axes(rect, edge), (px, py), band);
            if for_windows {
                cover_areas.push(match &d.geo {
                    Some(g) if cover_matters(d.tucked, near, kept) => [g.islands.left, g.islands.middle, g.islands.right][g.merged as usize..].to_vec(),
                    _ => Vec::new(),
                });
            }
            (d.id, rect, band, !for_windows, kept)
        })
        .collect();
    // (with hiding not only for windows, no window is looked for and every dock counts as covered below)
    let windows = if for_windows { rf_win::dock::covered::windows_over(&cover_areas) } else { Vec::new() };
    // Each dock answers for its own monitor: with hiding only for windows a window over one dock
    // tucks that dock alone and the dock on the next monitor stays up while nothing covers it
    // (issue 4667). Without that setting every dock already counts as covered above.
    let now = Instant::now();
    let mut changed = Vec::new();
    let Some(h) = host_mut(cx) else { return false };
    for (ix, (id, r, band, always, kept)) in looks.into_iter().enumerate() {
        let window = windows.get(ix).copied().unwrap_or(false);
        let covered = always || window;
        let Some(d) = h.docks.iter_mut().find(|d| d.id == id) else { continue };
        let r = layout::edge_axes(r, edge);
        let (x, y) = (px, py);
        let in_x = x >= r.left && x < r.right;
        // (the inward coordinate must still be inside this monitor: on stacked monitors a bare
        // `y >= bottom - band` also matches every point of the next monitor below, so the upper
        // dock would think the pointer is at its own edge while the user works underneath it)
        let in_y = y < r.bottom;
        let (at_edge, near) = (in_x && in_y && y >= r.bottom - 2, over_band(r, (x, y), band));
        // Only the pointer is made to wait: the Start panel opened by the Windows key (`kept`) still brings the dock up at once.
        d.edge_since = if at_edge { Some(d.edge_since.unwrap_or(now)) } else { None };
        let at_edge = edge_held(d.edge_since, now, reveal_after);
        if !d.tucked && (near || kept) {
            d.inside_at = Some(now);
        }
        match autohide_decision(d.tucked, at_edge, near, kept, covered, *d.inside_at.get_or_insert(now), now, after) {
            Some(down) => {
                d.tucked = down;
                d.inside_at = Some(now);
                changed.push(id);
            }
            None => {}
        }
    }
    for id in changed {
        slide_tuck(id, cx);
    }
    true
}

fn wake_glass_poll(cx: &mut App) {
    cx.spawn(async move |cx| {
        for _ in 0..75 {
            cx.background_executor().timer(Duration::from_millis(16)).await;
            let keep_going = cx.update(|cx| {
                let Some(host) = cx.try_global::<Host>() else { return false };
                let now = backdrop::now_ms();
                let mut changed = false;
                let mut all_settled = true;
                for p in host.docks.iter().flat_map(|d| &d.placed) {
                    let mut g = p.glass.borrow_mut();
                    changed |= g.tick(now);
                    all_settled &= g.settled();
                }
                if changed {
                    crate::shell::cover::refresh_dock_windows(cx);
                }
                !all_settled
            });
            if !keep_going {
                break;
            }
        }
    })
    .detach();
}

/// The "solid background" switch changed (issue 113): every island's glass goes away or comes back, and the islands paint again.
/// The glass changes first and the windows are asked to paint after it, so `frame_palette` never paints the stale opposite state
/// (PR 1423); both from a task of the message loop, as every glass call here is made (see the module docs: letting go of the glass
/// engine and attaching it again restyle the window, and inside an update of the app GPUI could not take the messages that brings).
fn apply_opaque(cx: &mut App) {
    let Some((on, hide, zoomed)) = cx.try_global::<Host>().map(|h| {
        (h.effective_plain(), h.prefs.hide_maximized, h.docks.iter().any(|d| super::thin::is_zoomed_on(d.id, cx)))
    }) else {
        return;
    };
    set_plain(cx, on || (hide && zoomed));
}

/// The islands go plain (no glass) while the bar's "hide when maximized" switch is on and a window is maximized: opaque, like the
/// taskbar in TranslucentTB's normal mode, and glass again in the background. Called whenever that state may have changed.
pub(super) fn sync_plain(cx: &mut App) {
    let Some((opaque, hide, zoomed)) = cx.try_global::<Host>().map(|h| {
        (h.effective_plain(), h.prefs.hide_maximized, h.docks.iter().any(|d| super::thin::is_zoomed_on(d.id, cx)))
    }) else {
        return;
    };
    let on = opaque || (hide && zoomed);
    if super::look::plain() == on {
        return;
    }
    set_plain(cx, on);
}

/// Watches for active incoming remote-desktop sessions (#1046) only while the Dock uses HyperGlass. When a remote session
/// connects and HyperGlass hides windows from screen capture (`WDA_EXCLUDEFROMCAPTURE`), the Dock switches temporarily to its
/// solid fill so it stays visible in the stream, and restores HyperGlass once the session disconnects.
fn sync_remote_watch(cx: &mut App) {
    let Some((want, running, was_remote_plain)) = cx.try_global::<Host>().map(|h| {
        (
            !h.prefs.desktop_only && !h.prefs.effective_plain() && crate::settings::glass_available(),
            h.remote_watch.is_some(),
            h.remote_plain,
        )
    }) else {
        return;
    };
    if !want {
        if running || was_remote_plain {
            if let Some(h) = host_mut(cx) {
                h.remote_watch = None;
                h.remote_plain = false;
            }
            if was_remote_plain {
                sync_plain(cx);
                super::band_backdrop::on_settings(cx);
                if cx.try_global::<Host>().is_some_and(|h| h.prefs.unified) {
                    request_layout(cx);
                }
            }
        }
        return;
    }
    if running {
        return;
    }
    let task = cx.spawn(async move |cx| {
        let mut guard = rf_win::dock::remote_session::RemoteCaptureGuard::new();
        let mut first = true;
        loop {
            if !first {
                cx.background_executor().timer(REMOTE_WATCH_EVERY).await;
            }
            first = false;
            let (next_guard, force_plain) = cx
                .background_executor()
                .spawn(async move {
                    let on = rf_win::dock::remote_session::poll(&mut guard);
                    (guard, on)
                })
                .await;
            guard = next_guard;
            let alive = cx.update(|cx| {
                let Some(h) = host_mut(cx) else { return false };
                if h.prefs.desktop_only || h.prefs.effective_plain() || !crate::settings::glass_available() {
                    return false;
                }
                if h.remote_plain != force_plain {
                    h.remote_plain = force_plain;
                    if force_plain {
                        log::info!("dock: remote desktop session active while glass hides from capture; switching to solid fill");
                    } else {
                        log::info!("dock: remote desktop session ended; restoring glass");
                    }
                    sync_plain(cx);
                    super::band_backdrop::on_settings(cx);
                    if cx.try_global::<Host>().is_some_and(|h| h.prefs.unified) {
                        request_layout(cx);
                    }
                }
                true
            });
            if !alive {
                break;
            }
        }
    });
    if let Some(h) = host_mut(cx) {
        h.remote_watch = Some(task);
    }
}

/// The graphics card stopped keeping up with HyperGlass, or the glass is to be tried again: the islands follow.
pub(super) fn sync_slow_card(cx: &mut App) {
    let slow = crate::settings::glass_card_slow();
    let Some(h) = host_mut(cx) else { return };
    if std::mem::replace(&mut h.slow_plain, slow) == slow {
        return;
    }
    sync_plain(cx);
    sync_remote_watch(cx);
    super::band_backdrop::on_settings(cx);
    if cx.try_global::<Host>().is_some_and(|h| h.prefs.unified) {
        request_layout(cx);
    }
}

/// Turns every island's glass off (plain) or back on; the windows paint again afterwards.
fn set_plain(cx: &mut App, on: bool) {
    let Some(host) = cx.try_global::<Host>() else { return };
    super::look::set_plain(on);
    let glasses: Vec<Rc<RefCell<IslandGlass>>> = host.docks.iter().flat_map(|d| d.placed.iter().map(|p| p.glass.clone())).collect();
    cx.spawn(async move |cx| {
        for g in glasses {
            g.borrow_mut().set_plain(on);
        }
        let _ = cx.update(|cx| {
            crate::shell::cover::refresh_dock_windows(cx);
            super::band_backdrop::refresh(cx);
            if !on {
                wake_glass_poll(cx);
            }
        });
    })
    .detach();
}

/// The "dock opacity" slider changed: every island's glass tint and fallback fill follow the override (`None` = shipped defaults, with
/// `0%` suppressing the glass shape), and the islands paint again. Runs the glass update from a message-loop task and repaints at
/// the end of that task (like [`apply_opaque`]) so `frame_palette` never paints the stale state.
fn apply_opacity(cx: &mut App) {
    let Some(host) = cx.try_global::<Host>() else { return };
    let op = host.prefs.opacity;
    let plain = host.prefs.opaque;
    super::look::set_opacity(op);
    rf_win::glass::set_tint_opacity_override(op.map(|v| f32::from(v) / 100.0));
    let glasses: Vec<Rc<RefCell<IslandGlass>>> = host.docks.iter().flat_map(|d| d.placed.iter().map(|p| p.glass.clone())).collect();
    cx.spawn(async move |cx| {
        let mut leaving_zero = false;
        for g in glasses {
            let mut g = g.borrow_mut();
            leaving_zero |= g.opacity_zero() && op != Some(0);
            g.set_opacity_zero(op == Some(0));
        }
        let _ = cx.update(|cx| {
            crate::shell::cover::refresh_dock_windows(cx);
            if !plain && leaving_zero {
                wake_glass_poll(cx);
            }
        });
    })
    .detach();
}

/// Whether a dock brought up over a full-screen program stays up a while longer at the end of its moment: the pointer is on one of
/// its islands (with a few px of slack, as a hand rests there), or a menu or preview of the dock is open. Pure.
fn keep_peek(pointer: Option<(i32, i32)>, islands: Option<&layout::Islands>, ours_open: bool) -> bool {
    const SLACK: i32 = 8;
    if ours_open {
        return true;
    }
    let (Some((x, y)), Some(i)) = (pointer, islands) else { return false };
    [i.left, i.middle, i.right]
        .iter()
        .any(|r| r.right > r.left && x >= r.left - SLACK && x < r.right + SLACK && y >= r.top - SLACK && y < r.bottom + SLACK)
}

/// Whether a slide under way goes on when the dock's visibility is applied again: one that takes the dock away (auto-hide tucked it,
/// and a slide's direction is the dock's `tucked` when it began, a change of which starts a new slide) ends with the islands hidden. Pure.
fn slide_ends_hidden(sliding: bool, tucked: bool) -> bool {
    sliding && tucked
}

/// Something of the dock is open: a panel (Start, the tray, the control centre, the calendar...), an app's or an island's menu, a
/// window preview. Over a full-screen program that keeps the dock up ([`end_peek`], the `Fullscreen` event): the panels were missing
/// here, and opening the tray or Start over a borderless game took the dock and the panel down at once (issue 4790).
fn ours_open(cx: &App) -> bool {
    super::panel::is_open(cx) || super::app_menu::is_open(cx) || super::island_menu::is_open(cx) || super::sys_menu::is_open(cx) || super::hover_preview::is_shown(cx)
}

fn hidden_for_fullscreen(told: bool, peek_until: Option<Instant>, now: Instant) -> bool {
    told && !peek_until.is_some_and(|until| now < until)
}

/// The Windows key over a full-screen program (a game): the active monitor's dock comes back up, so that the Start panel has its
/// island to sit above and grow from. 
///
/// Until now our panels never opened over a full-screen program, and the keyboard layer left the Windows key to Windows there. Now
/// the tap is ours there too, and this is the other half: the dock counts as not hidden for a moment ([`PEEK_FOR`]). In that time the
/// Start panel takes the keyboard, the window in front is then ours, and Windows itself says that no full-screen program is in front
/// any more. When the panel closes and the program has the keyboard again, the dock hides as always. Should the panel never get the
/// keyboard, the look at the end of the moment hides the dock again.
pub fn peek_over_fullscreen(cx: &mut App) {
    let Some(host) = host_mut(cx) else { return };
    let id = host.active;
    let Some(d) = host.dock_mut(id) else { return };
    d.fullscreen = false;
    d.peek_until = Some(Instant::now() + PEEK_FOR);
    apply_visibility(id, cx);
    look_at_peek_end(id, cx);
}

fn look_at_peek_end(id: MonId, cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.background_executor().timer(PEEK_FOR + Duration::from_millis(60)).await;
        cx.update(|cx| end_peek(id, cx));
    })
    .detach();
}

/// The moment of [`peek_over_fullscreen`] is over: when a full-screen program is in front on that monitor after all (the panel was
/// closed again at once, or never took the keyboard), the dock goes down again.
fn end_peek(id: MonId, cx: &mut App) {
    let now = Instant::now();
    let Some(host) = host_mut(cx) else { return };
    let Some(d) = host.dock_mut(id) else { return };
    // (a later tap began a moment of its own: its own look ends it)
    if d.peek_until.is_none_or(|until| now < until) {
        return;
    }
    // A window of ours in front (the Start panel the tap opened, a menu of it): the moment goes on, and the look comes again later.
    // The look itself does not see our panel (it skips our windows) and found the game behind it at the screen's middle: the dock
    // went down 1.5 s after the tap and took the open Start panel with it ("in a game I press Start, it opens, then closes by itself").
    // (not a window of ours that covers the screen itself: a full-screen DirectLook hides the dock as any program does)
    let rect = d.monitor.rect;
    if rf_win::dock::fullscreen::foreground().is_some_and(|f| f.own && !f.rect.covers(&rect)) {
        d.peek_until = Some(now + PEEK_FOR);
        look_at_peek_end(id, cx);
        return;
    }
    // The pointer on the dock, or a menu or preview of it open: the moment goes on too. A click on the dock leaves the game in front
    // (the dock never takes the keyboard), so the look above found the game and the dock went down half a second after the click,
    // under the pointer, before its windows could be seen (the user, 2026-12-20: "in a game I press Win, point at the dock to see an
    // app's windows; I click the dock and it closes by itself half a second later").
    let islands = d.geo.as_ref().map(|g| g.islands);
    if keep_peek(cursor_px(), islands.as_ref(), ours_open(cx)) {
        let Some(host) = host_mut(cx) else { return };
        let Some(d) = host.dock_mut(id) else { return };
        d.peek_until = Some(now + PEEK_FOR);
        look_at_peek_end(id, cx);
        return;
    }
    let Some(host) = host_mut(cx) else { return };
    let Some(d) = host.dock_mut(id) else { return };
    d.peek_until = None;
    let on = rf_win::dock::fullscreen::on_monitor(d.monitor.rect);
    if on != d.fullscreen {
        d.fullscreen = on;
        apply_visibility(id, cx);
    }
}

/// One look at the window in front, for every secondary monitor. False: the dock is gone.
fn look_for_fullscreen(cx: &mut App) -> bool {
    let Some(host) = cx.try_global::<Host>() else { return false };
    if !host.has_secondary() {
        return true;
    }
    let now = Instant::now();
    let verdicts: Vec<(MonId, bool)> =
        host.docks.iter().filter(|d| !d.id.is_home()).map(|d| (d.id, hidden_for_fullscreen(rf_win::dock::fullscreen::on_monitor(d.monitor.rect), d.peek_until, now))).collect();
    let mut changed = Vec::new();
    let mut again = false;
    if let Some(h) = host_mut(cx) {
        for (id, on) in verdicts {
            let Some(d) = h.dock_mut(id) else { continue };
            let seen_before = d.fullscreen_since.is_some();
            let on = settled_fullscreen(on, d.fullscreen, &mut d.fullscreen_since, now);
            if !seen_before && !on && d.fullscreen_since.is_some() {
                again = true;
                if log::log_enabled!(log::Level::Info) {
                    log::info!("dock: full screen for now on {}: {}", d.name.as_deref().unwrap_or("the main monitor"), rf_win::dock::fullscreen::seen_on(d.monitor.rect));
                }
            }
            if d.fullscreen != on {
                d.fullscreen = on;
                changed.push(id);
            }
        }
    }
    for id in changed {
        apply_visibility(id, cx);
    }
    if again {
        // (the watch looks twice a second: a program that did come to stay is not kept waiting for its next turn)
        cx.spawn(async move |cx| {
            cx.background_executor().timer(FULLSCREEN_SETTLES + Duration::from_millis(10)).await;
            cx.update(look_for_fullscreen);
        })
        .detach();
    }
    true
}

/// Whether a secondary dock hides now: at once when it is hidden already, else only when the full-screen program seen on its monitor
/// has been there for [`FULLSCREEN_SETTLES`]. A look that finds none starts the wait over, and brings the dock back at once.
fn settled_fullscreen(seen: bool, hidden: bool, since: &mut Option<Instant>, now: Instant) -> bool {
    if !seen {
        *since = None;
        return false;
    }
    let first = *since.get_or_insert(now);
    hidden || now.duration_since(first) >= FULLSCREEN_SETTLES
}

// ---------------------------------------------------------------- the settings

/// The settings changed (a `reload` message, or the file's time changed): read them and apply what the dock acts on. The file is
/// read on a worker thread (a locked file is retried for a moment) and is never touched: this process only follows it.
fn reload(cx: &mut App) {
    cx.spawn(async move |cx| {
        // the stamp first: a write that lands while the file is being read shows up as a change at the next look
        let (stamp, fresh) = cx.background_executor().spawn(async { (file_stamp(), Settings::load_followed()) }).await;
        cx.update(|cx| {
            // this process replaces its settings with what it read: its baseline for saves moves to the same table (a slider's save must
            // not write back what another process set since)
            let fresh = fresh.map(|(settings, file)| {
                Settings::follow_file(file);
                settings
            });
            apply_reloaded(fresh, stamp, cx)
        });
    })
    .detach();
}

/// Whether a host that last read the Dock's switch as `was_on` stops now that it reads `now_on`: only when the switch went from on
/// to off under it.
///
/// WHY THE HOST LOOKS ITSELF (issue 18). The main app tells the host to stop over its pipe, and that word can fail to arrive: it
/// was lost nearly every time until the pipe's send learned to wait for a busy pipe, the main app may be gone, an older main app
/// may be the one that writes the file. A host that only obeys the message then stays for good, with the switch off and Windows'
/// taskbar hidden, and nothing short of Task Manager ends it. The settings file is what the switch IS, and the host reads it anyway
/// (told to, and every 5 s by itself): when it says off, the host goes.
/// A host that was STARTED with the switch off (by hand, `rustyfiles.exe --dock`, as the dock was tried before it had a switch) is
/// not stopped by a file that still says off: it stops once the switch has been on and goes off.
pub fn switch_stops(was_on: bool, now_on: bool) -> bool {
    was_on && !now_on
}

/// What a reload read: `None` is a file that could not be read or understood right now - the dock keeps what it has and looks again
/// when the file changes next.
fn apply_reloaded(fresh: Option<Settings>, stamp: Option<SystemTime>, cx: &mut App) {
    let fresh = fresh.map(|mut s| {
        super::parts::hold_on_as_shell(&mut s);
        s
    });
    let Some(fresh) = fresh else {
        if let Some(host) = host_mut(cx) {
            host.settings_stamp = stamp;
        }
        return;
    };
    // the switch first: a host that is switched off has nothing else to apply
    let was_on = host_mut(cx).map(|h| std::mem::replace(&mut h.switch_on, super::parts::host_wanted(&fresh)));
    if was_on.is_some_and(|was_on| switch_stops(was_on, super::parts::host_wanted(&fresh))) {
        log::info!("dock: the switch is off in the settings file; stopping");
        crate::shell::exits::log_exit(crate::shell::exits::Exit::SwitchOff, "");
        crate::shell::taskbar_hide::release_autohide_now();
        shutdown(cx);
        return;
    }
    let mut fresh = fresh;
    // (the compact tray: the strip is laid out again when the switch changed)
    super::tray_strip::apply_compact(fresh.dock_tray_compact, fresh.dock_tray_wide, fresh.dock_tray_two_rows, fresh.dock_tray_chevron_left, cx);
    // (the same for "show all tray icons": the strip has no cap then, and the island grows to the left as far as its icons need)
    super::tray_strip::apply_all_icons(fresh.dock_tray_all_icons, cx);
    // A size slider that is being dragged (or just was) is ahead of the file: the file may hold an earlier step of the same drag.
    let size_verdict = host_mut(cx).map(|h| h.live.file(Instant::now(), fresh.dock_size.permille()));
    if let Some(SizeFile::Keep { recheck }) = size_verdict
        && let Some(host) = cx.try_global::<Host>()
    {
        fresh.dock_size = host.prefs.size;
        if let Some(after) = recheck {
            // The file may hold the final value although the message that carried it was lost: look at it again once the hold is over.
            cx.spawn(async move |cx| {
                cx.background_executor().timer(after).await;
                cx.update(|cx| {
                    if let Some(host) = host_mut(cx) {
                        host.live.recheck_fired();
                    }
                    reload(cx);
                });
            })
            .detach();
        }
    }
    fresh.apply_side_effects();
    let new = Prefs::of(&fresh);
    rf_win::dock::attention::set_ignored(fresh.dock_ignore_attention);
    let icons = cx.try_global::<Settings>().map(|old| (crate::settings::icon_source_changed(old, &fresh), old.theme != fresh.theme));
    cx.set_global(fresh);
    // (the desktop's icons are drawn by this process, with pictures of its own)
    if let Some((source, theme)) = icons {
        crate::settings::follow_icon_source(source, theme, cx);
        if source {
            cx.refresh_windows();
        }
    }
    // The desktop follows the file manager's font, even while a dock panel has its own input theme.
    if super::parts::runs(cx.global::<Settings>(), super::parts::Part::Desktop) {
        crate::settings::refresh_interface_font(cx);
    }
    // the accent the user chose for rustyfiles is the dock's too: its colours are read again when it changed
    if let Some(env) = cx.try_global::<Env>()
        && env.accent != rf_win::accent::color()
    {
        let scale = env.scale;
        publish_env(scale, cx);
    }
    // the bell's badge follows its setting
    super::notif_state::sync(cx);
    // (read by every island's next look at its backdrop)
    super::backdrop::set_adaptive(cx.global::<Settings>().dock_adaptive_tone);
    sync_tone_watch(cx);
    // (the graphics card was chosen as the renderer: the glass does not rest any more)
    sync_slow_card(cx);
    sync_remote_watch(cx);
    // the published calendar's events follow its address (fetched again only when it changed)
    super::cal_feed::sync(&cx.global::<Settings>().dock_calendar_url);
    // (the previews' size is read when one opens)
    rf_win::dock::preview::set_size(cx.global::<Settings>().dock_preview_size.max(1) as f32 / 100.0);
    // (preview timing changes reach the running dock immediately)
    super::hover_preview::sync_delays(cx);
    let Some(host) = host_mut(cx) else { return };
    host.settings_stamp = stamp;
    let ch = changes(&host.prefs, &new);
    let popup_changed = host.prefs.popup_no_glass != new.popup_no_glass;
    // (no island watches the app's theme: the dock is drawn again when it follows the theme or just stopped)
    // (nor is the other monitors' size part of the home environment, whose change is what redraws the views)
    let repaint = host.prefs.app_theme
        || new.app_theme
        || host.prefs.text_color != new.text_color
        || host.prefs.active_accent != new.active_accent
        || host.prefs.weather_colors != new.weather_colors
        // (the search field on the island)
        || host.prefs.panel_corners != new.panel_corners
        || ch.font
        || host.prefs.other_same != new.other_same
        || host.prefs.other_size != new.other_size;
    let rehost = host.prefs.merge_left != new.merge_left;
    rf_win::dock::layout::set_radius(new.radius as f32);
    rf_win::dock::layout::set_edge_gap(new.edge_gap as f32);
    // (before the middle islands give their widths again: `ch.apps`)
    rf_win::dock::layout::set_icon_gap(new.icon_gap as f32);
    super::thin::set_window_titles(new.window_titles);
    super::task_feed::set_all_desktops(new.all_desktops);
    super::look::set_follows_app_theme(new.app_theme);
    super::look::set_popup_no_glass(new.popup_no_glass);
    super::look::set_text_color(new.text_color);
    host.prefs = new.clone();
    let left = host.home().left.clone();
    crate::settings::apply_window_theme(cx);
    if popup_changed {
        // (an open panel keeps the surface it opened with: it opens again with the new one)
        let cause = rf_win::dock::panel::CloseCause::LayoutChanged;
        super::panel::close(cause, cx);
        super::app_menu::close(cause, cx);
        super::island_menu::close(cause, cx);
    }
    if ch.position {
        // (the edge changed: the other monitors' docks are refreshed from the displays as they are now and the bands are
        // told again at the new edge BEFORE the layout below places anything; the layout's own band step repeats it
        // harmlessly, nothing is sent that was not sent before)
        sync_docks_at_new_edge(cx);
        apply_reserve(cx);
    }
    if rehost {
        rehost_left(cx);
    }
    if ch.size {
        // A size from the file: everything at once (what a drag does step by step and at its end).
        perform(size_live::FROM_FILE, cx);
    } else if size_verdict == Some(SizeFile::Take { settle: true }) {
        // the sizes agree but the end-of-drag work was never done (its timers were lost)
        perform(size_live::AT_REST, cx);
    }
    if (ch.reserve || ch.autohide) && !ch.size {
        apply_reserve(cx);
    }
    if ch.autohide {
        sync_autohide(cx);
    }
    if ch.opaque {
        apply_opaque(cx);
        super::band_backdrop::on_settings(cx);
        if cx.try_global::<Host>().is_some_and(|h| h.prefs.unified) {
            request_layout(cx);
        }
    }
    if ch.magnify {
        // The middle and left islands draw the new strength at once. Without this the last magnified frame stays on show while the
        // pointer moves with magnification off and no new frame is asked for (issue 2431).
        for (_, middle) in middle_islands(cx) {
            middle.update(cx, |_, cx| cx.notify());
        }
        for island in left_islands(cx) {
            island.update(cx, |_, cx| cx.notify());
        }
    }
    if ch.opacity {
        apply_opacity(cx);
    }
    if ch.city
        && let Some(left) = &left
    {
        left.update(cx, |v, cx| v.set_weather_source(&new.city, new.location, cx));
    }
    if ch.weather_unit
        && let Some(left) = &left
    {
        left.update(cx, |v, cx| v.set_weather_fahrenheit(new.fahrenheit, cx));
    }
    if ch.search {
        // every monitor's left island is drawn again and tells its new width
        super::plan::set_search_mode(new.search);
        super::plan::set_start_main_only(new.start_main_only);
        for island in left_islands(cx) {
            island.update(cx, |v, cx| v.search_setting_changed(cx));
        }
    }
    if ch.monitors {
        // the switch for a dock on every monitor: docks open or close now
        sync_docks(cx);
        request_layout(cx);
    } else if ch.apps {
        refresh_apps(cx);
    }
    if ch.app_icon {
        let wanted = new.app_icon.clone();
        cx.spawn(async move |cx| {
            cx.background_executor()
                .spawn(async move {
                    rf_win::dock::linkicon::set_own_app_icon(wanted.as_deref(), true);
                    rf_win::dock::linkicon::refresh_now();
                })
                .await;
            let _ = cx.update(refresh_apps);
        })
        .detach();
    }
    if ch.side_size && !ch.size {
        super::panel::close(rf_win::dock::panel::CloseCause::LayoutChanged, cx);
        super::tray_strip::layout_changed(cx);
        for island in left_islands(cx) {
            island.update(cx, |v, cx| v.search_setting_changed(cx));
        }
        for right in right_islands(cx) {
            right.update(cx, |v, cx| v.drives_changed(cx));
        }
        request_layout(cx);
        apply_reserve(cx);
        super::thin::task_changed();
        let ids: Vec<MonId> = cx.try_global::<Host>().map(|h| h.docks.iter().map(|d| d.id).collect()).unwrap_or_default();
        for id in ids {
            resync_glass_of(id, cx);
        }
    }
    if ch.side && !ch.side_size {
        // the side islands are as tall as the dock now, or as low as they were: the islands are placed again, and the windows are
        // looked at again (a window beside the middle island lies under a tall side island: `full_glass_span_on`)
        request_layout(cx);
        super::thin::task_changed();
        // (a new corner radius: every island's glass is given it)
        let ids: Vec<MonId> = cx.try_global::<Host>().map(|h| h.docks.iter().map(|d| d.id).collect()).unwrap_or_default();
        for id in ids {
            resync_glass_of(id, cx);
        }
    }
    if ch.unified {
        // the three islands are drawn as one Dock or back: the side islands stand in other places (a panel above one would be
        // left behind, as on every layout change)
        super::panel::close(rf_win::dock::panel::CloseCause::LayoutChanged, cx);
        for right in right_islands(cx) {
            right.update(cx, |_, cx| cx.notify());
        }
        request_layout(cx);
    }
    if ch.status {
        // the right island's own buttons have another order, or one was hidden or shown: its width and its picture follow
        for right in right_islands(cx) {
            right.update(cx, |v, cx| v.drives_changed(cx));
        }
    }
    // the clock's seconds, the network's speed, and the input-language poller (each island looks at the setting itself)
    for right in right_islands(cx) {
        right.update(cx, |v, cx| {
            v.clock_setting_changed(cx);
            v.network_speed_changed(cx);
            v.language_setting_changed(cx);
        });
    }
    if let Some(left) = host_mut(cx).and_then(|h| h.home().left.clone()) {
        left.update(cx, |v, cx| v.width_setting_changed(cx));
    }
    // The parts follow the one dock switch and their own values (`parts.rs`). The same order as at start-up, and its mirror on the way
    // out: Explorer's taskbar is hidden LAST (after the tray window and the keyboard hook that make up for it exist) and given back
    // FIRST (before they are taken down). The switch itself going off ends the dock process (`shutdown`); this is for a part whose own
    // value changed while the dock runs, or several parts at once ("Hepsini aç").
    let taskbar_first = crate::shell::taskbar_hide::goes_first(cx);
    if taskbar_first {
        crate::shell::taskbar_hide::on_settings(cx);
    }
    crate::shell::cover::on_settings(cx);
    crate::shell::keylayer::on_settings(cx);
    crate::shell::trayhost::on_settings(cx);
    if !taskbar_first {
        crate::shell::taskbar_hide::on_settings(cx);
    }
    if ch.desktop_only {
        // the islands go away or come back, the reserved band with them, and no panel floats where an island was
        if new.desktop_only {
            super::panel::close(rf_win::dock::panel::CloseCause::LayoutChanged, cx);
            super::app_menu::close(rf_win::dock::panel::CloseCause::LayoutChanged, cx);
            super::island_menu::close(rf_win::dock::panel::CloseCause::LayoutChanged, cx);
        }
        let ids: Vec<MonId> = cx.try_global::<Host>().map(|h| h.docks.iter().map(|d| d.id).collect()).unwrap_or_default();
        for id in ids {
            apply_visibility(id, cx);
        }
        apply_reserve(cx);
        if ch.monitors {
            sync_docks(cx);
        }
    }
    // the thin dock follows its switch (see thin.rs)
    super::thin::on_settings(cx);
    // the language at the caret follows its switch (see lang_hint.rs)
    super::lang_hint::on_settings(cx);
    // and Windows' banners are moved only while the Dock itself runs
    rf_win::dock::toastpos::set_enabled(!new.desktop_only);
    crate::shell::cover::refresh_dock_windows(cx);
    // (the taskbar's hide may just have been switched: the slow watch would see it too)
    super::corners::refresh(cx);
    super::gaps::on_settings(cx);
    super::bin_feed::on_settings(cx);
    super::band_backdrop::on_settings(cx);
    super::hyperisland::on_settings(cx);
    if repaint {
        cx.refresh_windows();
    }
}

/// Does the pieces of work a [`Redo`] lists, in the order `Redo::steps` gives them (so what the dock does while a slider is dragged,
/// when it rests and for a size from the file is the table in `size_live`, not a copy of it). Reads the size from `Host::prefs`.
///
/// * `Environment`: the environment the views read (the unit) and the glass's corner radius.
/// * `ClosePanels`: a panel that is open would stay where the islands were.
/// * `TrayStrip`: the strip's room.
/// * `Windows`: the windows' places and regions (every dock's).
/// * `ReservedBand`: the band the dock reserves (changing it resizes other programs' windows).
/// * `Icons`: asked for again at the new pixel size; the old pictures stay on show until the new ones come (a size change must not
///   leave the dock soft, nor flash letters).
fn perform(redo: Redo, cx: &mut App) {
    for step in redo.steps() {
        match step {
            Step::Environment => {
                let scale = cx.try_global::<Env>().map_or(1.0, |e| e.scale);
                publish_env(scale, cx);
            }
            Step::ClosePanels => super::panel::close(rf_win::dock::panel::CloseCause::LayoutChanged, cx),
            Step::TrayStrip => super::tray_strip::layout_changed(cx),
            Step::Windows => request_layout(cx),
            Step::ReservedBand => apply_reserve(cx),
            Step::Icons => {
                for (_, middle) in middle_islands(cx) {
                    middle.update(cx, |v, cx| v.size_changed(cx));
                }
            }
        }
    }
}

/// A size message of the Dock page's slider.
fn on_size_message(m: SizeMsg, cx: &mut App) {
    let out = match host_mut(cx) {
        Some(host) => host.live.message(Instant::now(), m),
        None => return,
    };
    run_size_out(out, cx);
}

/// Does what the pacing says and asks for the timer it wants.
fn run_size_out(out: size_live::Out, cx: &mut App) {
    for act in out.acts {
        if let Act::Layout(permille) = act
            && let Some(host) = host_mut(cx)
        {
            host.prefs.size = super::size_pref::DockSizePref::from_permille(permille);
        }
        perform(act.redo(), cx);
    }
    if let Some(wait) = out.wake {
        cx.spawn(async move |cx| {
            cx.background_executor().timer(wait).await;
            cx.update(|cx| {
                let next = match host_mut(cx) {
                    Some(host) => host.live.tick(Instant::now()),
                    None => return,
                };
                run_size_out(next, cx);
            });
        })
        .detach();
    }
}

fn file_stamp() -> Option<SystemTime> {
    crate::settings::path().and_then(|p| std::fs::metadata(p).ok()).and_then(|m| m.modified().ok())
}

/// Undoes everything the dock did and ends the process: the glass is taken off every island (the capture exclusion goes with it), the
/// windows are closed, the toolbar band is given back, then the app quits. Safe to call twice. Never saves the settings: this process
/// only ever reads them.
/// A `restart` message ended the host: `lib.rs` starts it again once the application loop has returned ([`restart_requested`]).
static RESTART: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The host's least age before it ends for a restart: the guard's `FAST_CRASH_MS` (3 s) and a second to spare.
const RESTART_NOT_BEFORE_MS: u64 = 4_000;

/// Whether this host ended for a `restart` message.
pub fn restart_requested() -> bool {
    RESTART.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn shutdown(cx: &mut App) {
    if !cx.has_global::<Host>() {
        return;
    }
    super::corners::stop(cx);
    super::gaps::stop(cx);
    super::bin_feed::stop(cx);
    super::band_backdrop::stop(cx);
    super::hyperisland::stop(cx);
    let mut host = cx.remove_global::<Host>();
    // the news the Settings page read about the parts goes with the dock
    super::parts_status::stop();
    // the keyboard hook goes first of all: from here on Windows' own Start and Alt+Tab are back
    crate::shell::keylayer::stop(cx);
    // Explorer's taskbar comes back before anything else is torn down
    crate::shell::taskbar_hide::stop(cx);
    // the media-key window goes, and a work area the host set itself is put back
    crate::shell::live::stop(cx);
    // the tray host's window goes next: Explorer's tray window is the first again and programs are asked to add their icons again
    crate::shell::trayhost::stop(cx);
    // the desktop cover goes next: its windows close and Explorer's desktop is simply visible again
    crate::shell::cover::stop(cx);
    super::thin::shutdown(cx);
    super::lang_hint::shutdown(cx);
    super::panel::shutdown(cx);
    island::set_topmost_suppressed(false);
    rf_win::dock::system::watch_all_monitors(false);
    host.secondary_watch = None;
    host.tone_watch = None;
    for dock in &mut host.docks {
        close_windows(dock, cx);
    }
    // (dropping the system object unregisters the toolbar and ends its window; it must not be dropped from its own callback, and
    // this is not)
    drop(host);
    log::info!("dock: stopped");
    cx.quit();
}

/// Opens one island window at the rectangle (device px). The window is a transparent pop-up that is not activated when shown; its
/// style, its exact place and its glass follow from the message loop (see the module docs).
#[allow(clippy::too_many_arguments)]
fn open_island<V: Render + 'static>(
    rect: Rect,
    scale: f32,
    display: Option<DisplayId>,
    mon: MonId,
    kind: Kind,
    framed: bool,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
    cx: &mut App,
) -> Option<(AnyWindowHandle, isize, Entity<V>)> {
    let (x, y, w, h) = plan::logical(rect, scale);
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(x), px(y)), size(px(w), px(h))))),
        // Allow compact/scaled islands (e.g. 50% side islands) to shrink below Windows' default SM_CXMINTRACK / SM_CYMINTRACK.
        window_min_size: Some(size(px(1.0), px(1.0))),
        display_id: display,
        titlebar: None,
        focus: false,
        // (shown by `start_windows`, in its place: see `stands_on_screen`)
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        // An island is never the active window, and GPUI draws such a window at 30 frames a second unless the pointer moves over
        // it: the island shrinking back from a panel closed by a click elsewhere ("Panels grow out of the islands") ran in steps
        // (issue 2119). The islands draw only when something on them changes, so this costs nothing while they rest.
        inactive_frame_interval: None,
        ..Default::default()
    };
    // the view the caller asked for; for a framed island it is the frame's child, not the window's root
    let inner: Rc<RefCell<Option<Entity<V>>>> = Rc::new(RefCell::new(None));
    let slot = inner.clone();
    let handle = match cx.open_window_sync(opts, move |window, cx| {
        let view = build(window, cx);
        *slot.borrow_mut() = Some(view.clone());
        cx.new(|_| Frame { inner: view, mon, kind, inset: framed })
    }) {
        Ok(h) => h,
        Err(e) => {
            log::error!("dock: cannot open an island: {e:#}");
            return None;
        }
    };
    let hwnd = handle.update(cx, |_, window, _| crate::look::window::hwnd_of(window)).ok()?;
    let entity = inner.borrow_mut().take()?;
    Some((handle.into(), hwnd, entity))
}

/// The dock process's start (called once, with the settings loaded, after the application is running).
pub fn run(messages: Option<UnboundedReceiver<String>>, cx: &mut App) {
    // (this process is started with NUL standard handles, and every program it starts would inherit them: issue 5824)
    #[cfg(windows)]
    rf_win::stdhandles::drop_null_std_handles();
    let prefs = Prefs::of(cx.global::<Settings>());
    // (before the islands are made: each glass takes the switch and opacity when it is made)
    super::look::set_follows_app_theme(prefs.app_theme);
    super::look::set_popup_no_glass(prefs.popup_no_glass);
    super::look::set_text_color(prefs.text_color);
    super::look::set_plain(prefs.effective_plain());
    super::thin::set_window_titles(prefs.window_titles);
    rf_win::dock::attention::set_ignored(cx.global::<Settings>().dock_ignore_attention);
    super::task_feed::set_all_desktops(prefs.all_desktops);
    // (before the islands subscribe: desktop only leaves Windows' banners where Windows puts them)
    rf_win::dock::toastpos::set_enabled(!prefs.desktop_only);
    super::look::set_opacity(prefs.opacity);
    rf_win::glass::set_tint_opacity_override(prefs.opacity.map(|v| f32::from(v) / 100.0));
    super::backdrop::set_adaptive(cx.global::<Settings>().dock_adaptive_tone);
    // the published calendar's events (`cal_feed.rs`): the cached copy at once, the network in the background
    super::cal_feed::sync(&cx.global::<Settings>().dock_calendar_url);
    // (before the islands are made: their widths depend on it)
    super::plan::set_search_mode(prefs.search);
    super::plan::set_start_main_only(prefs.start_main_only);
    let (tx, mut events) = futures::channel::mpsc::unbounded::<SystemEvent>();
    let system = match DockSystem::start(move |e| {
        let _ = tx.unbounded_send(e);
    }) {
        Ok(s) => Some(s),
        Err(e) => {
            // the islands still float; they just do not hear about display changes and cannot keep windows out from under them
            log::error!("dock: the system watcher did not start: {e:#}");
            None
        }
    };
    let area = system.as_ref().and_then(|s| s.placement_area()).or_else(|| rf_win::dock::primary_monitor().map(|m| (m, m.work)));
    let Some((monitor, area)) = area else {
        log::error!("dock: this session has no monitor to put the dock on");
        crate::shell::exits::log_exit(crate::shell::exits::Exit::NoMonitor, "");
        cx.quit();
        return;
    };
    let scale = monitor.scale();
    let size = fitted_factor(&prefs, &monitor, true);
    let side_size = fitted_side_factor(&prefs, &monitor, true);
    let env = Env::read_sized(scale, size);
    cx.set_global(env);

    let lines = super::right::clock_lines(super::right::clock_seconds_on(cx), cx);
    let left = plan::left_length(true, Content::HOME.search, prefs.position == DockEdge::Right, prefs.merge_left, None, None);
    let widths = Widths { left, middle: plan::middle_width_at_rest(2, 0), right: plan::right_width(&lines) };
    let geo = geo_for(&monitor, area, widths, 0.0, size, side_size, prefs.side_tall, prefs.apps_left, prefs.start_space(rf_win::dock::size::unit(scale, size), rf_win::dock::size::unit(scale, side_size)), prefs.position, prefs.unified, prefs.merge_left);

    let mut home = Dock {
        id: MonId::HOME,
        name: None,
        monitor,
        placed: Vec::new(),
        left: None,
        middle: None,
        right: None,
        widths,
        low_saving: 0.0,
        geo: Some(geo),
        content: Content::HOME,
        left_pins: 0,
        fullscreen: false,
        parked: Vec::new(),
        visibility_gen: Rc::new(Cell::new(0)),
        home_pending: Rc::new(Cell::new(false)),
        fullscreen_since: None,
        peek_until: None,
        tucked: false,
        slide_gen: 0,
        sliding: false,
        slide_each: Vec::new(),
        inside_at: None,
        edge_since: None,
        live_middle_glass: None,
        right_shift: (0, 0),
        lead_shift: 0,
        slide_offset: (0, 0),
        region: None,
        side_drop: 0,
        told_bands: Vec::new(),
    };
    let (city, locate) = (prefs.city.clone(), prefs.location);
    if !make_islands(&mut home, &geo, scale, &lines, &city, locate, cx) || (geo.merged && home.placed.len() != 2) {
        close_windows(&mut home, cx);
        log::error!("dock: could not open its islands");
        crate::shell::exits::log_exit(crate::shell::exits::Exit::NoIsland, "");
        drop(system);
        cx.quit();
        return;
    }
    // (one line per start, for reading a slow sign-in from the log: see `dock::control::start_early`)
    log::info!(
        target: "rustyfiles::start",
        "dock: its islands were opened {} ms after its process was created{}",
        rf_win::process_age_ms(),
        rf_win::explorer_age_ms().map_or(String::new(), |ms| format!(", {ms} ms after Explorer's"))
    );
    let panel_left = home.left.clone();
    let sys_right = home.right.clone();
    let tray_right = home.right.clone();
    let panel_glass = home.placed_of(if geo.merged { Kind::Middle } else { Kind::Left }).map(|p| p.glass.clone());
    let panel_right_glass = home.placed_of(Kind::Right).map(|p| p.glass.clone());
    let fullscreen = system.as_ref().is_some_and(|s| s.fullscreen());
    home.fullscreen = fullscreen;
    let host = Host {
        system,
        docks: vec![home],
        next_id: 1,
        active: MonId::HOME,
        clock_width: plan::clock_width(&lines),
        prefs: prefs.clone(),
        settings_stamp: file_stamp(),
        switch_on: cx.try_global::<Settings>().is_some_and(|s| super::parts::host_wanted(s)),
        live: SizeLive::new(prefs.size.permille()),
        secondary_watch: None,
        autohide_watch: None,
        last_primary: rf_win::dock::primary_monitor(),
        wake_gen: 0,
        tone_watch: None,
        remote_plain: false,
        slow_plain: crate::settings::glass_card_slow(),
        remote_watch: None,
    };
    // the first styling, placing, region and glass, from the message loop (the windows exist now but are still being set up). Each glass
    // is told where it is in its window now, before it starts: it never covers the whole window, not even for a frame.
    let setup = setup_jobs(host.home(), &geo, host.prefs.desktop_only);
    cx.set_global(host);
    // Sync rustyfiles' chosen app icon off the UI thread (`set_own_app_icon` calls `p.is_file()`).
    if let Some(wanted) = prefs.app_icon.clone() {
        cx.spawn(async move |cx| {
            cx.background_executor()
                .spawn(async move { rf_win::dock::linkicon::set_own_app_icon(Some(&wanted), false) })
                .await;
            let _ = cx.update(refresh_apps);
        })
        .detach();
    }
    // the views were drawn once with the margins assumed before the layout was known
    cx.refresh_windows();
    // The panels (Start and search, the control centre, the calendar, the notifications): only the islands' glass is handed over now (for
    // the tone); each panel's window is made when it is first opened (`panel_more::toggle_made`), so a panel nobody opens costs nothing.
    // A panel is not an island, it is never in a dock's `placed` and gets no shape and no region. The island's glass that is passed is only
    // read, for the tone.
    let display = cx.primary_display().map(|d| d.id());
    if let (Some(left), Some(glass)) = (panel_left, panel_glass) {
        super::panel::init(glass, left, display, scale, geo.placements.left.glass, cx);
    }
    if let Some(glass) = panel_right_glass {
        super::panel::init_control_centre(glass, display, scale, geo.placements.right.glass, cx);
    }
    // the clock's panel and the bell's panel (each only when its setting is on)
    super::panel::init_extra(cx);
    // what the right island's symbols follow all the time (sound, network)
    if let Some(right) = sys_right {
        // (the bell's badge: a count of the notifications, followed only with the setting on)
        super::notif_state::init(right.clone(), cx);
        super::sysstate::start(right, cx);
    }
    let dark = env.dark;
    on_message_loop(cx, move || start_windows(setup, dark));
    wake_glass_poll(cx);
    if fullscreen || prefs.desktop_only {
        apply_visibility(MonId::HOME, cx);
    }
    apply_reserve(cx);
    // auto-hide's watch (nothing runs while the setting is off)
    sync_autohide(cx);
    // adaptive tone's watch (nothing runs while the setting is off)
    sync_tone_watch(cx);
    sync_remote_watch(cx);
    // the screen's bottom corners: Start and Show desktop
    super::corners::start(cx);
    // the room between the islands as a right-click target (nothing runs while the setting is off)
    super::gaps::on_settings(cx);
    // HyperIsland (nothing runs while the setting is off)
    super::hyperisland::on_settings(cx);
    // the Recycle Bin's icon follows the bin (nothing runs while the bin is hidden)
    super::bin_feed::on_settings(cx);
    // the thin dock first so `ThinHost` is ready before `band_backdrop::start` reads its state (issue 1065)
    super::thin::start(cx);
    // the full-edge backdrop strip behind the Dock (nothing runs while the setting is off)
    super::band_backdrop::start(cx);
    // the input language at the caret when it is switched (the setting's switch; nothing runs when it is off)
    super::lang_hint::start(cx);
    // The other programs' tray icons (nothing at all without a tray source: see tray_source.rs). After the setup job above has been queued:
    // the strip asks for a wider right island at once, and that placement must come after the first one, which was worked out for the
    // island without a strip and would otherwise be the last word.
    if let Some(right) = tray_right {
        super::tray_strip::start(right, cx);
    }
    // the parts the one switch brings (`parts.rs`): the desktop cover, the keyboard layer, the tray host, Explorer's taskbar. The tray
    // host and the keyboard layer come before the taskbar is hidden, so that no icon and no key is lost in between.
    crate::shell::cover::on_settings(cx);
    crate::shell::keylayer::on_settings(cx);
    // (the default-file-manager registration is written by the Settings switch in another process: looked at again every few seconds)
    crate::shell::keylayer::watch(cx, crate::shell::keylayer::Role::Dock);
    crate::shell::trayhost::on_settings(cx);
    crate::shell::taskbar_hide::on_settings(cx);
    // what a part that could not start tells the Settings page
    super::parts_status::start(cx);
    // the parts that depend on who owns the shell window (see shell::live)
    crate::shell::live::start(cx);
    // The guard that started this host as the Windows shell waits for word that the desktop is usable (issue 757: the word never
    // came, so every sign-in ended in the guard's fall-back to Explorer). Queued after the windows' setup job above, so it comes once
    // they exist. Nothing happens in a dock the file manager started (the guard's variable is not there).
    // Started by the guard as the Windows shell: the mapped network drives Explorer would have connected at sign-in are connected
    // here (issue 751), on a thread of their own (a server that is away takes seconds).
    // The sender goes to the start-up thread once the windows exist: the job below, the one that tells the guard. Built here so
    // that the callback can hold it whether or not this host was started by the guard (a dock the file manager started sends on
    // nothing: there is no receiver).
    let (startup_ready_tx, startup_ready_rx) = std::sync::mpsc::channel::<()>();
    if std::env::var_os(rf_win::shellhost::ready::VAR).is_some() {
        // and the programs set to start with Windows, once per sign-in (issues 812 and 1285: nobody started them).
        // The programs that do not go first wait for the sender below: a program that starts in the tray finds the shell there,
        // as Explorer starts them after the tray is up (issue 2952).
        crate::shell::startup::run_once_per_sign_in(Some(startup_ready_rx));
        // and a theme chosen in Settings gets its wallpaper (issue 905: the theme engine asks Explorer for it)
        crate::shell::theme::watch();
        let _ = std::thread::Builder::new().name("restore network drives".into()).spawn(|| {
            for (letter, answer) in rf_win::network::restore_remembered_drives() {
                if answer == 0 {
                    log::info!("shell: network drive {letter}: connected again");
                } else {
                    log::warn!("shell: network drive {letter}: not connected again (error {answer})");
                }
            }
        });
    }
    on_message_loop(cx, move || {
        let _ = startup_ready_tx.send(());
        match rf_win::shellhost::ready::signal_if_asked() {
            Ok(true) => {
                crate::shell::timing::mark("the guard was told the desktop is ready");
                log::info!("shell: the guard was told the desktop is ready")
            }
            Ok(false) => {}
            Err(e) => log::warn!("shell: the guard could not be told the desktop is ready: {e}"),
        }
    });
    // the other monitors' docks (nothing at all with the switch off and no secondary dock: no list of monitors is even read)
    sync_docks(cx);

    // system events -> the app
    cx.spawn(async move |cx| {
        while let Some(ev) = events.next().await {
            cx.update(|cx| on_system_event(ev, cx));
        }
    })
    .detach();

    // messages from the main rustyfiles (and from a second `--dock`): stop, reload
    if let Some(mut messages) = messages {
        cx.spawn(async move |cx| {
            while let Some(line) = messages.next().await {
                // the main app's answer to a file search (see search_pipe)
                if crate::search_pipe::is_reply(&line) {
                    cx.update(|cx| super::start::on_files_reply(&line, cx));
                    continue;
                }
                if let Some(path) = control::pin_path(&line) {
                    cx.update(|cx| super::start::pin_path(path, cx));
                    continue;
                }
                match control::parse_command(&line) {
                    Command::Restart => {
                        // The guard counts a host that ends within its first 3 s as a crash, even for a restart (`FAST_CRASH_MS`):
                        // a restart asked for that early waits until the host is older than that.
                        let age = rf_win::process_age_ms();
                        if age < RESTART_NOT_BEFORE_MS {
                            cx.background_executor().timer(Duration::from_millis(RESTART_NOT_BEFORE_MS - age)).await;
                        }
                        crate::shell::exits::log_exit(crate::shell::exits::Exit::RestartMessage, "");
                        RESTART.store(true, std::sync::atomic::Ordering::Relaxed);
                        crate::shell::taskbar_hide::release_autohide_now();
                        cx.update(shutdown);
                        break;
                    }
                    Command::Stop => {
                        crate::shell::exits::log_exit(crate::shell::exits::Exit::StopMessage, "");
                        crate::shell::taskbar_hide::release_autohide_now();
                        cx.update(shutdown);
                        break;
                    }
                    Command::Reload => cx.update(reload),
                    Command::Snip => cx.update(crate::snip::start),
                    Command::Start => {
                        if !cx.update(super::toggle_start) {
                            log::warn!("start: asked for with {}, but the panel could not be opened", control::START_ARG);
                        }
                    }
                    Command::ToggleNotifications => cx.update(|cx| super::panel::toggle_notifications_on(MonId::HOME, cx)),
                    Command::ToggleCalendar => cx.update(|cx| super::panel::toggle_calendar_on(MonId::HOME, cx)),
                    Command::ToggleStart => cx.update(|cx| super::panel::toggle_start_on(MonId::HOME, cx)),
                    Command::Size(m) => cx.update(|cx| on_size_message(m, cx)),
                    Command::Nothing => {}
                }
            }
        })
        .detach();
    }

    // the glass of each island: looked at often until it runs, then now and then (a glass lost later is noticed)
    cx.spawn(async move |cx| {
        loop {
            let wait = cx.update(|cx| {
                let host = cx.try_global::<Host>()?;
                let now = backdrop::now_ms();
                let mut changed = false;
                let mut all_settled = true;
                for p in host.docks.iter().flat_map(|d| &d.placed) {
                    let mut g = p.glass.borrow_mut();
                    changed |= g.tick(now);
                    all_settled &= g.settled();
                }
                if changed {
                    crate::shell::cover::refresh_dock_windows(cx);
                }
                Some(Duration::from_millis(if all_settled { 1000 } else { 100 }))
            });
            let Some(wait) = wait else { break };
            cx.background_executor().timer(wait).await;
        }
    })
    .detach();

    // the settings file, for edits made by hand or by a rustyfiles that could not reach us
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(Duration::from_secs(5)).await;
            if cx.update(|cx| cx.try_global::<Host>().is_none()) {
                break;
            }
            let stamp = cx.background_executor().spawn(async { file_stamp() }).await;
            let alive = cx.update(|cx| {
                let Some(host) = cx.try_global::<Host>() else { return false };
                if file_changed(host.settings_stamp, stamp) {
                    reload(cx);
                }
                true
            });
            if !alive {
                break;
            }
        }
    })
    .detach();

    // all islands gone for some other reason: nothing left to run
    cx.on_window_closed(|cx, _| {
        if super::panel::only_panels_left(cx) {
            crate::shell::exits::log_exit(crate::shell::exits::Exit::IslandsClosed, "");
            shutdown(cx);
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::{Changes, Geo, Kind, MiddleRegion, MonId, Prefs, Settings, changes, file_changed, lowered, lowered_rect, panel_is_hit, side_drop, slide_at, slide_delay, slide_enters_other, slide_offset, spring, stands_on_screen, switch_stops, HIDE_FOR, SHOW_FOR, STAGGER};
    use super::DockEdge;

    /// A dock hides for a full-screen program, except in the moment after it was brought up over one for the Start panel.
    #[test]
    fn the_bar_never_leaves_the_screens_edge_while_it_slides() {
        use super::bar_offset;
        assert_eq!(bar_offset(DockEdge::Bottom, (0, 40)), (0, 40));
        assert_eq!(bar_offset(DockEdge::Bottom, (0, -4)), (0, 0), "the islands' rise leaves no gap under the bar");
        assert_eq!(bar_offset(DockEdge::Top, (0, 4)), (0, 0));
        assert_eq!(bar_offset(DockEdge::Top, (0, -40)), (0, -40));
        assert_eq!(bar_offset(DockEdge::Right, (-4, 0)), (0, 0));
        assert_eq!(bar_offset(DockEdge::Left, (-40, 0)), (-40, 0));
    }

    #[test]
    fn a_bar_that_always_stands_slides_and_one_for_a_maximised_window_goes() {
        let of = |f: fn(&mut Settings)| {
            let mut s = Settings { dock_reserve: true, ..Default::default() };
            s.set_dock_backdrop_always(true);
            f(&mut s);
            Prefs::of(&s).bar_slides()
        };
        assert!(of(|_| ()));
        assert!(!of(|s| s.dock_backdrop_always = false));
        assert!(!of(|s| s.dock_reserve = false));
        assert!(!of(|s| s.dock_maximized_backdrop = crate::settings::DockMaximizedBackdrop::Off));
    }

    #[test]
    fn a_dock_brought_up_for_start_stays_up_for_its_moment() {
        use std::time::{Duration, Instant};
        let now = Instant::now();
        assert!(super::hidden_for_fullscreen(true, None, now), "a full-screen program in front hides the dock");
        assert!(!super::hidden_for_fullscreen(false, None, now));
        let until = now + Duration::from_millis(1500);
        assert!(!super::hidden_for_fullscreen(true, Some(until), now), "the Windows key was just tapped over the program: the dock stays up");
        assert!(!super::hidden_for_fullscreen(true, Some(until), now + Duration::from_millis(1499)));
        assert!(super::hidden_for_fullscreen(true, Some(until), until), "the moment is over");
        assert!(!super::hidden_for_fullscreen(false, Some(until), now), "nothing full-screen in front: shown either way");
    }

    /// A window that covers a secondary monitor for a moment does not take its dock away; one that stays does (issue 6110).
    #[test]
    fn a_dock_opened_beside_a_full_screen_video_is_not_shown_on_it() {
        assert!(stands_on_screen(false, false, false));
        assert!(!stands_on_screen(false, true, false), "a full-screen program is on the monitor already");
        assert!(!stands_on_screen(false, false, true), "auto-hidden: its slide shows it");
        assert!(!stands_on_screen(true, false, false), "the desktop alone: no island comes up, not even for a moment at the start");
        // the islands are never made shown: a second monitor's flashed in the middle of the main one
        let src = include_str!("host.rs").replace("\r\n", "\n");
        let made = src.split("fn open_island<").nth(1).unwrap().split("\n}\n").next().unwrap();
        assert!(made.contains("show: false,") && !made.contains(&["show: ", "true"].concat()));
    }

    #[test]
    fn hidden_and_plain_islands_never_cloak_on_startup() {
        use super::backdrop::should_cloak_on_start;
        // Normal visible HyperGlass island cloaks before ShowWindow (#3394).
        assert!(should_cloak_on_start(stands_on_screen(false, false, false), false, false, true));
        // Fullscreen, auto-hide (tucked), and desktop_only islands never cloak or uncloak into visibility.
        assert!(!should_cloak_on_start(stands_on_screen(false, true, false), false, false, true));
        assert!(!should_cloak_on_start(stands_on_screen(false, false, true), false, false, true));
        assert!(!should_cloak_on_start(stands_on_screen(true, false, false), false, false, true));
        // Solid/plain and 0%-opacity islands skip cloaking even when visible.
        assert!(!should_cloak_on_start(stands_on_screen(false, false, false), true, false, true));
        assert!(!should_cloak_on_start(stands_on_screen(false, false, false), false, true, true));
    }

    #[test]
    fn a_moment_of_full_screen_does_not_hide_a_secondary_dock() {
        use super::{FULLSCREEN_SETTLES, settled_fullscreen};
        use std::time::{Duration, Instant};
        let (t, ms) = (Instant::now(), Duration::from_millis);
        let mut since = None;
        assert!(!settled_fullscreen(true, false, &mut since, t), "just seen: not yet");
        assert!(!settled_fullscreen(true, false, &mut since, t + ms(150)));
        assert!(!settled_fullscreen(false, false, &mut since, t + ms(160)), "it was gone again");
        assert!(!settled_fullscreen(true, false, &mut since, t + ms(300)), "the next one waits its own time");
        assert!(settled_fullscreen(true, false, &mut since, t + ms(300) + FULLSCREEN_SETTLES), "a game stays");
        assert!(settled_fullscreen(true, true, &mut since, t + ms(600)));
        assert!(!settled_fullscreen(false, true, &mut since, t + ms(610)), "the dock comes back at once");
        assert!(settled_fullscreen(true, true, &mut None, t), "a dock that is hidden already stays so");
    }

    /// The islands' fill leaves the bar's line free only flush on a solid One bar in the app's theme that has its room kept.
    #[test]
    fn the_islands_fill_leaves_the_bars_line_free_only_flush_on_a_solid_themed_bar() {
        use crate::settings::DockMaximizedBackdrop as Bar;
        let bar = Settings { dock_reserve: true, dock_backdrop_always: true, dock_maximized_backdrop: Bar::Solid, dock_bar_app_theme: true, dock_edge_gap: 0, ..Default::default() };
        assert_eq!(Prefs::of(&bar).bar_line_side(), Some(1), "a Dock at the bottom: the fill's top");
        for other in [
            Settings { dock_edge_gap: 2, ..bar.clone() },
            Settings { dock_bar_app_theme: false, ..bar.clone() },
            Settings { dock_maximized_backdrop: Bar::MergeBar, ..bar.clone() },
            Settings { dock_backdrop_always: false, ..bar.clone() },
            Settings { dock_reserve: false, ..bar.clone() },
            Settings { dock_backdrop_hide_maximized: true, ..bar.clone() },
        ] {
            assert_eq!(Prefs::of(&other).bar_line_side(), None);
        }
    }

    /// "Solid bar while a window is maximised" counts only outside One island, like the bar settings beside it (issue 8948).
    #[test]
    fn the_solid_bar_while_maximised_does_not_count_in_one_island() {
        let on = Settings { dock_backdrop_hide_maximized: true, ..Default::default() };
        assert!(Prefs::of(&on).hide_maximized);
        assert!(!Prefs::of(&Settings { dock_unified: true, ..on }).hide_maximized);
    }

    /// The space the layout is given between the left island and the apps (issue 3158): the chosen one with the apps on the left as
    /// with Start and search in the middle, none for the centred Dock, and less than nothing only for "Touching" in the One bar.
    #[test]
    fn the_space_beside_start_is_the_chosen_one_and_touching_overlaps_only_in_the_one_bar() {
        use rf_win::dock::layout::{self, Rect, Widths};
        let one_bar = crate::settings::DockMaximizedBackdrop::MergeBar;
        let bar_of = |space: u8, bar: bool| Settings { dock_apps_left: true, dock_left_centre_space: space, dock_reserve: true, dock_backdrop_always: bar, dock_backdrop_hide_maximized: false, dock_maximized_backdrop: one_bar, ..Default::default() };
        let with = |space: u8, bar: bool| Prefs::of(&bar_of(space, bar));
        // the centred Dock has no such space, whatever is stored
        assert_eq!(Prefs::of(&Settings { dock_left_centre_space: 0, ..Default::default() }).start_space(1.0, 1.0), None);
        assert_eq!(Prefs::of(&Settings { dock_left_centre: true, dock_left_centre_space: 20, ..Default::default() }).start_space(1.0, 1.0), Some(20.0));
        for bar in [false, true] {
            assert_eq!(with(8, bar).start_space(1.0, 1.0), Some(8.0));
            assert_eq!(with(48, bar).start_space(1.0, 1.0), Some(48.0));
        }
        // separate islands: the glass meets
        assert_eq!(with(0, false).start_space(1.0, 1.0), Some(0.0));
        // the One bar: the two overlap by the smaller padding less the regions' 2 px, in the middle island's units
        assert_eq!(with(0, true).start_space(1.0, 1.0), Some(-6.0));
        assert_eq!(with(0, true).start_space(2.0, 1.0), Some(-3.0));
        assert_eq!(with(0, true).start_space(0.5, 1.5), Some(-8.0), "small Dock, big side islands: the apps' padding is the smaller one");
        // and only while the bar is really always there: not without the room kept for the Dock, not when it steps back for a
        // maximised window
        assert_eq!(Prefs::of(&Settings { dock_reserve: false, ..bar_of(0, true) }).start_space(1.0, 1.0), Some(0.0));
        assert_eq!(Prefs::of(&Settings { dock_backdrop_hide_maximized: true, ..bar_of(0, true) }).start_space(1.0, 1.0), Some(0.0));
        assert!(changes(&with(0, true), &Prefs::of(&Settings { dock_backdrop_hide_maximized: true, ..bar_of(0, true) })).side, "the islands are laid out again");
        // and a Dock at the right edge takes none of it
        let work = Rect::from_xywh(0, 0, 1920, 1080);
        let w = Widths { left: 330.0, middle: 600.0, right: 280.0 };
        let right = |space| layout::islands_sized_on_edge(work, 1.0, 1.0, w, false, DockEdge::Right, true, space);
        assert_eq!(right(with(0, true).start_space(1.0, 1.0)), right(None));
    }

    /// Every step of "Space between Start and the apps" in every combination it meets (issue 3158; MCcover: "several conflicts
    /// depending on which settings were chosen"): the Dock's style, the layout, the sizes of the Dock and of the side islands, and
    /// the display's scaling. Nothing has a negative size or room to grow, no button's box lies under the other part's window,
    /// and the default gives the pixels main gave.
    #[test]
    fn every_step_of_the_space_beside_start_holds_in_every_combination() {
        use crate::settings::{DockMaximizedBackdrop as Bar, DockPosition};
        use rf_win::dock::layout::{self, DOCK_PADDING, ICON_GAP, MARGIN_SIDE, MIDDLE_HEIGHT, MIDDLE_RESERVE, MIN_GAP, Rect, SIDE_HEIGHT, Widths, edge_axes, px};
        // (the list of `dock_page::left_centre_space_choices`)
        const STEPS: [u8; 8] = [0, 8, 12, 16, 20, 24, 32, 48];
        const SIZES: [f32; 4] = [0.5, 0.85, 1.0, 1.5];
        // how far the highlight's plate reaches beside a resting icon (`middle::highlight_pads`)
        const PLATE: f32 = ICON_GAP * 0.8;
        let w = Widths { left: 330.0, middle: 600.0, right: 280.0 };
        // The Dock's styles, and whether the islands are one piece of glass in it: only the merged look of a bar that is always there.
        let base = Settings { dock_reserve: true, dock_backdrop_hide_maximized: false, ..Default::default() };
        let always = |bar| Settings { dock_backdrop_always: true, dock_maximized_backdrop: bar, ..base.clone() };
        let styles = [
            ("one bar, merged glass", true, always(Bar::MergeBar)),
            ("one bar, blur", false, always(Bar::Blur)),
            ("one bar, solid", false, always(Bar::Solid)),
            ("one bar, merged glass, a followed theme without glass", false, Settings { dock_bar_app_theme: true, theme: crate::settings::ThemePref::Black, ..always(Bar::MergeBar) }),
            ("one bar, merged glass, no room kept for the Dock", false, Settings { dock_reserve: false, ..always(Bar::MergeBar) }),
            ("one bar, merged glass, away while a window is maximised", false, Settings { dock_backdrop_hide_maximized: true, ..always(Bar::MergeBar) }),
            ("a bar only while a window is maximised", false, Settings { dock_maximized_backdrop: Bar::MergeBar, ..base.clone() }),
            ("separate islands", false, Settings { dock_maximized_backdrop: Bar::Off, ..base.clone() }),
        ];
        // main's layout for the bottom edge, written out (`islands_sized_cross` at 7dded630, the default space): x, width and height
        let on_main = |work: Rect, u: f32, su: f32, apps_left: bool, centre: bool| {
            let (lw, mw, rw) = (px(w.left, su), px(w.middle, u), px(w.right, su));
            let (side, gap) = (px(MARGIN_SIDE, u), px(MIN_GAP, u));
            let (left, right) = (work.left + side, work.right - side - rw);
            let (room_l, room_r) = (left + lw + gap, right - gap);
            let mw = mw.min((room_r - room_l).max(0));
            let centred = work.left + (work.width() - mw) / 2;
            let x = if apps_left { room_l + px(MIDDLE_RESERVE, u).min((room_r - mw - room_l).max(0)) } else { centred.clamp(room_l, (room_r - mw).max(room_l)) };
            let (left, x) = if centre && !apps_left {
                let extra = px(MIDDLE_RESERVE, u).min((room_r - room_l - mw).max(0));
                let group = lw + gap + extra + mw;
                let start = (work.left + (work.width() - group) / 2).clamp(left, (room_r - group).max(left));
                (start, start + lw + gap + extra)
            } else {
                (left, x)
            };
            [(left, lw, px(SIDE_HEIGHT, su)), (x, mw, px(MIDDLE_HEIGHT, u)), (right, rw, px(SIDE_HEIGHT, su))]
        };
        let mut seen = 0;
        // every size on a screen that holds them all, and the usual size on one too narrow for the apps
        for (work, every_size) in [(Rect::from_xywh(0, 0, 3840, 2160), true), (Rect::from_xywh(0, 0, 1100, 1100), false)] {
        for (style, merged, settings) in &styles {
            for (apps_left, centre, position) in [(true, false, DockPosition::Bottom), (false, true, DockPosition::Bottom), (false, false, DockPosition::Bottom), (true, false, DockPosition::Right)] {
                for step in STEPS {
                    let prefs = Prefs::of(&Settings { dock_apps_left: apps_left, dock_left_centre: centre, dock_left_centre_space: step, dock_position: position, ..settings.clone() });
                    let edge = prefs.position;
                    for scale in [1.0f32, 1.25, 1.5, 2.0] {
                        for (size, side_size) in SIZES.into_iter().flat_map(|a| SIZES.map(|b| (a, b))) {
                            if !every_size && (scale, size, side_size) != (1.0, 1.0, 1.0) {
                                continue;
                            }
                            let (u, su) = (scale * size, scale * side_size);
                            // (as `geo_for` asks)
                            let place = |space| layout::islands_sized_on_edge(work, u, su, w, edge == DockEdge::Right, edge, prefs.apps_left, space);
                            let i = place(prefs.start_space(u, su));
                            let at = format!("{style}, apps left {apps_left}, centred together {centre}, {position:?}, step {step}, {} px wide, scaling {scale}, Dock {size}, sides {side_size}: {i:?}", work.width());
                            let (l, m, r) = (edge_axes(i.left, edge), edge_axes(i.middle, edge), edge_axes(i.right, edge));
                            // nothing negative, and the three in their order
                            assert!([l, m, r].iter().all(|x| x.width() > 0 && x.height() > 0), "{at}");
                            assert!(layout::growth_room_on_edge(&i, u, edge) >= 0 && m.right <= r.left && l.left >= 0, "{at}");
                            // The last button on the left ends before the middle island's window begins (its region starts a pixel
                            // before its glass), and the first app's box begins after the left island's window ends (up to 2 px
                            // after its glass).
                            let button_end = l.right - px(super::plan::SIDE_PAD, su);
                            assert!(button_end <= m.left - 1, "{at}");
                            assert!(m.left + px(DOCK_PADDING, u) >= l.right + 2, "{at}");
                            // "Touching": glass against glass, and only the one piece of glass lets the two overlap.
                            let beside = (apps_left || centre) && edge == DockEdge::Bottom;
                            if step == 0 && beside {
                                assert_eq!(l.right - m.left, if *merged { super::touch_overlap_px(u, su) } else { 0 }, "{at}");
                            }
                            // The first app's highlight is outside the left island's window too. Only "Touching" in the one piece
                            // of glass lets it reach over that window, and then over its padding alone.
                            let plate = m.left + px(DOCK_PADDING - PLATE, u);
                            assert!(plate >= l.right + 2 || (step == 0 && *merged && beside && plate >= button_end), "{at}");
                            // the default: main's pixels (across the edge only the heights, which the edge gap does not move)
                            if step == 48 {
                                if edge == DockEdge::Bottom {
                                    assert_eq!([l, m, r].map(|x| (x.left, x.width(), x.height())), on_main(work, u, su, apps_left, centre), "{at}");
                                } else {
                                    assert_eq!(i, layout::islands_sized_on_edge(work, u, su, w, true, edge, false, None), "{at}");
                                }
                            }
                            seen += 1;
                        }
                    }
                }
            }
        }
        }
        assert_eq!(seen, 8 * 4 * 8 * (4 * 16 + 1));
    }

    /// A full-screen program that comes in front while auto-hide slides the dock away lets the slide finish; a slide that brings the
    /// dock up is stopped as before, and there is nothing to finish when no slide runs.
    #[test]
    fn a_slide_away_is_not_cut_short() {
        assert!(super::slide_ends_hidden(true, true), "sliding away: it hides the islands at its end");
        assert!(!super::slide_ends_hidden(true, false), "sliding up: stopped, the islands are hidden at once");
        assert!(!super::slide_ends_hidden(false, true), "already away, no slide");
        assert!(!super::slide_ends_hidden(false, false));
    }

    #[test]
    fn tray_redraws_stop_only_after_the_dock_is_hidden() {
        assert!(super::dock_frame_visible(false, false, false), "an ordinary visible dock");
        assert!(super::dock_frame_visible(true, false, true), "keep drawing while it slides away");
        assert!(super::dock_frame_visible(false, false, true), "keep drawing while it slides back");
        assert!(super::dock_frame_visible(false, true, true), "a full-screen transition still in progress");
        assert!(!super::dock_frame_visible(true, false, false), "a tucked dock");
        assert!(!super::dock_frame_visible(false, true, false), "a dock hidden for a full-screen program");
    }

    /// A dock brought up over a game stays up while the pointer is on it or its menu or preview is open, and goes when the pointer
    /// has left: a click on the dock leaves the game in front, and the dock went down under the pointer half a second later.
    #[test]
    fn a_dock_over_a_game_stays_while_the_pointer_is_on_it() {
        use rf_win::dock::layout::{Islands, Rect};
        let i = Islands { left: Rect::new(10, 1000, 110, 1060), middle: Rect::new(800, 1000, 1100, 1060), right: Rect::new(1800, 1000, 1900, 1060) };
        assert!(super::keep_peek(Some((900, 1030)), Some(&i), false), "on the middle island");
        assert!(super::keep_peek(Some((105, 995)), Some(&i), false), "a few px off an island's edge counts");
        assert!(!super::keep_peek(Some((900, 500)), Some(&i), false), "the pointer is back in the game");
        assert!(super::keep_peek(Some((900, 500)), Some(&i), true), "a menu or preview of the dock is open");
        assert!(!super::keep_peek(None, Some(&i), false), "no pointer read");
        assert!(!super::keep_peek(Some((900, 1030)), None, false), "a dock without geometry");
        let empty = Islands { left: Rect::new(0, 0, 0, 0), middle: Rect::new(800, 1000, 1100, 1060), right: Rect::new(0, 0, 0, 0) };
        assert!(!super::keep_peek(Some((3, 3)), Some(&empty), false), "an empty island has no area");
    }
    use rf_win::dock::hit::{self, Part};
    use rf_win::dock::layout::{self, Rect, Widths};
    use rf_win::dock::panel::{self as panel_geo, Side};
    use std::time::{Duration, UNIX_EPOCH};


    #[test]
    fn a_host_stops_when_the_switch_it_has_seen_on_is_off_in_the_file_and_only_then() {
        assert!(switch_stops(true, false), "switched off under a running dock: it stops by itself (issue 18)");
        assert!(!switch_stops(true, true), "still on");
        assert!(!switch_stops(false, true), "switched on under a dock that was started by hand: it stays");
        assert!(!switch_stops(false, false), "started by hand with the switch off: a file that still says off does not stop it");
        // the settings a new profile starts with have the switch off, and one line turns it on: what the host reads at each reload
        assert!(!Settings::default().dock_enabled);
        assert!(Settings::parse_lenient_pub("dock_enabled = true
").unwrap().dock_enabled);
    }
    #[test]
    fn a_region_given_again_after_a_layout_is_sent_even_when_its_pieces_are_the_same() {
        let grown = hit::parts([44.0, 12.0, 600.0, 72.0], 24.0, &[[200.0, 4.0, 68.0, 68.0]], 700, 100);
        let rest = hit::parts([44.0, 12.0, 600.0, 72.0], 24.0, &[], 700, 100);
        assert!(matches!(grown.last(), Some(Part::Rect(r)) if *r == Rect::new(199, 3, 269, 73)));
        // nothing sent yet, or forgotten by a layout (the window was placed again): always send
        let mut last = None;
        let first = MiddleRegion::queue(&mut last, grown.clone()).unwrap();
        last = None;
        let next = MiddleRegion::queue(&mut last, grown.clone()).unwrap();
        assert_eq!(MiddleRegion::apply(&first, |_| panic!("the window was placed again")), None);
        // the same pieces as last time: nothing to send
        assert!(MiddleRegion::queue(&mut last, grown.clone()).is_none());
        assert_eq!(MiddleRegion::apply(&next, |p| p == grown), Some(true));
        assert!(MiddleRegion::queue(&mut last, grown.clone()).is_none());
        // other pieces: send
        assert!(MiddleRegion::queue(&mut last, rest).is_some());
        assert!(MiddleRegion::queue(&mut last, grown).is_some());
        // an empty region is a region too: it is sent the first time
        last = None;
        assert!(MiddleRegion::queue(&mut last, vec![]).is_some());
        assert!(MiddleRegion::queue(&mut last, vec![]).is_none());
    }

    #[test]
    fn a_refused_region_can_be_retried_until_the_frame_changes() {
        let mut last = None;
        let icon = vec![Part::Rect(Rect::new(213, 9, 351, 147))];
        let request = MiddleRegion::queue(&mut last, icon.clone()).unwrap();
        assert_eq!(MiddleRegion::apply(&request, |_| false), Some(false));
        assert_eq!(MiddleRegion::apply(&request, |p| p == icon), Some(true));
        assert!(MiddleRegion::queue(&mut last, icon.clone()).is_none());

        let rest = MiddleRegion::queue(&mut last, vec![]).unwrap();
        assert_eq!(MiddleRegion::apply(&rest, |_| false), Some(false));
        assert_eq!(MiddleRegion::apply(&rest, |_| false), Some(false));
        let again = MiddleRegion::queue(&mut last, vec![]).unwrap();
        assert_eq!(MiddleRegion::apply(&again, |_| false), Some(false));
        assert!(MiddleRegion::queue(&mut last, icon).is_some());
        assert_eq!(MiddleRegion::apply(&again, |_| panic!("a late retry would clip the icon")), None);
    }

    fn prefs(reserve: bool, city: &str) -> Prefs {
        Prefs { desktop_only: false, reserve, maximized_backdrop: Default::default(), backdrop_always: false, hide_maximized: false, position: rf_win::dock::layout::DockEdge::Bottom, city: city.into(), location: false, fahrenheit: false, size: Default::default(), all_monitors: true, apps_where: crate::settings::DockAppsWhere::All, pins_left: false, apps_left: false, left_centre: None, low: false, side_tall: false, side_same: true, side_size: 100, other_same: true, other_size: 100, status: Default::default(), search: Default::default(), start_main_only: false, autohide: false, keep_room: false, shown_on: Vec::new(), opaque: false, window_titles: false, opacity: None, app_theme: false, theme_solid: false, popup_no_glass: false, radius: 24, panel_corners: (8, 255), edge_gap: 4, icon_gap: 10, magnify: crate::settings::DockMagnify::Full, text_color: None, active_accent: false, weather_colors: false, font: None, pins_main_only: false, app_icon: None, all_desktops: false, unified: false, merge_left: false }
    }

    fn monitor(rect: Rect, work: Rect) -> rf_win::dock::MonitorInfo {
        rf_win::dock::MonitorInfo { handle: 0, rect, work, dpi: 96 }
    }

    /// The band a secondary dock keeps is put back into its area whether or not our hide of Explorer's taskbar is in force: a shown
    /// taskbar does not mean the band is not ours (issue 2191).
    #[test]
    fn a_second_monitors_dock_stands_inside_the_band_it_kept() {
        // Explorer's taskbar shown on that monitor too: its 48 px strip and, above it, the dock's 80 px band; the dock stands above
        // the band it kept (nothing is put back by mistake)
        let both = monitor(Rect::new(1920, 0, 3840, 1080), Rect::new(1920, 0, 3840, 952));
        assert_eq!(super::secondary_area(both, DockEdge::Bottom, &[80]).1, both.work);
        // the taskbar on the primary monitor only (a Windows setting): the second monitor's work area is the monitor less the dock's
        // band, and the islands stand on its bottom edge inside it - they did not while a shown taskbar made the bands be ignored
        let other = monitor(Rect::new(1920, 0, 3840, 1080), Rect::new(1920, 0, 3840, 1000));
        assert_eq!(super::secondary_area(other, DockEdge::Bottom, &[80]).1, other.rect);
        // one monitor: no secondary dock, no band told, the work area as it is
        let alone = monitor(Rect::new(0, 0, 1920, 1080), Rect::new(0, 0, 1920, 1032));
        assert_eq!(super::secondary_area(alone, DockEdge::Bottom, &[]).1, alone.work);
        // the dock at the right edge: the band is put back on that axis
        let right = monitor(Rect::new(1920, 0, 3840, 1080), Rect::new(1920, 0, 3792, 1080));
        assert_eq!(super::secondary_area(right, DockEdge::Right, &[48]).1, right.rect);
        // the dock at the left edge of a rotated (portrait) second monitor left of the primary: the band is put back on that axis, and
        // the area comes back in screen coordinates - converting back with edge_axes instead of edge_axes_back mirrored it to
        // (0, -1920, 1080, 0), off every monitor, so the secondary dock was invisible there
        let rotated = monitor(Rect::new(-1080, 0, 0, 1920), Rect::new(-1012, 0, 0, 1920));
        assert_eq!(super::secondary_area(rotated, DockEdge::Left, &[68]).1, rotated.rect);
        // the left edge with a taskbar strip as well as the band: nothing is put back, the work area as it is
        let left_both = monitor(Rect::new(1920, 0, 3840, 1080), Rect::new(2048, 0, 3840, 1080));
        assert_eq!(super::secondary_area(left_both, DockEdge::Left, &[80]).1, left_both.work);
        // the dock at the top edge: the band is put back on that axis
        let top = monitor(Rect::new(1920, 0, 3840, 1080), Rect::new(1920, 68, 3840, 1080));
        assert_eq!(super::secondary_area(top, DockEdge::Top, &[68]).1, top.rect);
        // the top edge with a taskbar strip as well as the band: nothing is put back, the work area as it is
        let top_both = monitor(Rect::new(1920, 0, 3840, 1080), Rect::new(1920, 128, 3840, 1080));
        assert_eq!(super::secondary_area(top_both, DockEdge::Top, &[80]).1, top_both.work);
    }

    #[test]
    fn auto_hides_slide_moves_past_the_edge_and_turns_round_where_it_is() {
        let screen = Rect::new(0, 0, 2560, 1440);
        let wins = [(1, Rect::new(10, 1347, 300, 1430)), (2, Rect::new(900, 1393, 1600, 1436))];
        // all the way: the highest window's top reaches the screen's bottom edge
        assert_eq!(slide_offset(DockEdge::Bottom, screen, &wins, 1.0), (0, 93));
        assert_eq!(slide_offset(DockEdge::Bottom, screen, &wins, 0.0), (0, 0));
        assert_eq!(slide_offset(DockEdge::Right, screen, &wins, 1.0), (2550, 0));
        // a little past the place: a little above it
        assert_eq!(slide_offset(DockEdge::Bottom, screen, &wins, -0.1), (0, -9));
    }

    /// The user's ask (2026-12-20): the dock goes and comes like a real thing, on a spring.
    #[test]
    fn auto_hide_slide_rises_before_going_and_settles_on_a_spring_coming_up() {
        // going away: from its place, up a little first (never more than 4 % of the way), then over the edge, ending there
        assert_eq!(slide_at(true, 0.0, 0.0), 0.0);
        assert!(slide_at(true, 0.0, HIDE_FOR / 3.0) < 0.0 && slide_at(true, 0.0, HIDE_FOR / 3.0) > -0.04);
        assert_eq!(slide_at(true, 0.0, HIDE_FOR), 1.0);
        let (mut last, mut low) = (0.0f32, 0.0f32);
        for i in 0..=60 {
            let p = slide_at(true, 0.0, HIDE_FOR * i as f32 / 60.0);
            low = low.min(p);
            if p > 0.0 {
                assert!(p >= last, "once going, it only goes");
            }
            last = p;
        }
        assert!(low < -0.03);
        // coming up: most of the way within 150 ms, never past its place, only ever closer, and at rest at the end
        assert_eq!(slide_at(false, 1.0, 0.0), 1.0);
        assert!(slide_at(false, 1.0, 0.15) < 0.2);
        let mut last = 1.0f32;
        for i in 0..=80 {
            let p = slide_at(false, 1.0, i as f32 * 0.005);
            assert!(p >= 0.0 && p <= last, "{i}: {p} after {last}");
            last = p;
        }
        assert!(spring(SHOW_FOR - 0.01) < 0.01);
        assert_eq!(slide_at(false, 1.0, SHOW_FOR), 0.0);
        // a slide that takes over halfway starts where the islands are
        assert_eq!(slide_at(false, 0.5, 0.0), 0.5);
        assert!((slide_at(false, 0.5, 0.05) - 0.5 * spring(0.05)).abs() < 1e-6);
        assert!((slide_at(true, 0.4, HIDE_FOR) - 1.0).abs() < 1e-6);
        // the middle island leads coming up and goes last going away
        assert_eq!((slide_delay(false, Kind::Middle), slide_delay(false, Kind::Left)), (0.0, STAGGER));
        assert_eq!((slide_delay(true, Kind::Middle), slide_delay(true, Kind::Right)), (STAGGER, 0.0));
    }

    #[test]
    fn auto_hide_slide_does_not_cross_into_a_stacked_monitor() {
        // the upper of two stacked monitors and its islands (device px, as placed)
        let upper = Rect::new(0, -1440, 3440, 0);
        let wins = [(1, Rect::new(1, -80, 661, 8)), (2, Rect::new(1408, -110, 2034, 8)), (3, Rect::new(3287, -80, 3441, 8))];
        let below = Rect::new(0, 0, 3440, 1440);
        // slid all the way down, the islands stand on the monitor below: no slide there
        assert!(slide_enters_other(DockEdge::Bottom, upper, &wins, &[below]));
        // nothing below: the slide into the void stands, as does one with a monitor only above
        assert!(!slide_enters_other(DockEdge::Bottom, upper, &wins, &[]));
        assert!(!slide_enters_other(DockEdge::Bottom, upper, &wins, &[Rect::new(0, -2880, 3440, -1440)]));
        // a monitor below that the islands never reach does not block either
        assert!(!slide_enters_other(DockEdge::Bottom, upper, &wins, &[Rect::new(5000, 0, 8000, 1440)]));
        // the same at the right edge: a monitor to the right blocks, one below does not
        let left = Rect::new(0, 0, 2560, 1440);
        let side = [(1, Rect::new(2470, 10, 2552, 300))];
        assert!(slide_enters_other(DockEdge::Right, left, &side, &[Rect::new(2560, 0, 5120, 1440)]));
        assert!(!slide_enters_other(DockEdge::Right, left, &side, &[Rect::new(0, 1440, 2560, 2880)]));
    }

    /// The outermost pixel of each side of the screen is the dock's own edge there, and is still on the monitor.
    #[test]
    fn a_pointer_pushed_against_the_docks_edge_is_at_it() {
        let screen = Rect::new(0, 0, 1920, 1080);
        for (edge, at) in [(DockEdge::Bottom, (900, 1079)), (DockEdge::Right, (1919, 500)), (DockEdge::Top, (900, 0)), (DockEdge::Left, (0, 500))] {
            let r = rf_win::dock::layout::edge_axes(screen, edge);
            let (x, y) = super::logical_point(at, edge);
            assert!(r.contains(x, y), "{edge:?}");
            assert_eq!(y, r.bottom - 1, "{edge:?}");
        }
    }

    #[test]
    fn auto_hide_comes_up_at_the_edge_and_goes_down_after_the_pointer_left() {
        use super::{AUTOHIDE_AFTER, autohide_decision};
        use std::time::Instant;
        let t0 = Instant::now();
        // where `cover_matters` says no, the answer is the same with and without a window over the dock (issue 8303)
        for bits in 0..16u8 {
            let (tucked, at_edge, near, kept) = (bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bits & 8 != 0);
            for now in [t0, t0 + AUTOHIDE_AFTER * 3] {
                let of = |covered| autohide_decision(tucked, at_edge, near, kept, covered, t0, now, AUTOHIDE_AFTER);
                assert!(super::cover_matters(tucked, near, kept) || of(true) == of(false), "{bits:04b}");
            }
        }
        // away below the edge: the bottom edge or an open panel brings it up, anything else leaves it away
        assert_eq!(autohide_decision(true, true, true, false, true, t0, t0, AUTOHIDE_AFTER), Some(false));
        assert_eq!(autohide_decision(true, false, false, true, true, t0, t0, AUTOHIDE_AFTER), Some(false), "the Start panel opened by the Windows key");
        assert_eq!(autohide_decision(true, false, true, false, true, t0, t0 + AUTOHIDE_AFTER * 3, AUTOHIDE_AFTER), None, "over the band, not at the edge");
        // up: stays while the pointer is over it or a panel is open, goes down once the pointer has been away long enough
        assert_eq!(autohide_decision(false, false, true, false, true, t0, t0 + AUTOHIDE_AFTER * 3, AUTOHIDE_AFTER), None);
        assert_eq!(autohide_decision(false, false, false, true, true, t0, t0 + AUTOHIDE_AFTER * 3, AUTOHIDE_AFTER), None);
        assert_eq!(autohide_decision(false, false, false, false, true, t0, t0 + AUTOHIDE_AFTER / 2, AUTOHIDE_AFTER), None);
        assert_eq!(autohide_decision(false, false, false, false, true, t0, t0 + AUTOHIDE_AFTER, AUTOHIDE_AFTER), Some(true));
        // the wait set to "at once" (Settings › Dock): down as soon as the pointer is away
        assert_eq!(autohide_decision(false, false, false, false, true, t0, t0, Duration::ZERO), Some(true));
        // hiding only for windows: nothing over the dock keeps it up, and the last window there going brings it back
        assert_eq!(autohide_decision(false, false, false, false, false, t0, t0 + AUTOHIDE_AFTER * 3, AUTOHIDE_AFTER), None, "nothing covers it");
        assert_eq!(autohide_decision(true, false, false, false, false, t0, t0, AUTOHIDE_AFTER), Some(false), "the window was closed or minimised");
        // and with the setting on it reserves no band
        let mut p = prefs(true, "");
        assert!(p.reserves());
        p.autohide = true;
        assert!(!p.reserves());
        // unless its room is kept: the band stays, and turning the switch tells the bands again
        let hidden = p.clone();
        p.keep_room = true;
        assert!(p.reserves());
        assert!(changes(&hidden, &p).reserve);
        p.reserve = false;
        assert!(!p.reserves(), "windows may go under the dock: there is no room to keep");
        p.shown_on = vec!["main".into()];
        assert!(!p.hides_on(None), "the main screen's dock stays shown");
        assert!(p.hides_on(Some("other")), "the other screens still hide theirs");
    }

    #[test]
    fn auto_hide_waits_for_the_pointer_to_stay_at_the_edge() {
        use super::edge_held;
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let wait = Duration::from_millis(300);
        // no wait set: at once, as before
        assert!(edge_held(Some(t0), t0, Duration::ZERO));
        // a wait: not while the pointer has only just got there, then once it has stayed
        assert!(!edge_held(Some(t0), t0 + Duration::from_millis(160), wait), "passing the edge on the way to a window's buttons");
        assert!(edge_held(Some(t0), t0 + wait, wait));
        // not at the edge: never, however long the wait has been over
        assert!(!edge_held(None, t0 + wait * 10, wait));
        assert!(!edge_held(None, t0, Duration::ZERO));
    }

    #[test]
    fn preferences_come_from_the_settings_trimmed() {
        let s = Settings { dock_reserve: false, dock_weather_city: "  Erzincan ".into(), ..Default::default() };
        assert_eq!(Prefs::of(&s), prefs(false, "Erzincan"));
        let d = Prefs::of(&Settings::default());
        assert!(d.reserve);
        assert!(d.city.is_empty());
    }

    #[test]
    fn the_switch_for_the_position_changes_the_weather_source_like_the_city_does() {
        let base = prefs(true, "Ankara");
        let located = Prefs { location: true, ..base.clone() };
        assert_eq!(changes(&base, &located), Changes { desktop_only: false, reserve: false, city: true, weather_unit: false, size: false, monitors: false, apps: false, side: false, side_size: false, status: false, search: false, autohide: false, opaque: false, magnify: false, opacity: false, font: false, position: false, app_icon: false, unified: false });
        assert_eq!(changes(&located, &located), Changes { desktop_only: false, reserve: false, city: false, weather_unit: false, size: false, monitors: false, apps: false, side: false, side_size: false, status: false, search: false, autohide: false, opaque: false, magnify: false, opacity: false, font: false, position: false, app_icon: false, unified: false });
        // off by default, and the settings carry it through
        assert!(!Prefs::of(&Settings::default()).location);
        assert!(Prefs::of(&Settings { dock_weather_location: true, ..Default::default() }).location);
    }

    #[test]
    fn only_what_changed_is_applied() {
        let base = prefs(true, "Ankara");
        assert_eq!(changes(&base, &base), Changes { desktop_only: false, reserve: false, city: false, weather_unit: false, size: false, monitors: false, apps: false, side: false, side_size: false, status: false, search: false, autohide: false, opaque: false, magnify: false, opacity: false, font: false, position: false, app_icon: false, unified: false });
        assert_eq!(changes(&base, &prefs(false, "Ankara")), Changes { desktop_only: false, reserve: true, city: false, weather_unit: false, size: false, monitors: false, apps: false, side: false, side_size: false, status: false, search: false, autohide: false, opaque: false, magnify: false, opacity: false, font: false, position: false, app_icon: false, unified: false });
        assert_eq!(changes(&base, &prefs(true, "İzmir")), Changes { desktop_only: false, reserve: false, city: true, weather_unit: false, size: false, monitors: false, apps: false, side: false, side_size: false, status: false, search: false, autohide: false, opaque: false, magnify: false, opacity: false, font: false, position: false, app_icon: false, unified: false });
        assert_eq!(changes(&base, &prefs(false, "")), Changes { desktop_only: false, reserve: true, city: true, weather_unit: false, size: false, monitors: false, apps: false, side: false, side_size: false, status: false, search: false, autohide: false, opaque: false, magnify: false, opacity: false, font: false, position: false, app_icon: false, unified: false });
        let still = Prefs { magnify: crate::settings::DockMagnify::Off, ..base.clone() };
        assert!(changes(&base, &still).magnify, "issue 2431: the running dock redraws the icons when magnification changes");
        let bigger = Prefs { size: crate::dock::size_pref::DockSizePref::from_permille(1200), ..base.clone() };
        assert_eq!(changes(&base, &bigger), Changes { desktop_only: false, reserve: false, city: false, weather_unit: false, size: true, monitors: false, apps: false, side: false, side_size: false, status: false, search: false, autohide: false, opaque: false, magnify: false, opacity: false, font: false, position: false, app_icon: false, unified: false });
        let custom_icon = Prefs { app_icon: Some(r"C:\icons\rf.ico".into()), ..base.clone() };
        assert_eq!(changes(&base, &custom_icon), Changes { desktop_only: false, reserve: false, city: false, weather_unit: false, size: false, monitors: false, apps: false, side: false, side_size: false, status: false, search: false, autohide: false, opaque: false, magnify: false, opacity: false, font: false, position: false, app_icon: true, unified: false });
        assert!(changes(&custom_icon, &base).app_icon, "clearing back to Default also reloads the dock icon");
        let custom_font = Prefs { font: Some("Consolas".into()), ..base.clone() };
        assert!(changes(&base, &custom_font).font);
    }

    /// What a window has before the first layout is the layout's own margins, times the dock's size factor.
    #[test]
    fn the_assumed_margins_follow_the_size() {
        use super::Insets;
        let m = Insets::assumed(Kind::Middle, 1.0);
        assert_eq!((m.margins, m.growth), ([44.0, 34.0, 44.0, 4.0], 40.0), "the default size is the dock as it was (34 above: `layout::WINDOW_HEADROOM`)");
        assert_eq!(Insets::assumed(Kind::Left, 1.0).margins, [4.0; 4]);
        let big = Insets::assumed(Kind::Middle, 1.4);
        assert!((big.margins[0] - 61.6).abs() < 1e-4 && (big.margins[1] - 47.6).abs() < 1e-4 && (big.growth - 56.0).abs() < 1e-4, "{big:?}");
    }

    #[test]
    fn a_dock_on_every_monitor_is_on_by_default_and_the_apps_are_on_every_dock() {
        let d = Prefs::of(&Settings::default());
        assert!(d.all_monitors, "on by default");
        assert_eq!(d.apps_where, crate::settings::DockAppsWhere::All);
        assert_eq!(d.apps_where.rule(), rf_win::dock::monitors::AppsWhere::Everywhere);
        assert_eq!(crate::settings::DockAppsWhere::Window.rule(), rf_win::dock::monitors::AppsWhere::WindowMonitor);
        // issue 907: everything on the main screen's dock, the windows' own screen elsewhere
        assert_eq!(crate::settings::DockAppsWhere::Main.rule_on(true), rf_win::dock::monitors::AppsWhere::Everywhere);
        assert_eq!(crate::settings::DockAppsWhere::Main.rule_on(false), rf_win::dock::monitors::AppsWhere::WindowMonitor);
        assert_eq!(crate::settings::DockAppsWhere::Window.rule_on(true), rf_win::dock::monitors::AppsWhere::WindowMonitor);
    }

    #[test]
    fn the_switch_and_the_apps_rule_are_changes_the_running_dock_acts_on() {
        let base = prefs(true, "Ankara");
        let off = Prefs { all_monitors: false, ..base.clone() };
        assert_eq!(changes(&base, &off), Changes { desktop_only: false, reserve: false, city: false, weather_unit: false, size: false, monitors: true, apps: false, side: false, side_size: false, status: false, search: false, autohide: false, opaque: false, magnify: false, opacity: false, font: false, position: false, app_icon: false, unified: false });
        let by_window = Prefs { apps_where: crate::settings::DockAppsWhere::Window, ..base.clone() };
        assert_eq!(changes(&base, &by_window), Changes { desktop_only: false, reserve: false, city: false, weather_unit: false, size: false, monitors: false, apps: true, side: false, side_size: false, status: false, search: false, autohide: false, opaque: false, magnify: false, opacity: false, font: false, position: false, app_icon: false, unified: false });
        let main_pins = Prefs { pins_main_only: true, ..base.clone() };
        assert_eq!(changes(&base, &main_pins), Changes { desktop_only: false, reserve: false, city: false, weather_unit: false, size: false, monitors: false, apps: true, side: false, side_size: false, status: false, search: false, autohide: false, opaque: false, magnify: false, opacity: false, font: false, position: false, app_icon: false, unified: false });
        assert_eq!(changes(&base, &base), Changes { desktop_only: false, reserve: false, city: false, weather_unit: false, size: false, monitors: false, apps: false, side: false, side_size: false, status: false, search: false, autohide: false, opaque: false, magnify: false, opacity: false, font: false, position: false, app_icon: false, unified: false });
        // the other desktops' windows (issue 5261): only when asked for, and then the apps are listed again
        assert!(!Prefs::of(&Settings::default()).all_desktops);
        assert_eq!(changes(&base, &Prefs { all_desktops: true, ..base.clone() }), changes(&base, &main_pins));
    }

    #[test]
    fn the_side_islands_height_and_the_right_islands_buttons_are_changes_the_running_dock_acts_on() {
        let base = prefs(true, "Ankara");
        assert!(changes(&base, &Prefs { window_titles: true, ..base.clone() }).apps, "task buttons lay the middle island out again");
        let tall = Prefs { side_tall: true, ..base.clone() };
        assert_eq!(changes(&base, &tall), Changes { desktop_only: false, reserve: false, city: false, weather_unit: false, size: false, monitors: false, apps: false, side: true, side_size: false, status: false, search: false, autohide: false, opaque: false, magnify: false, opacity: false, font: false, position: false, app_icon: false, unified: false });
        for other in [Prefs { other_same: false, ..base.clone() }, Prefs { other_size: 125, ..base.clone() }] {
            assert!(changes(&base, &other).size, "the other monitors' docks are laid out again");
        }
        let bigger_sides = Prefs { side_size: 125, ..base.clone() };
        assert_eq!(changes(&base, &bigger_sides), Changes { desktop_only: false, reserve: false, city: false, weather_unit: false, size: false, monitors: false, apps: false, side: false, side_size: true, status: false, search: false, autohide: false, opaque: false, magnify: false, opacity: false, font: false, position: false, app_icon: false, unified: false });
        let reordered = Prefs { status: [vec!["volume".into()], Vec::new()], ..base.clone() };
        assert_eq!(changes(&base, &reordered), Changes { desktop_only: false, reserve: false, city: false, weather_unit: false, size: false, monitors: false, apps: false, side: false, side_size: false, status: true, search: false, autohide: false, opaque: false, magnify: false, opacity: false, font: false, position: false, app_icon: false, unified: false });
        let hidden = Prefs { status: [Vec::new(), vec!["security".into()]], ..base.clone() };
        assert!(changes(&base, &hidden).status);
        // the joined Dock moves the side islands: the running one places them again
        assert!(changes(&base, &Prefs { unified: true, ..base.clone() }).unified);
        // off and untouched by default, and the settings carry them through
        let d = Prefs::of(&Settings::default());
        assert!(!d.side_tall && d.status == [Vec::<String>::new(), Vec::new()]);
        let s = Settings { dock_side_tall: true, dock_status_order: vec!["volume".into()], dock_status_hidden: vec!["eject".into()], ..Default::default() };
        assert_eq!((Prefs::of(&s).side_tall, Prefs::of(&s).status), (true, [vec!["volume".to_string()], vec!["eject".to_string()]]));
    }

    /// Tall side islands are the middle island's height at every moment: full, thin, and at every step between, to the pixel. The usual
    /// ones never move.
    #[test]
    fn tall_side_islands_are_as_low_as_the_middle_one_while_the_dock_is_thin() {
        use rf_win::dock::thin::{self, Squeeze};
        for unit in [1.0f32, 1.25, 1.5, 1.75, 2.0, 0.9, 1.4] {
            let full = layout::px(layout::MIDDLE_HEIGHT, unit);
            let thin_px = layout::px(layout::SIDE_HEIGHT, unit);
            assert_eq!(side_drop(true, full, unit, &Squeeze::FULL), 0, "unit {unit}");
            assert_eq!(side_drop(true, full, unit, &Squeeze::at(0.0)), full - thin_px, "the thin dock: the side islands' usual pixels, unit {unit}");
            let mut last = side_drop(true, full, unit, &Squeeze::at(0.0));
            for step in 1..=20 {
                let sq = Squeeze::at(step as f32 / 20.0);
                let drop = side_drop(true, full, unit, &sq);
                assert!(drop <= last && drop >= 0, "growing never lowers the glass: {drop} after {last}");
                // the same pixels the middle island's glass has (it rounds its height where it sets its region)
                assert_eq!(full - drop, thin::glass_height_px(&sq, unit, full as f32).round() as i32);
                last = drop;
            }
            assert_eq!(last, 0);
            for g in [0.0, 0.3, 1.0] {
                assert_eq!(side_drop(false, thin_px, unit, &Squeeze::at(g)), 0, "the usual side islands stay where they are");
            }
        }
    }

    /// A panel above a tall side island stands on the glass as it is drawn: the line over the island's row is the glass's own top edge
    /// at every size of the dock and of its side islands, thin, full and between, with no empty strip under it.
    #[test]
    fn a_panel_stands_on_the_glass_of_a_thin_dock_as_it_is_drawn() {
        use rf_win::dock::panel::{self, Side};
        use rf_win::dock::{grow, thin::Squeeze};
        let work = Rect::new(0, 0, 2560, 1392);
        for unit in [0.75f32, 0.85, 1.0, 1.25, 1.5, 2.0] {
            for side_unit in [unit, unit * 1.25] {
                let full = layout::px(layout::MIDDLE_HEIGHT, unit);
                let rest = Rect::new(2200, 1386 - full, 2548, 1386);
                for step in 0..=20 {
                    let drop = super::side_drop_for(true, full, unit, side_unit, &Squeeze::at(step as f32 / 20.0));
                    let glass = lowered_rect(rest, drop);
                    let at = panel::place(glass, (232.0, 80.0), 1.0, Side::Right, work);
                    let grown = grow::grown_rect(glass, at);
                    assert_eq!(glass.top - at.bottom, layout::px(panel::GAP, 1.0), "only the usual gap, unit {unit} side {side_unit} step {step}");
                    assert_eq!(grown.bottom, rest.bottom, "the bottom edge stays");
                    assert_eq!(grown.bottom - glass.top, full - drop, "the row under the line is the glass's height");
                }
            }
        }
    }

    #[test]
    fn band_thickness_and_side_drop_protect_enlarged_side_islands() {
        use rf_win::dock::thin::Squeeze;
        // default equal scales: matches the standard dock band (80 px at 100%, 56 px thin)
        assert_eq!(super::band_thickness_for(1.0, 1.0, false, false), 80);
        assert_eq!(super::band_thickness_for(1.0, 1.0, false, true), 56);
        assert_eq!(super::band_thickness_for(1.0, 1.0, true, false), 80);
        // smaller middle (75%: 60 px band) with larger side islands on bottom (150%: 72 px glass + 6 px margins = 78 px)
        assert_eq!(super::band_thickness_for(0.75, 1.5, false, false), 78);
        assert_eq!(super::band_thickness_for(0.75, 1.5, false, true), 78);
        // vertical right-edge dock at 75% middle with 125% side islands (90 px column + 6 px margins = 96 px), thin or not: the side
        // columns keep their width so that the date fits
        assert_eq!(super::band_thickness_for(0.75, 1.25, true, false), 96);
        assert_eq!(super::band_thickness_for(0.75, 1.25, true, true), 96);
        // tall side islands at 125% (60 px own height) inside a 100% middle dock (72 px full, 48 px thin):
        // going thin stops at 60 px so the enlarged side contents are never clipped
        let drop = super::side_drop_for(true, 72, 1.0, 1.25, &Squeeze::at(0.0));
        assert_eq!(72 - drop, 60);
    }

    /// A window snapped to a third of the screen beside the middle island does not lie under the usual dock; it does lie under a tall
    /// side island, so with tall side islands it makes the dock thin like any window under the full glass.
    #[test]
    fn with_tall_side_islands_a_window_beside_the_middle_island_is_under_the_full_glass_too() {
        use rf_win::dock::thin::docked_under;
        let work = Rect::new(0, 0, 2560, 1392);
        let widths = Widths { left: 330.0, middle: 600.0, right: 280.0 };
        let usual = layout::islands(work, 1.0, widths);
        let tall = layout::islands_with(work, 1.0, widths, layout::side_height(true));
        let left_third = Rect::new(0, 0, 853, 1392);
        assert!(!docked_under(left_third, work.bottom, super::full_glass_span(&usual, false), 12), "beside the usual dock: nothing lies on it");
        assert!(docked_under(left_third, work.bottom, super::full_glass_span(&tall, true), 12), "the tall left island would lie on its lowest rows");
        let span = super::full_glass_span(&tall, true);
        assert_eq!((span.left, span.right, span.top, span.bottom), (tall.left.left, tall.right.right, tall.middle.top, tall.middle.bottom));
        assert_eq!(super::full_glass_span(&tall, false), tall.middle);
    }

    #[test]
    fn a_lowered_glass_keeps_its_bottom_edge_and_never_turns_inside_out() {
        assert_eq!(lowered([4.0, 4.0, 300.0, 72.0], 0), [4.0, 4.0, 300.0, 72.0]);
        assert_eq!(lowered([4.0, 4.0, 300.0, 72.0], 24), [4.0, 28.0, 300.0, 48.0]);
        assert_eq!(lowered([4.0, 4.0, 300.0, 72.0], 500), [4.0, 76.0, 300.0, 0.0]);
        assert_eq!(lowered([4.0, 4.0, 300.0, 72.0], -3), [4.0, 4.0, 300.0, 72.0]);
        let r = Rect::new(10, 900, 310, 972);
        assert_eq!(lowered_rect(r, 24), Rect::new(10, 924, 310, 972));
        assert_eq!(lowered_rect(r, 0), r);
        assert_eq!(lowered_rect(r, 999).top, r.bottom);
    }

    #[test]
    fn a_layout_change_puts_away_the_panel_of_the_dock_that_moved_and_no_other() {
        let second = MonId(1);
        let third = MonId(2);
        // a panel on the home dock: only a change of the primary monitor moves it
        assert!(panel_is_hit(MonId::HOME, true, &[]));
        assert!(!panel_is_hit(MonId::HOME, false, &[second]), "another monitor's change leaves the home dock's panel where it is");
        // a panel on a secondary dock: only a change of its own monitor
        assert!(panel_is_hit(second, false, &[second]));
        assert!(!panel_is_hit(second, true, &[third]), "the primary monitor's change leaves a panel on the second monitor");
        assert!(!panel_is_hit(second, false, &[]));
    }

    #[test]
    fn the_home_dock_is_number_zero_and_is_the_only_one_that_is() {
        use super::MonId;
        assert!(MonId::HOME.is_home());
        assert!(!MonId(1).is_home());
        assert_eq!(MonId::HOME, MonId(0));
    }

    /// A secondary dock's islands are laid out by the same pure functions from its monitor's rectangle: on the user's portrait monitor
    /// (1440 x 2560 at 100 %, to the right of the primary one and 618 px above its top edge) the three islands stand on its bottom and
    /// inside it, and no window reaches into the neighbour.
    #[test]
    fn a_secondary_monitors_islands_stand_on_its_own_bottom_inside_it() {
        use rf_win::dock::monitors::Search;
        let monitor = Rect::new(2560, -618, 4000, 1942);
        let work = monitor;
        let widths = Widths { left: crate::dock::plan::left_width_secondary(Search::Field), middle: 600.0, right: crate::dock::plan::right_width_secondary(80.0, true) };
        let g = geo(monitor, work, 1.0);
        let islands = layout::islands(work, 1.0, widths);
        assert_eq!(islands.left.bottom, 1942 - 4, "4 px above the monitor's bottom edge");
        assert_eq!(islands.left.left, 2560 + 12);
        assert_eq!(islands.right.right, 4000 - 12);
        let placements = layout::placements(&islands, monitor, 1.0, false);
        for p in [placements.left, placements.middle, placements.right] {
            assert!(monitor.covers(&p.window), "a window reaches into the next monitor: {p:?}");
            assert!(p.window.covers(&p.glass));
        }
        // and the primary monitor's layout is not the secondary's: they are worked out apart, each from its own rectangle
        let primary = Rect::new(0, 0, 2560, 1440);
        let home = geo(primary, primary, 1.0);
        assert_eq!(home.glass(Kind::Left).left, 12);
        assert_eq!(g.glass(Kind::Left).left, 2560 + 12);
    }

    #[test]
    fn a_new_modification_time_means_read_again() {
        let t = UNIX_EPOCH + Duration::from_secs(100);
        assert!(!file_changed(Some(t), Some(t)));
        assert!(file_changed(Some(t), Some(t + Duration::from_secs(1))));
        assert!(file_changed(None, Some(t)), "the file appeared");
        assert!(file_changed(Some(t), None), "the file went");
        assert!(!file_changed(None, None));
    }

    /// The layout of a monitor of `monitor` px whose work area ends `taskbar` px above its bottom, as the host works it out.
    fn geo(monitor: Rect, work: Rect, scale: f32) -> Geo {
        let widths = Widths { left: 330.0, middle: 600.0, right: 280.0 };
        let islands = layout::islands(work, scale, widths);
        Geo { scale, unit: scale, side_unit: scale, islands, placements: layout::placements(&islands, monitor, scale, false), growth_px: layout::growth_room(&islands, scale), slack_px: 0, merged: false, area_width: work.width() }
    }

    /// The Start panel (its real size, `START_SIZE`: 642 x 720) over the left island and the control centre (360 x 400) over the right one, placed from the glass.
    fn panels(g: &Geo, work: Rect) -> (Rect, Rect) {
        (
            panel_geo::place(g.glass(Kind::Left), crate::dock::panel::START_SIZE, g.scale, Side::Left, work),
            panel_geo::place(g.glass(Kind::Right), (360.0, 400.0), g.scale, Side::Right, work),
        )
    }

    /// The islands' windows are larger than their glass. A panel opens 8 px above the GLASS and lines up with its edge; placed from
    /// the window's rectangle it would sit 4 px too low and 4 px out to the side, over the invisible margin.
    #[test]
    fn a_panel_is_placed_from_the_glass_and_not_from_the_larger_window_at_100_percent() {
        let (monitor, work) = (Rect::new(0, 0, 1920, 1080), Rect::new(0, 0, 1920, 1032));
        let g = geo(monitor, work, 1.0);
        assert_eq!(g.glass(Kind::Left), Rect::new(12, 980, 342, 1028));
        assert_eq!(g.placement(Kind::Left).window, Rect::new(8, 976, 346, 1032), "the window is 4 px larger on every side");
        let (start, cc) = panels(&g, work);
        // 8 px above the glass's top edge (980), lined up with its left edge (12)
        assert_eq!(start, Rect::new(12, 252, 654, 972));
        assert_eq!(start.bottom, g.glass(Kind::Left).top - 8);
        // 8 px above the right glass (top 980), its right edge (1908)
        assert_eq!(g.glass(Kind::Right), Rect::new(1628, 980, 1908, 1028));
        assert_eq!(cc, Rect::new(1548, 572, 1908, 972));
        // from the windows' rectangles the numbers would be wrong
        let wrong = panel_geo::place(g.placement(Kind::Left).window, crate::dock::panel::START_SIZE, 1.0, Side::Left, work);
        assert_ne!(wrong, start);
        assert_eq!((wrong.left, wrong.bottom), (8, 968));
    }

    #[test]
    fn a_panel_is_placed_from_the_glass_and_not_from_the_larger_window_at_150_percent() {
        let (monitor, work) = (Rect::new(0, 0, 2880, 1620), Rect::new(0, 0, 2880, 1548));
        let g = geo(monitor, work, 1.5);
        assert_eq!(g.glass(Kind::Left), Rect::new(18, 1470, 513, 1542));
        assert_eq!(g.placement(Kind::Left).window, Rect::new(12, 1464, 519, 1548), "the window is 6 px (4 logical) larger on every side");
        let (start, cc) = panels(&g, work);
        // 12 px (8 logical) above the glass, 963 x 1080 (642 x 720 logical)
        assert_eq!(start, Rect::new(18, 378, 981, 1458));
        assert_eq!(start.bottom, g.glass(Kind::Left).top - 12);
        assert_eq!(g.glass(Kind::Right), Rect::new(2442, 1470, 2862, 1542));
        assert_eq!(cc, Rect::new(2322, 858, 2862, 1458));
        assert_eq!(cc.right, g.glass(Kind::Right).right, "lined up with the glass's right edge");
        let wrong = panel_geo::place(g.placement(Kind::Right).window, (360.0, 400.0), 1.5, Side::Right, work);
        assert_ne!(wrong, cc);
    }

    /// A 2560 x 1440 monitor at 100 %: with the 48 px taskbar (work area 1392 high) and with an auto-hiding one (the work area is the
    /// whole monitor, so the glass floats 4 px above the screen's edge and the window's lower margin is 4 px, not more).
    #[test]
    fn a_panel_is_placed_from_the_glass_on_a_2560_by_1440_monitor() {
        let monitor = Rect::new(0, 0, 2560, 1440);
        let work = Rect::new(0, 0, 2560, 1392);
        let g = geo(monitor, work, 1.0);
        assert_eq!(g.glass(Kind::Left), Rect::new(12, 1340, 342, 1388));
        assert_eq!(g.placement(Kind::Left).window, Rect::new(8, 1336, 346, 1392));
        let (start, cc) = panels(&g, work);
        // 8 px above the glass's top (1340), lined up with its left edge (12)
        assert_eq!(start, Rect::new(12, 612, 654, 1332));
        assert_eq!(g.glass(Kind::Right), Rect::new(2268, 1340, 2548, 1388));
        assert_eq!(cc, Rect::new(2188, 932, 2548, 1332), "lined up with the right glass's right edge");

        let g = geo(monitor, monitor, 1.0);
        assert_eq!(g.glass(Kind::Left), Rect::new(12, 1388, 342, 1436));
        assert_eq!(g.placement(Kind::Left).window, Rect::new(8, 1384, 346, 1440));
        let (start, cc) = panels(&g, monitor);
        assert_eq!(start, Rect::new(12, 660, 654, 1380));
        assert_eq!(cc, Rect::new(2188, 980, 2548, 1380));
    }

    #[test]
    fn the_shared_island_is_opt_in() {
        assert!(!Prefs::of(&Settings::default()).merge_left);
        assert!(!Prefs::of(&Settings::parse_lenient_pub("theme = \"dark\"\n").unwrap()).merge_left);
        assert!(Prefs::of(&Settings::parse_lenient_pub("dock_merge_left = true\n").unwrap()).merge_left);
        let one_bar = Settings { dock_merge_left: true, dock_backdrop_always: true, ..Default::default() };
        assert!(!Prefs::of(&one_bar).merge_left);
    }

    /// A low dock's icons stand close together: the chosen space is between Start and the row as it is drawn, not as wide as it could be.
    #[test]
    fn start_stands_the_chosen_space_before_the_row_of_a_low_dock() {
        let work = Rect::new(0, 0, 5120, 2160);
        let mon = rf_win::dock::MonitorInfo { handle: 1, rect: work, work, dpi: 96 };
        let widths = Widths { left: 280.0, middle: 1700.0, right: 280.0 };
        let geo = |saving: f32, apps_left: bool, centre: Option<f32>, middle: f32| {
            super::geo_for(&mon, work, Widths { middle, ..widths }, saving, 1.5, 1.5, false, apps_left, centre, layout::DockEdge::Bottom, false, false)
        };
        for apps_left in [false, true] {
            for space in [8.0, 30.0] {
                let g = geo(520.0, apps_left, Some(space), 1700.0);
                let (left, middle) = (g.glass(Kind::Left), g.glass(Kind::Middle));
                assert_eq!(g.slack_px, 390);
                assert_eq!(middle.width(), 2550, "the row in the window keeps its full width");
                assert_eq!(middle.left + g.slack_px - left.right, layout::px(space, 1.5), "apps left {apps_left}, space {space}");
                if apps_left {
                    assert_eq!(left, geo(0.0, true, Some(space), 1700.0).glass(Kind::Left), "Start stays at the edge");
                } else {
                    assert!((left.left + middle.right - g.slack_px - work.width()).abs() <= 1, "the two are centred as they are drawn");
                }
            }
        }
        // a short left island and a long row: the window stays on its monitor, and the row is where it should be
        let g = super::geo_for(&mon, work, Widths { left: 60.0, ..widths }, 520.0, 1.5, 1.5, false, true, Some(8.0), layout::DockEdge::Bottom, false, false);
        assert!(g.glass(Kind::Middle).left < 0);
        assert_eq!(g.placement(Kind::Middle).window.left, 0);
        assert_eq!(g.glass(Kind::Middle).left + g.slack_px - g.glass(Kind::Left).right, 12);
        // the apps in the middle by themselves, and a row that has no room even when low, are placed as ever
        assert_eq!(geo(520.0, false, None, 1700.0), geo(0.0, false, None, 1700.0));
        assert_eq!(geo(520.0, false, Some(8.0), 4000.0), geo(0.0, false, Some(8.0), 4000.0));
    }

    #[test]
    fn the_shared_start_anchor_uses_the_leading_row_on_a_scaled_secondary_monitor() {
        let work = Rect::new(-1800, -200, 0, 800);
        let mon = rf_win::dock::MonitorInfo { handle: 2, rect: work, work, dpi: 144 };
        let widths = Widths { left: 280.0, middle: 200.0, right: 130.0 };
        for edge in [layout::DockEdge::Bottom, layout::DockEdge::Right] {
            let g = super::geo_for(&mon, work, widths, 0.0, 1.0, 0.9, false, false, None, edge, false, true);
            let glass = g.glass(Kind::Middle);
            let gap = layout::px(panel_geo::GAP, g.scale);
            let row = crate::dock::plan::leading_rect(glass, edge, widths.left, g.unit);
            // Both the keyboard and the row button use this same anchor, not the unused left placement or the app cells.
            let popup = panel_geo::place_on_edge(row, (320.0, 300.0), g.scale, Side::Left, work, edge);
            if edge == layout::DockEdge::Right {
                assert_eq!(row.height(), 420);
                assert_eq!(popup.top, glass.top);
                assert_eq!(popup.right, glass.left - gap);
                assert!(!row.contains(glass.left + 10, row.bottom + 5));
            } else {
                assert_eq!(row.width(), 420);
                assert_eq!(popup.left, glass.left);
                assert_eq!(popup.bottom, glass.top - gap);
                assert!(!row.contains(row.right + 5, glass.top + 10));
            }
            assert_eq!(row.left, glass.left);
            assert_eq!(row.top, glass.top);
            assert!(glass.covers(&row));
            assert_eq!((g.islands.left.width(), g.islands.left.height()), (0, 0));
        }
    }

    /// The click on an island's own button is not "outside" the panel: the glass is what is kept, and the rest of the window (a margin that
    /// the window region lets the pointer through) is another program's.
    #[test]
    fn a_click_on_the_glass_is_the_islands_own_and_one_on_its_margin_is_outside() {
        let (monitor, work) = (Rect::new(0, 0, 1920, 1080), Rect::new(0, 0, 1920, 1032));
        let g = geo(monitor, work, 1.0);
        let (start, _) = panels(&g, work);
        let keep = g.glass(Kind::Left);
        let outside = |x, y| panel_geo::outside_click(false, true, (x, y), start, keep);
        assert!(!outside(100, 1000), "on the logo or the field: the island's button toggles the panel itself");
        assert!(outside(9, 1000), "on the margin, outside the glass (the window is there, the glass is not)");
        assert!(outside(1500, 100), "elsewhere");
        assert!(!outside(300, 500), "on the panel");
    }

    #[test]
    fn adaptive_tone_timer_runs_only_while_setting_is_enabled() {
        use super::{ToneWatchAct, tone_watch_action};
        assert!(!Settings::default().dock_adaptive_tone, "adaptive tone is off by default");
        assert_eq!(tone_watch_action(false, false), ToneWatchAct::Keep, "stays stopped while off");
        assert_eq!(tone_watch_action(true, false), ToneWatchAct::Start, "starts when turned on");
        assert_eq!(tone_watch_action(true, true), ToneWatchAct::Keep, "keeps running while on");
        assert_eq!(tone_watch_action(false, true), ToneWatchAct::StopAndRevert, "stops and reverts when turned off");
    }

    #[test]
    fn only_the_latest_visibility_update_runs_for_a_monitor() {
        use std::cell::Cell;
        use super::{is_current_gen, next_gen};

        let counter = Cell::new(0);
        let first = next_gen(&counter);
        let second = next_gen(&counter);
        assert!(!is_current_gen(first, counter.get()), "an older visibility update is skipped after a newer one");
        assert!(is_current_gen(second, counter.get()), "the latest visibility update runs");

        let wrapped = Cell::new(u64::MAX);
        let after_wrap = next_gen(&wrapped);
        assert_eq!(after_wrap, 0, "the generation counter wraps cleanly after u64::MAX");
        assert!(is_current_gen(after_wrap, wrapped.get()), "the wrapped latest update still runs");
    }

    #[test]
    fn stopped_slide_home_placement_survives_a_superseded_visibility_update() {
        use super::next_home_pending;

        assert!(next_home_pending(false, false, true), "stopping a slide records that islands must return home");
        assert!(next_home_pending(true, false, false), "a newer non-leaving update keeps the pending home placement");
        assert!(!next_home_pending(true, true, false), "a new tuck slide owns window positions and clears pending home");
        assert!(!next_home_pending(false, false, false), "no home placement is queued when no slide was stopped");
    }
}
