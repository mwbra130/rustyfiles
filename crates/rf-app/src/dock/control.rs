//! Starting and stopping the dock process from the main rustyfiles, and the dock's side of that conversation.
//!
//! The dock is its own process (`rustyfiles.exe --dock`), a single instance of its own group ("rustyfiles-dock": a named mutex and a
//! named pipe, the same plumbing the main app uses, with the settings-folder suffix so a test copy has a dock of its own). The pipe is
//! also how it is found and told things: a one-word message per line.
//!
//! * `ping`    - "are you there?" (the answer is only that the pipe could be written to)
//! * `reload`  - the settings file changed: read it again
//! * `stop`    - undo everything and exit
//! * `restart` - stop as for `stop`, and start again at once (`rustyfiles --shell-restart`): as the Windows shell the guard starts
//!   it again (exit code 77, which the guard does not count as a crash); beside Explorer it starts a new dock itself
//! * `size <stamp> <permille> <0|1>` - the Dock page's slider moved (1: it was let go): follow it now, without waiting for the file
//!   (`rf_win::dock::size_live`)
//! * `--start` - open Start, or close it when it is open (`rustyfiles --start`, [`hand_over_start`], issue 8438)
//! * `pin-path <path>` - pin this shortcut file in the dock's Start ([`pin_path`], issue 4730)
//!
//! The dock KEEPS RUNNING when rustyfiles' window closes or rustyfiles quits: it is the user's taskbar. It stops only when the
//! switch in Settings goes off (a `stop` message), when it is asked to from outside the same way, or when Windows ends the session.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::settings::Settings;

/// The single-instance group of the dock.
pub const APP: &str = "rustyfiles-dock";

/// `rustyfiles.exe --start`: the running dock opens its Start, or closes it (issue 8438).
pub const START_ARG: &str = "--start";

/// What a message on the dock's pipe asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Stop,
    /// Stop and start again (`rustyfiles --shell-restart`).
    Restart,
    Reload,
    /// `rustyfiles --snip` was started while this dock runs: the snip is taken here (issue 2810).
    Snip,
    /// `rustyfiles --start` was started while this dock runs: open Start, or close it (issue 8438).
    Start,
    /// The size slider moved or was let go.
    Size(rf_win::dock::size_live::Msg),
    /// A test run only (a dock started with `RUSTYFILES_TOASTS_FAKE`, whose notifications are made up): open or close the bell's
    /// panel. The bell itself follows the real pointer and buttons, so a script cannot press it.
    ToggleNotifications,
    /// A test run only (as `ToggleNotifications`): open or close the clock's panel, which follows the real pointer too.
    ToggleCalendar,
    /// A test run only (as `ToggleNotifications`): open or close Start, whose button follows the real pointer too.
    ToggleStart,
    /// "ping", the hello of a second `--dock` launch, or anything unknown: nothing to do.
    Nothing,
}

pub fn parse_command(line: &str) -> Command {
    match line.trim() {
        "stop" => Command::Stop,
        "restart" => Command::Restart,
        "reload" => Command::Reload,
        crate::snip::ARG => Command::Snip,
        START_ARG => Command::Start,
        "notifications" if rf_win::toasts::fake_from_env().is_some() => Command::ToggleNotifications,
        "calendar" if rf_win::toasts::fake_from_env().is_some() => Command::ToggleCalendar,
        "start" if rf_win::toasts::fake_from_env().is_some() => Command::ToggleStart,
        other => rf_win::dock::size_live::parse_message(other).map_or(Command::Nothing, Command::Size),
    }
}

/// `--start`: asks the running dock for its Start and says whether one answered. A Windows key sent by another program (remote desktop,
/// the on-screen keyboard) is left to Windows on purpose, so those need a command of their own to reach our Start (issue 8438).
pub fn hand_over_start() -> bool {
    // (this process was started by the user's key, so it may come to the front; the dock may not unless it is given that right, and
    // Start needs the keyboard)
    rf_win::look::win::allow_any_foreground();
    rf_win::single_instance::send_to(APP, START_ARG)
}

const PIN_PATH: &str = "pin-path ";

/// Asks the dock to pin a file in its Start. False: no dock answers. A pipe write: not on the UI thread.
pub fn send_pin_path(path: &std::path::Path) -> bool {
    rf_win::single_instance::send_to(APP, &format!("{PIN_PATH}{}", path.display()))
}

/// The file such a message names (not a [`Command`], which is `Copy` and holds no path).
pub fn pin_path(line: &str) -> Option<std::path::PathBuf> {
    line.trim().strip_prefix(PIN_PATH).map(Into::into)
}

/// What the main rustyfiles does about the dock for a given setting and a given state of the world.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Start,
    Stop,
    /// Running and wanted: tell it to read the settings again (a city or the reserved space may have changed).
    Reload,
    Nothing,
}

pub fn plan(wanted: bool, running: bool) -> Step {
    match (wanted, running) {
        (true, false) => Step::Start,
        (true, true) => Step::Reload,
        (false, true) => Step::Stop,
        (false, false) => Step::Nothing,
    }
}

/// `RUSTYFILES_NO_DOCK=1`: this rustyfiles never starts or stops a dock (automated runs, a second copy for testing).
fn disabled_by_environment() -> bool {
    std::env::var_os("RUSTYFILES_NO_DOCK").is_some_and(|v| !v.is_empty() && v != "0")
}

/// Whether this process may send the size slider's numbers to a dock: not a side process, not when `RUSTYFILES_NO_DOCK` is set, and not
/// when `RUSTYFILES_CONFIG_DIR` is (a test copy). WHY THE LAST: the pipe's name is the same for every copy, so a test copy would resize
/// the user's own dock with a number from its own test settings, and the user's dock, reading its real file, would keep that number for
/// a while. `sync_process` only asks the dock to read the file again, which can do no such harm.
pub fn may_send_size() -> bool {
    may_send_size_in(crate::background::side_process(), disabled_by_environment(), std::env::var_os("RUSTYFILES_CONFIG_DIR").is_some_and(|d| !d.is_empty()))
}

fn may_send_size_in(side_process: bool, no_dock: bool, config_dir_override: bool) -> bool {
    !side_process && !no_dock && !config_dir_override
}

/// Whether a dock process answers on its pipe right now.
pub fn is_running() -> bool {
    rf_win::single_instance::send_to(APP, "ping")
}

/// Starts the process. It outlives this one (its own process group, no console).
fn start_process() -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    let exe = std::env::current_exe()?;
    std::process::Command::new(exe)
        .arg(super::ARG)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .map(|_| ())
}

/// One decision at a time (the start-up thread and the settings thread may both come here).
static BUSY: Mutex<()> = Mutex::new(());

/// When this process last started a dock, and what that dock was told to read: a process that has just been started has no pipe
/// yet, and the "turn it off" that comes in that window must still reach it.
struct Told {
    started: Option<Instant>,
    keys: Option<Keys>,
}

static TOLD: Mutex<Told> = Mutex::new(Told { started: None, keys: None });

/// The settings the dock process acts on. A save that changes none of them does not need the dock to read the file again. The look of
/// the glass (the four HyperGlass sliders), the growth of the icons and the animations setting are the dock's too: it draws its own
/// glass with the engine's process-wide look and decides by the animations setting whether sizes ease or jump.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keys {
    pub backdrop_hide_maximized: bool,
    pub weather_colors: bool,
    pub start_icon: String,
    pub monitor_brightness: bool,
    pub volume_preview_sound: bool,
    pub volume_right_click_menu: bool,
    pub cc_windows_button: bool,
    pub cc_hidden: Vec<String>,
    pub language_hint: bool,
    pub autohide: bool,
    pub autohide_windows: bool,
    pub autohide_search: bool,
    pub autohide_delay: u8,
    pub autohide_slide: bool,
    pub start_main_only: bool,
    pub calendar_url: String,
    pub reveal_delay: u8,
    pub opaque: bool,
    pub opacity: Option<u8>,
    pub adaptive_tone: bool,
    pub performance: bool,
    /// The saved width is a float. Compare its bits so the key remains Eq.
    pub left_width: u32,
    pub switcher_hover_selects: bool,
    pub switcher_leave_grave: bool,
    pub switcher_this_monitor: bool,
    pub leave_win_shift_s: bool,
    pub leave_win_v: bool,
    pub leave_digits: bool,
    pub switcher_glass: bool,
    pub app_badges: bool,
    pub attention_bounce: bool,
    pub ignore_attention: bool,
    pub lively: bool,
    pub animation_speed: u8,
    pub lock_icons: bool,
    pub preview_near: bool,
    pub fullscreen_ignored_apps: String,
    pub search: crate::settings::DockSearch,
    pub search_hypersearch: bool,
    pub win_search: bool,
    pub scroll_volume: bool,
    pub scroll_volume_overall: bool,
    pub scroll_volume_anywhere: bool,
    pub scroll_volume_step: u8,
    pub hyperisland_lock_keys: bool,
    pub hyperisland_hide_music_fullscreen: bool,
    pub shell_volume_indicator: bool,
    pub preview_middle_close: bool,
    pub middle_click_end_task: bool,
    pub open_on_clicked_monitor: bool,
    pub minimize_flight: bool,
    pub shell_taskbar_fully_hidden: bool,
    pub quick_search_recent: bool,
    pub quick_search_bookmarks: bool,
    pub web_search: crate::settings::WebSearch,
    pub hypertask_key: bool,
    pub hypersnip_snip: bool,
    pub snip_autosave: bool,
    pub snip_sound: bool,
    pub reserve: bool,
    pub position: crate::settings::DockPosition,
    pub city: String,
    /// The weather from the PC's position: the running dock must start (or stop) asking Windows for it.
    pub weather_location: bool,
    /// Show the dock's weather temperature in Fahrenheit instead of Celsius (issue 3632).
    pub weather_fahrenheit: bool,
    /// Frost, tint, refraction, saturation.
    pub look: [u8; 4],
    pub magnify: crate::settings::DockMagnify,
    pub animations: crate::settings::AnimPref,
    /// Whether the logo and the search field open our own Start panel, and the right island's symbols our own control centre: the dock
    /// reads both from the file when it opens a panel, so a switch in Settings must reach it.
    pub own_start: bool,
    pub emoji_panel: bool,
    pub emoji_panel_stay_open: bool,
    pub emoji_look: Option<(crate::settings::Lang, Option<String>, u16, crate::settings::MenuMaterial)>,
    pub shell_clip_panel: bool,
    pub clip_keep_pins: bool,
    pub own_control_centre: bool,
    /// A click on the volume symbol opens the control centre with its mixer open: read from the settings at the click.
    pub volume_mixer: bool,
    /// The clock opens our own calendar and the bell our own notification panel (else Win+N): read from the file when they open.
    pub own_calendar: bool,
    pub calendar_weeks: bool,
    pub own_notifications: bool,
    /// The right island's own buttons: their order and which are hidden. The island draws them from the settings it holds.
    pub status: [Vec<String>; 2],
    /// The side islands are as tall as the middle one: the running dock lays its islands out again.
    pub side_tall: bool,
    /// The New Year's decorations on the Dock (snow on the islands; `seasonal::dock_decorated`, so that keeping them off the Dock alone
    /// redraws it too): the islands are drawn again.
    pub seasonal: bool,
    pub side_same: bool,
    pub side_size: u8,
    /// The docks on the other monitors have the main one's size, or their own.
    pub other_same: bool,
    pub other_size: u8,
    /// The compact tray: the running dock lays its tray strip out again.
    pub tray_compact: bool,
    pub tray_wide: bool,
    /// The tray in two rows: the same.
    pub tray_two_rows: bool,
    pub tray_chevron_left: bool,
    /// Every tray icon in the strip: the running dock lays its tray strip out again (no cap, no hidden-icons panel).
    pub tray_all_icons: bool,
    /// The "Show desktop" strip and the names under the icons: the islands are drawn again.
    pub show_desktop: bool,
    /// The clock's seconds: the right island's clock changes its text and its pace.
    pub clock_seconds: bool,
    /// The Start logo's rounder corners: the left island is drawn again.
    pub start_logo_round: bool,
    /// The clock without its date line: the island's width and the clock's lines follow it.
    pub clock_hide_date: bool,
    /// Hide the notification bell on the Dock (issue 8332).
    pub hide_bell: bool,
    /// The battery's percentage and colour: the right island is drawn again.
    pub battery_level: bool,
    pub battery_block: bool,
    /// The speed beside the network symbol: the right island starts or stops reading it.
    pub network_speed: bool,
    pub volume_bar: bool,
    pub network_brightness: bool,
    pub clock_clips: bool,
    pub labels: bool,
    pub pins_left: bool,
    /// The bottom dock's apps beside Start and search (issue 2004): the islands are laid out again.
    pub apps_left: bool,
    /// The space between the bottom dock's left island and the apps, when they are centred together (issue 971) or the apps are on
    /// the left (issue 3158): the islands are laid out again.
    pub left_centre: Option<u8>,
    pub merge_left: bool,
    /// The previews and the menu of the middle island's icons: read from the file when they are asked for.
    pub hover_previews: bool,
    /// HyperIsland: the running dock starts or stops it when it reads the file.
    pub hyperisland: bool,
    pub app_menu: bool,
    /// The rows hidden from that menu.
    pub app_menu_hidden: Vec<String>,
    /// The rows hidden from the empty glass's menu.
    pub menu_hidden: Vec<String>,
    /// A middle click on a running app's icon closes it instead of starting another instance: read from the file when the click
    /// comes.
    pub middle_click_close: bool,
    /// A click on the icon of the app in front goes to its next window: read from the file when the click comes.
    pub click_next_window: bool,
    /// The room between the islands opens the dock's menu on a right click: the running dock makes or removes the windows for it.
    pub gap_menu: bool,
    /// A click between two icons does not wait for a second one: the running dock reads it when the click comes.
    pub gap_click_at_once: bool,
    pub hide_volume_popup: bool,
    pub preview_controls: bool,
    /// The middle island is thin while a window is maximised: the running dock starts or stops following the windows when it reads the file.
    pub thin_when_maximized: bool,
    /// Keep a maximised dock thin while the pointer is over it: the running dock changes its thin-state rule on reload.
    pub keep_thin_on_hover: bool,
    pub thin_when_idle: bool,
    /// The middle island always as low as the side islands: the running dock changes its thin-state rule on reload.
    pub middle_low: bool,
    /// The thin middle island is also narrower (issue 998): the running dock lays itself out again when it reads the file.
    pub compact_when_thin: bool,
    /// The One bar's task buttons with window titles: the middle island lays itself out again.
    pub window_titles: bool,
    /// Backdrop strip behind the Dock while a window is maximised and space is reserved.
    pub maximized_backdrop: crate::settings::DockMaximizedBackdrop,
    /// Keep the backdrop bar active even without a maximised window (issue 984).
    pub backdrop_always: bool,
    pub unified: bool,
    /// The emoji panel follows the app theme even when the One bar uses its own colours.
    pub app_theme: Option<(crate::settings::ThemePref, String, String, crate::settings::BackdropPref)>,
    /// The Start panel's "Önerilenler" section: read from the settings when the panel opens.
    pub start_recommended: bool,
    pub search_history: bool,
    pub search_home: bool,
    /// Restart and Shut down skip the confirmation question in the Start panel and Dock menu (issue 3196): read when an item is chosen.
    pub power_skip_confirmation: bool,
    pub start_app_overview: bool,
    /// The Start panel grows out of the left island: read from the settings when the panel opens.
    pub start_grow: bool,
    /// The Start panel's size (percent): read from the settings when the panel opens.
    pub start_size: u8,
    /// The dock's size: the islands, the icons and everything else change with it, so the running dock must read the file again.
    pub size: super::size_pref::DockSizePref,
    /// A dock on every monitor, and which dock shows which app: the running dock opens or closes the other monitors' docks and filters
    /// its apps when it reads the file.
    pub all_monitors: bool,
    pub apps_where: crate::settings::DockAppsWhere,
    pub pins_main_only: bool,
    /// The other virtual desktops' windows too: the running dock lists its apps again.
    pub all_desktops: bool,
    /// The middle island's places, ignored apps and line between pinned and running apps: the island is built again when they change.
    pub middle_shape: (bool, bool, bool, String, bool, bool, bool),
    /// What the Task Manager place starts, and so its icon (issue 6649).
    pub task_manager: (bool, String),
    /// Which of the dock's six parts run (`parts::run_flags`), in this order: desktop cover, hiding Windows' taskbar, the Windows key,
    /// Alt+Tab, the tray host, the volume keys. The dock starts or stops each of them when it reads the file, so the reload must not wait for its 5 s
    /// look at the file's date. These are the RESULT of the one switch and each part's own value, so the one switch moves all five.
    pub shell: [bool; 6],
    /// Desktop only (`desktop_only`): the islands go away or come back when it changes, so the reload must not wait.
    pub desktop_only: bool,
    /// The islands' corner radius: the running dock lays its islands out again.
    pub corner_radius: u8,
    /// The corners of the panels, read when one opens, and of the search field, which the islands draw again.
    pub panel_corners: (u8, u8),
    pub edge_gap: u8,
    /// The gap between the middle island's icons (issue 3197): the running dock lays its islands out again.
    pub icon_gap: u8,
    /// The previews' size: read when a preview opens.
    pub preview_size: u8,
    pub preview_open_ms: u16,
    pub preview_switch_ms: u16,
    /// How long a hover preview stays after the pointer leaves the icon or preview (issue 6202): applied to the running dock immediately.
    pub preview_close_ms: u16,
    /// Transparent desktop cover + shell-mode wallpaper host (issues #1310, #961, #332): must reach the running cover immediately.
    pub desktop_live_wallpaper: bool,
    /// Whether the band stays reserved while the dock hides itself: the running dock reserves it or gives it back at once.
    pub keep_room: bool,
    /// Screens whose dock stays while the others hide (`Settings::dock_autohide_shown_on`).
    pub shown_on: Vec<String>,
    /// Pointer motion blur: its switch and three sliders. While the Dock is on, its process owns the helper (`cursor_blur::owner`), so
    /// a change made in the file manager's Settings reaches the helper only through this reload, not 5 s later at the dock's look at
    /// the file's date.
    pub cursor_blur: (bool, u8, u8, u8, bool, bool, u8),
    /// The shadow under the icons: read when the islands are drawn.
    pub icon_shadow: bool,
    /// The task buttons' title size: read when the middle island is drawn.
    pub window_title_size: u8,
    /// The Dock's text colour: the islands are drawn again with it.
    pub text_color: String,
    /// The mark of the app in front is drawn in Windows' accent colour (`dock_active_accent`).
    pub active_accent: bool,
    /// The font the Dock is written in: the file manager's, or Windows' own (`dock_windows_font`).
    pub font: Option<String>,
    /// rustyfiles' chosen app icon (Settings › Appearance › App icon): the Dock reloads its icon immediately (issue #4891).
    pub app_icon: Option<String>,
}

impl Keys {
    pub fn of(s: &Settings) -> Keys {
        Keys {
            backdrop_hide_maximized: s.dock_backdrop_hide_maximized,
            weather_colors: s.dock_weather_colors,
            start_icon: s.dock_start_icon.clone(),
            monitor_brightness: s.dock_monitor_brightness,
            volume_preview_sound: s.dock_volume_preview_sound,
            volume_right_click_menu: s.dock_volume_right_click_menu,
            cc_windows_button: s.dock_cc_windows_button,
            cc_hidden: s.dock_cc_hidden.clone(),
            language_hint: s.dock_language_hint,
            autohide: s.dock_autohide,
            autohide_windows: s.dock_autohide_windows,
            autohide_search: s.dock_autohide_search,
            autohide_delay: s.dock_autohide_delay,
            autohide_slide: s.dock_autohide_slide,
            start_main_only: s.dock_start_main_only,
            calendar_url: s.dock_calendar_url.clone(),
            reveal_delay: s.dock_reveal_delay,
            opaque: s.dock_opaque,
            opacity: s.dock_opacity,
            adaptive_tone: s.dock_adaptive_tone,
            performance: s.dock_performance,
            left_width: s.dock_left_width.to_bits(),
            switcher_hover_selects: s.dock_switcher_hover_selects,
            switcher_leave_grave: s.dock_switcher_leave_grave,
            switcher_this_monitor: s.dock_switcher_this_monitor,
            leave_win_shift_s: s.dock_leave_win_shift_s,
            leave_win_v: s.dock_leave_win_v,
            leave_digits: s.dock_leave_digits,
            switcher_glass: s.dock_switcher_glass,
            app_badges: s.dock_app_badges,
            attention_bounce: s.dock_attention_bounce,
            ignore_attention: s.dock_ignore_attention,
            lively: s.dock_lively,
            animation_speed: s.dock_animation_speed,
            lock_icons: s.dock_lock_icons,
            preview_near: s.dock_preview_near,
            fullscreen_ignored_apps: s.dock_fullscreen_ignored_apps.clone(),
            search: s.dock_search,
            search_hypersearch: s.dock_search_hypersearch,
            win_search: s.dock_win_search,
            scroll_volume: s.dock_scroll_volume,
            scroll_volume_overall: s.dock_scroll_volume_overall,
            scroll_volume_anywhere: s.dock_scroll_volume_anywhere,
            scroll_volume_step: s.dock_scroll_volume_step,
            hyperisland_lock_keys: s.dock_hyperisland_lock_keys,
            hyperisland_hide_music_fullscreen: s.dock_hyperisland_hide_music_fullscreen,
            shell_volume_indicator: s.shell_volume_indicator,
            preview_middle_close: s.dock_preview_middle_close,
            middle_click_end_task: s.dock_middle_click_end_task,
            open_on_clicked_monitor: s.dock_open_on_clicked_monitor,
            minimize_flight: s.dock_minimize_flight,
            shell_taskbar_fully_hidden: s.shell_taskbar_fully_hidden,
            quick_search_recent: s.quick_search_recent,
            quick_search_bookmarks: s.quick_search_bookmarks,
            web_search: s.web_search,
            hypertask_key: s.hypertask_key,
            hypersnip_snip: s.hypersnip_snip,
            snip_autosave: s.snip_autosave,
            snip_sound: s.snip_sound,
            reserve: s.dock_reserve,
            position: s.dock_position,
            city: s.dock_weather_city.trim().to_string(),
            weather_location: s.dock_weather_location,
            weather_fahrenheit: s.dock_weather_fahrenheit,
            look: [s.hg_frost, s.hg_tint, s.hg_refraction, s.hg_saturation],
            magnify: s.dock_magnify,
            animations: s.animations,
            own_start: s.dock_own_start,
            emoji_panel: s.emoji_panel,
            emoji_panel_stay_open: s.emoji_panel_stay_open,
            emoji_look: (s.emoji_panel || s.shell_clip_panel).then(|| (s.language, s.font.clone(), s.text_percent, s.menu_material)),
            shell_clip_panel: s.shell_clip_panel,
            clip_keep_pins: s.clip_keep_pins,
            own_control_centre: s.dock_own_control_centre,
            volume_mixer: s.dock_volume_mixer,
            own_calendar: s.dock_own_calendar,
            calendar_weeks: s.dock_calendar_weeks,
            own_notifications: s.dock_own_notifications,
            status: [s.dock_status_order.clone(), s.dock_status_hidden.clone()],
            side_tall: s.dock_side_tall,
            seasonal: crate::seasonal::dock_decorated(s),
            side_same: s.dock_side_same,
            side_size: s.dock_side_size,
            other_same: s.dock_other_same,
            other_size: s.dock_other_size,
            tray_compact: s.dock_tray_compact,
            tray_wide: s.dock_tray_wide,
            tray_two_rows: s.dock_tray_two_rows,
            tray_chevron_left: s.dock_tray_chevron_left,
            tray_all_icons: s.dock_tray_all_icons,
            show_desktop: s.dock_show_desktop,
            clock_seconds: s.dock_clock_seconds,
            start_logo_round: s.dock_start_logo_round,
            clock_hide_date: s.dock_clock_hide_date,
            hide_bell: s.dock_hide_bell,
            battery_level: s.dock_battery_level,
            battery_block: s.dock_battery_block,
            network_speed: s.dock_network_speed,
            volume_bar: s.dock_volume_bar,
            network_brightness: s.dock_network_brightness,
            clock_clips: s.dock_clock_clips,
            labels: s.dock_labels,
            text_color: s.dock_text_color.clone(),
            active_accent: s.dock_active_accent,
            font: crate::settings::effective_dock_font(s),
            pins_left: s.dock_pins_left,
            apps_left: s.dock_apps_left,
            left_centre: (s.dock_left_centre || s.dock_apps_left).then_some(s.dock_left_centre_space),
            merge_left: s.dock_merge_left,
            hover_previews: s.dock_hover_previews,
            hyperisland: s.dock_hyperisland,
            app_menu: s.dock_app_menu,
            app_menu_hidden: s.dock_app_menu_hidden.clone(),
            menu_hidden: s.dock_menu_hidden.clone(),
            middle_click_close: s.dock_middle_click_close,
            click_next_window: s.dock_click_next_window,
            gap_menu: s.dock_gap_menu,
            gap_click_at_once: s.dock_gap_click_at_once,
            hide_volume_popup: s.dock_hide_volume_popup,
            preview_controls: s.dock_preview_controls,
            thin_when_maximized: s.dock_thin_when_maximized,
            keep_thin_on_hover: s.dock_keep_thin_on_hover,
            thin_when_idle: s.dock_thin_when_idle,
            middle_low: s.dock_middle_low,
            compact_when_thin: s.dock_compact_when_thin,
            window_titles: s.dock_window_titles,
            maximized_backdrop: s.dock_maximized_backdrop,
            backdrop_always: s.dock_backdrop_always,
            unified: s.dock_unified,
            app_theme: (s.emoji_panel || s.shell_clip_panel || crate::dock::host::follows_app_theme(s)).then(|| (s.theme, s.theme_folder.clone(), s.accent_color.clone(), s.backdrop)),
            start_recommended: s.dock_start_recommended,
            search_history: s.dock_search_history,
            search_home: s.dock_search_home,
            power_skip_confirmation: s.dock_power_skip_confirmation,
            start_app_overview: s.dock_start_app_overview,
            start_grow: s.dock_start_grow,
            start_size: s.dock_start_size,
            size: s.dock_size,
            all_monitors: s.dock_all_monitors,
            apps_where: s.dock_apps_where,
            middle_shape: (s.dock_hide_recycle_bin, s.dock_hide_downloads, s.dock_running_divider, s.dock_ignored_apps.clone(), s.dock_show_task_manager, s.dock_recent_apps, s.dock_places_main_only),
            task_manager: (s.dock_hypertask, s.dock_task_manager_program.clone()),
            pins_main_only: s.dock_pins_main_only,
            all_desktops: s.dock_all_desktops,
            shell: super::parts::run_flags(s),
            desktop_only: s.desktop_only,
            corner_radius: s.dock_corner_radius,
            panel_corners: (s.dock_panel_radius, s.dock_search_radius),
            edge_gap: s.dock_edge_gap,
            icon_gap: s.dock_icon_gap,
            preview_size: s.dock_preview_size,
            preview_open_ms: s.dock_preview_open_ms,
            preview_switch_ms: s.dock_preview_switch_ms,
            preview_close_ms: s.dock_preview_close_ms,
            desktop_live_wallpaper: s.desktop_live_wallpaper,
            keep_room: s.dock_autohide_keep_room,
            shown_on: s.dock_autohide_shown_on.clone(),
            cursor_blur: (s.cursor_blur, s.cursor_blur_opacity, s.cursor_blur_length, s.cursor_blur_speed, s.cursor_blur_hide, s.cursor_shake, s.cursor_shake_size),
            icon_shadow: s.dock_icon_shadow,
            window_title_size: s.dock_window_title_size,
            app_icon: s.app_icon.clone(),
        }
    }
}

/// Whether a `reload` has to be sent: the dock has not been told these keys yet. Remembers them when it says yes.
pub fn needs_reload(told: &mut Option<Keys>, now: Keys) -> bool {
    if told.as_ref() == Some(&now) {
        return false;
    }
    *told = Some(now);
    true
}

/// How long after a start a dock may still be coming up (it has no pipe before that).
const STARTING: Duration = Duration::from_secs(8);

/// Whether a dock started at `started` can still be starting at `now`.
pub fn may_still_be_starting(started: Option<Instant>, now: Instant) -> bool {
    started.is_some_and(|t| now.saturating_duration_since(t) < STARTING)
}

/// Waits (a bounded time) for a dock that has been started to answer on its pipe. True when it does.
fn wait_until_running(started: Option<Instant>) -> bool {
    while may_still_be_starting(started, Instant::now()) {
        if is_running() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    is_running()
}

/// Brings the dock process in line with the settings: starts it when it is wanted and not there, stops it when it is there and not
/// wanted, tells it to read the file again when it stays and a setting it acts on changed. Blocks briefly (a pipe write, a process
/// spawn, at most a few seconds when a dock that was just started has to be stopped again): call it off the UI thread.
/// Does nothing in a side process (DirectLook, the dock itself) or when `RUSTYFILES_NO_DOCK` is set.
pub fn sync_process(s: &Settings) {
    // (nor an Open / Save window another program opened: a helper of a few seconds starts and stops no dock, issue 1459)
    if crate::background::side_process() || disabled_by_environment() || crate::args().nth(1).as_deref() == Some("--pick") {
        return;
    }
    let _one_at_a_time = BUSY.lock().unwrap_or_else(|p| p.into_inner());
    let mut running = is_running();
    if !running {
        // A process this rustyfiles started is still coming up and has no pipe yet. Switched off meanwhile: wait for its pipe, then
        // stop it. Still wanted (the start at sign-in starts the dock first, `start_early`): wait too, or a second dock is started.
        let started = TOLD.lock().unwrap_or_else(|p| p.into_inner()).started;
        if may_still_be_starting(started, Instant::now()) {
            running = wait_until_running(started);
        }
    }
    match plan(super::parts::host_wanted(s), running) {
        // rustyfiles is this session's shell: its guard's host runs the dock. A dock started here would be met by that host, which
        // leaves to it, and the guard would count that as a crash (2026-12-11, after an update had ended the guard).
        Step::Start if shell_session_owns_the_dock() => {
            log::info!("dock: rustyfiles is this session's shell: its guard starts the dock, not this process");
        }
        Step::Start => match start_process() {
            Ok(()) => {
                log::info!("dock: started");
                let mut told = TOLD.lock().unwrap_or_else(|p| p.into_inner());
                told.started = Some(Instant::now());
                // the new process reads the file itself
                told.keys = Some(Keys::of(s));
            }
            Err(e) => log::warn!("dock: cannot start: {e}"),
        },
        Step::Stop if shell_session_owns_the_dock() => {
            // The guard owns this host and would start it again. The switch is held on in Settings for this session.
            log::info!("dock: rustyfiles is this session's shell: the Dock stays on so the session keeps a taskbar");
            let mut told = TOLD.lock().unwrap_or_else(|p| p.into_inner());
            told.started = None;
            told.keys = None;
        }
        Step::Stop => {
            if tell_to_stop() {
                log::info!("dock: asked to stop");
            } else {
                // (it reads the settings file itself, told or not, and stops when the switch is off there: `host::switch_stops`)
                log::warn!("dock: could not be told to stop; it stops by itself when it reads the settings");
            }
            let mut told = TOLD.lock().unwrap_or_else(|p| p.into_inner());
            told.started = None;
            told.keys = None;
        }
        Step::Reload => {
            let send = needs_reload(&mut TOLD.lock().unwrap_or_else(|p| p.into_inner()).keys, Keys::of(s));
            if send && !rf_win::single_instance::send_to(APP, "reload") {
                // BUSY serializes senders. A failed delivery must not suppress the next request for these settings.
                TOLD.lock().unwrap_or_else(|p| p.into_inner()).keys = None;
            }
        }
        Step::Nothing => {}
    }
}

/// Tells the dock to stop, and says it again for up to two seconds while the dock still answers and the word did not get through
/// (issue 18: a `stop` sent right after the `ping` that found the dock was dropped by a busy pipe, and nothing said it twice).
/// True when the word was written to the dock's pipe.
fn tell_to_stop() -> bool {
    for _ in 0..20 {
        if rf_win::single_instance::send_to(APP, "stop") {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
        if !is_running() {
            // (gone meanwhile: nothing left to tell)
            return false;
        }
    }
    false
}

/// Before an update or an uninstall replaces the program files: a running dock holds `rustyfiles.exe` open (it outlives the
/// window), so it is asked to stop and given a moment to let go. The settings switch stays as it is: the new version's start brings
/// the dock back. Blocks up to a few seconds: call it where waiting is fine (the update's restart, the uninstall hook).
pub fn stop_for_update() {
    if disabled_by_environment() || !is_running() {
        return;
    }
    if tell_to_stop() {
        log::info!("dock: asked to stop for an update");
    }
    // the process ends itself: wait for its pipe to go
    for _ in 0..30 {
        std::thread::sleep(Duration::from_millis(100));
        if !is_running() {
            break;
        }
    }
    let mut told = TOLD.lock().unwrap_or_else(|p| p.into_inner());
    told.started = None;
    told.keys = None;
}

/// Exit can stop the Dock only beside Explorer. ShellAppRuntime can own the shell window
/// while the Dock is still the only taskbar (issue 8974).
pub(super) fn exit_allowed(mode: rf_win::shellhost::ShellMode) -> bool {
    mode == rf_win::shellhost::ShellMode::Beside
}

/// "Çıkış" (`background::quit_all`) asks the Dock to stop beside Explorer and leaves the settings switch alone.
/// Check the owner here too, since Exit can also come from the tray or the toolbar. True when a Dock took the message.
pub fn stop_now() -> bool {
    if disabled_by_environment() || !is_running() || !exit_allowed(rf_win::shellhost::mode::detect()) {
        return false;
    }
    rf_win::single_instance::send_to(APP, "stop")
}

/// The start at sign-in, before the app prepares anything of its own: the dock is started first, when the setting is on and none
/// runs. Until 1.0.10 the dock was started where the app's own start-up was done (`start_if_wanted`), after its window system and
/// its graphics device: in the log of a sign-in (2026-12-03) the app's first line was at 16:23:41.9 and the dock's at 16:23:43.6,
/// with Explorer up since 16:23:38 and the bottom of the screen empty all that time. Costs the read of the settings file, one look
/// for the dock's pipe and one process start; blocks for none of them longer than a moment. Returns whether a dock was started here.
pub fn start_early(s: &Settings) -> bool {
    if !super::parts::host_wanted(s) || crate::background::side_process() || disabled_by_environment() {
        return false;
    }
    if shell_session_owns_the_dock() {
        log::info!("dock: rustyfiles is this session's shell: its guard starts the dock, not the sign-in start");
        return false;
    }
    let _one_at_a_time = BUSY.lock().unwrap_or_else(|p| p.into_inner());
    if is_running() {
        return false;
    }
    match start_process() {
        Ok(()) => {
            let mut told = TOLD.lock().unwrap_or_else(|p| p.into_inner());
            told.started = Some(Instant::now());
            told.keys = Some(Keys::of(s));
            true
        }
        Err(e) => {
            log::warn!("dock: cannot start at sign-in: {e}");
            false
        }
    }
}

/// Whether the Winlogon Shell value names this installation's guard (rustyfiles as the Windows shell).
fn shell_switch_on() -> bool {
    std::env::current_exe().ok().and_then(|e| rf_win::shell_switch::guard_next_to(&e)).is_some_and(|g| rf_win::shell_switch::is_on(&g))
}

/// Whether the shell host started by rustyfiles' guard owns the dock in this session, so that the sign-in start must not start one
/// too: the shell switch is on and Explorer is not the shell (at sign-in no shell window exists yet, which counts as "not Explorer").
/// Pure.
///
/// WHY (issue 1150: with the shell switch on, "Open rustyfiles when Windows starts" on and the dock on, sign-in fell back to
/// Explorer). Winlogon starts the guard, which starts the shell host; the Run entry and the logon task start `--background`, whose
/// `start_early` started a second dock host when the first was not answering on its pipe yet. The two fought over the single
/// instance, one exited with "clean" and the guard took Explorer back. Switched on in the middle of an Explorer session (it
/// counts from the next sign-in) the dock is started as before.
fn shell_owns_the_dock(switch_on: bool, explorer_is_shell: bool) -> bool {
    switch_on && !explorer_is_shell
}

/// Whether the guard owns the Dock in this session. The Winlogon switch may already have been turned off for the next sign-in
/// while this session still has no Explorer shell. A running guard proves that case. Pure part: [`shell_session`].
pub fn shell_session_owns_the_dock() -> bool {
    // (beside Explorer, which is nearly every session, the answer is no at once: the process list `guard_running` may read is only
    // looked at in the one case it decides, since the Settings page asks this on the interface thread, once)
    if rf_win::shellhost::mode::detect() != rf_win::shellhost::ShellMode::Shell {
        return false;
    }
    let switch_on = shell_switch_on();
    shell_session(switch_on, true, switch_on || rf_win::shell_switch::guard_running())
}

fn shell_session(switch_on: bool, running_as_shell: bool, guard_running: bool) -> bool {
    running_as_shell && (switch_on || guard_running)
}

/// The message the dock sends the main rustyfiles after a row of its right-click menu changed a setting: this, then
/// [`MenuSettings`] as JSON.
pub const MENU_SETTINGS_PREFIX: &str = "\u{1}dock-menu-settings:";

/// The settings the dock's right-click menu changes (`island_menu`), as the dock holds them after the change.
///
/// WHY (issue 2717: magnification picked in the dock's menu did not show in the open Settings window). The dock is a process of its
/// own: it writes the settings file, but the main rustyfiles reads that file only when it starts. Its Settings page kept showing the
/// old value, and its next change of any setting wrote the old value back. The values travel in the message, so the main app needs
/// no read of the file on its interface thread.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MenuSettings {
    status_hidden: Vec<String>,
    show_desktop: bool,
    tray_compact: bool,
    tray_two_rows: bool,
    tray_chevron_left: bool,
    tray_all_icons: bool,
    autohide: bool,
    lock_icons: bool,
    labels: bool,
    magnify: crate::settings::DockMagnify,
    hide_recycle_bin: bool,
    hide_downloads: bool,
    show_task_manager: bool,
}

impl MenuSettings {
    pub fn of(s: &Settings) -> Self {
        Self {
            status_hidden: s.dock_status_hidden.clone(),
            show_desktop: s.dock_show_desktop,
            tray_compact: s.dock_tray_compact,
            tray_two_rows: s.dock_tray_two_rows,
            tray_chevron_left: s.dock_tray_chevron_left,
            tray_all_icons: s.dock_tray_all_icons,
            autohide: s.dock_autohide,
            lock_icons: s.dock_lock_icons,
            labels: s.dock_labels,
            magnify: s.dock_magnify,
            hide_recycle_bin: s.dock_hide_recycle_bin,
            hide_downloads: s.dock_hide_downloads,
            show_task_manager: s.dock_show_task_manager,
        }
    }

    pub fn apply(self, s: &mut Settings) {
        s.dock_status_hidden = self.status_hidden;
        s.dock_show_desktop = self.show_desktop;
        s.dock_tray_compact = self.tray_compact;
        s.dock_tray_two_rows = self.tray_two_rows;
        s.dock_tray_chevron_left = self.tray_chevron_left;
        s.dock_tray_all_icons = self.tray_all_icons;
        s.dock_autohide = self.autohide;
        s.dock_lock_icons = self.lock_icons;
        s.dock_labels = self.labels;
        s.dock_magnify = self.magnify;
        s.dock_hide_recycle_bin = self.hide_recycle_bin;
        s.dock_hide_downloads = self.hide_downloads;
        s.dock_show_task_manager = self.show_task_manager;
    }

    pub fn encode(&self) -> String {
        format!("{MENU_SETTINGS_PREFIX}{}", serde_json::to_string(self).unwrap_or_default())
    }

    /// None: not this message (or one this version cannot read).
    pub fn decode(msg: &str) -> Option<Self> {
        serde_json::from_str(msg.trim().strip_prefix(MENU_SETTINGS_PREFIX)?).ok()
    }
}

/// In the dock process, after its menu changed a setting: hands the menu's settings to the main rustyfiles, if it runs (off the UI
/// thread: a pipe write).
pub fn tell_main_app(s: &Settings) {
    if !crate::background::DOCK_PROCESS.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let msg = MenuSettings::of(s).encode();
    std::thread::spawn(move || {
        let _ = rf_win::single_instance::send_to(&rf_win::single_instance::instance_name(), &msg);
    });
}

/// At the start of the main rustyfiles: starts the dock when the setting is on (off the UI thread).
pub fn start_if_wanted(s: &Settings) {
    if !super::parts::host_wanted(s) || crate::background::side_process() || disabled_by_environment() {
        return;
    }
    let s = s.clone();
    std::thread::spawn(move || sync_process(&s));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_keeps_the_dock_when_shell_app_runtime_owns_the_shell_window() {
        use rf_win::shellhost::mode::{Owner, decide};
        let owner = |name: &str| Owner { class: "Progman".into(), program: name.into(), path: None, pid: 1, own_process: false };
        assert!(!exit_allowed(decide(Some(&owner("ShellAppRuntime.exe")), r"C:\Windows")));
        assert!(!exit_allowed(decide(None, r"C:\Windows")));
        assert!(exit_allowed(decide(Some(&owner("explorer.exe")), r"C:\Windows")));
    }

    /// Issue 1150: in a session whose shell is rustyfiles the sign-in start leaves the dock to the guard.
    #[test]
    fn the_sign_in_start_leaves_the_dock_to_the_shell_guard() {
        assert!(shell_owns_the_dock(true, false), "shell mode: the guard's host owns the dock");
        assert!(!shell_owns_the_dock(true, true), "switched on during an Explorer session: started as before");
        assert!(!shell_owns_the_dock(false, false) && !shell_owns_the_dock(false, true), "no shell mode: as before");
        assert!(shell_session(false, true, true), "shell mode was turned off for the next sign-in: this session still belongs to the guard");
        assert!(!shell_session(true, false, true), "Explorer is the shell: the Dock switch works as before");
        assert!(!shell_session(false, true, false), "another shell and no guard of ours: the Dock switch works as before");
    }

    /// Issue 2717: what the dock's menu set reaches the main app's settings whole, and nothing else of them changes.
    #[test]
    fn the_menus_settings_travel_to_the_main_app() {
        let mut dock = Settings::default();
        dock.dock_magnify = crate::settings::DockMagnify::Full;
        dock.dock_autohide = !dock.dock_autohide;
        dock.dock_labels = !dock.dock_labels;
        dock.dock_status_hidden = vec!["network".to_string()];
        let msg = MenuSettings::of(&dock).encode();
        assert!(msg.starts_with(MENU_SETTINGS_PREFIX) && !msg.contains('\n'), "one line on the pipe: {msg}");
        let mut main = Settings::default();
        main.dock_enabled = !dock.dock_enabled;
        MenuSettings::decode(&msg).expect("the message reads back").apply(&mut main);
        assert_eq!(MenuSettings::of(&main), MenuSettings::of(&dock));
        assert_eq!(main.dock_enabled, !dock.dock_enabled, "a setting the menu does not change stays the main app's");
        assert_eq!(MenuSettings::decode("C:\\Users\\x"), None, "a folder to open is not this message");
        assert_eq!(MenuSettings::decode(&format!("{MENU_SETTINGS_PREFIX}{{broken")), None);
    }

    #[test]
    fn messages_are_understood_and_unknown_ones_are_harmless() {
        assert_eq!(parse_command("stop"), Command::Stop);
        assert_eq!(parse_command("stop\r"), Command::Stop);
        assert_eq!(parse_command("  reload "), Command::Reload);
        assert_eq!(parse_command("--snip"), Command::Snip);
        assert_eq!(parse_command("--start\r"), Command::Start);
        assert_eq!(parse_command("--start-x"), Command::Nothing);
        assert_eq!(parse_command("ping"), Command::Nothing);
        assert_eq!(parse_command("hello"), Command::Nothing);
        assert_eq!(parse_command(""), Command::Nothing);
        assert_eq!(parse_command("STOP now"), Command::Nothing);
        assert_eq!(pin_path("pin-path C:\\Işık\\My phone.lnk\r"), Some("C:\\Işık\\My phone.lnk".into()));
        assert!(pin_path("reload").is_none() && pin_path("pin-path").is_none());
    }

    #[test]
    fn only_the_real_settings_may_resize_the_real_dock() {
        assert!(may_send_size_in(false, false, false));
        assert!(!may_send_size_in(true, false, false), "a side process");
        assert!(!may_send_size_in(false, true, false), "RUSTYFILES_NO_DOCK");
        assert!(!may_send_size_in(false, false, true), "a test copy with its own settings folder");
    }

    #[test]
    fn a_size_message_is_a_command_and_a_malformed_one_is_harmless() {
        use rf_win::dock::size_live::Msg;
        assert_eq!(parse_command("size 12 1250 0"), Command::Size(Msg { stamp: 12, permille: 1250, released: false }));
        assert_eq!(parse_command("size 13 1250 1\r"), Command::Size(Msg { stamp: 13, permille: 1250, released: true }));
        for bad in ["size", "size 1", "size 1 2", "size a b c", "size 1 1000 5", "sizes 1 1000 0"] {
            assert_eq!(parse_command(bad), Command::Nothing, "{bad}");
        }
    }

    #[test]
    fn what_to_do_about_the_dock() {
        assert_eq!(plan(true, false), Step::Start);
        assert_eq!(plan(true, true), Step::Reload);
        assert_eq!(plan(false, true), Step::Stop);
        assert_eq!(plan(false, false), Step::Nothing);
    }

    fn keys(reserve: bool, city: &str) -> Keys {
        Keys { reserve, city: city.into(), ..Keys::of(&Settings::default()) }
    }

    #[test]
    fn the_dock_reads_the_file_again_only_when_a_setting_it_acts_on_changed() {
        let mut told = None;
        assert!(needs_reload(&mut told, keys(true, "Ankara")), "never told anything yet");
        assert!(!needs_reload(&mut told, keys(true, "Ankara")), "an unrelated save");
        assert!(needs_reload(&mut told, keys(false, "Ankara")));
        assert!(needs_reload(&mut told, keys(false, "")));
        assert!(!needs_reload(&mut told, keys(false, "")));
    }

    /// The glass of the dock is drawn by the dock process with the look it read from the file: a slider, the growth of the icons or the
    /// animations setting must make the dock read the file again, or it would hold the old look until its next look at the file's date.
    #[test]
    fn the_look_the_growth_and_the_animations_are_the_docks_to_follow() {
        let base = Settings::default();
        let k = Keys::of(&base);
        let mut told = Some(k.clone());
        assert!(!needs_reload(&mut told, Keys::of(&base)), "nothing changed");
        // (each change is a function, not a whole `Settings`: in a debug build seventy of them side by side overflowed the test's stack)
        let changes: &[fn(&mut Settings)] = &[
            |s| s.hg_frost = 80,
            |s| s.hg_tint = 10,
            |s| s.hg_refraction = 100,
            |s| s.hg_saturation = 0,
            |s| s.dock_magnify = crate::settings::DockMagnify::Off,
            |s| s.animations = crate::settings::AnimPref::Off,
            |s| s.dock_own_start = false,
            |s| s.emoji_panel = true,
            |s| s.emoji_panel_stay_open = true,
            |s| s.shell_clip_panel = true,
            |s| s.dock_own_control_centre = false,
            |s| s.dock_volume_mixer = true,
            |s| s.dock_own_calendar = false,
            |s| s.dock_calendar_weeks = true,
            |s| s.dock_own_notifications = false,
            |s| s.dock_hover_previews = false,
            |s| s.dock_preview_open_ms = 0,
            |s| s.dock_preview_switch_ms = 0,
            |s| s.dock_preview_close_ms = 220,
            |s| s.dock_app_menu = false,
            |s| s.dock_app_menu_hidden = vec!["admin".into()],
            |s| s.dock_middle_click_close = true,
            |s| s.dock_click_next_window = true,
            |s| s.dock_gap_menu = true,
            |s| s.dock_menu_hidden = vec!["lock".into()],
            |s| s.dock_gap_click_at_once = true,
            |s| s.dock_hide_volume_popup = true,
            |s| s.dock_preview_controls = true,
            |s| s.dock_thin_when_maximized = false,
            |s| s.dock_keep_thin_on_hover = true,
            |s| s.dock_thin_when_idle = true,
            |s| s.dock_middle_low = true,
            |s| s.dock_compact_when_thin = true,
            |s| s.dock_window_titles = true,
            |s| s.dock_window_title_size = 14,
            |s| s.dock_panel_radius = 0,
            |s| s.dock_search_radius = 4,
            |s| s.dock_clock_hide_date = true,
            |s| s.dock_tray_wide = true,
            |s| s.dock_hide_bell = true,
            |s| s.dock_scroll_volume_anywhere = true,
            |s| s.dock_text_color = "#FFFFFF".into(),
            |s| s.dock_active_accent = true,
            |s| s.font = Some("Inter".into()),
            |s| s.dock_maximized_backdrop = crate::settings::DockMaximizedBackdrop::Blur,
            |s| s.dock_backdrop_always = true,
            |s| s.dock_unified = true,
            |s| s.dock_start_recommended = false,
            |s| s.dock_search_history = true,
            |s| s.dock_search_home = true,
            |s| s.dock_power_skip_confirmation = true,
            |s| s.dock_start_app_overview = true,
            |s| s.dock_start_grow = false,
            |s| s.dock_start_size = 130,
            |s| s.dock_size = crate::dock::size_pref::DockSizePref::from_permille(1400),
            |s| s.dock_size = crate::dock::size_pref::DockSizePref::from_permille(1050),
            |s| s.dock_weather_location = true,
            |s| s.dock_weather_fahrenheit = true,
            // a dock on every monitor, and which dock shows which app
            |s| s.dock_all_monitors = false,
            |s| s.dock_apps_where = crate::settings::DockAppsWhere::Window,
            |s| s.dock_pins_main_only = true,
            |s| s.dock_all_desktops = true,
            // the right island's own buttons (their order, a hidden one) and the side islands' height
            |s| s.dock_status_order = vec!["volume".into(), "network".into()],
            |s| s.dock_status_hidden = vec!["security".into()],
            |s| s.dock_network_speed = true,
            |s| s.dock_volume_bar = false,
            |s| s.dock_network_brightness = true,
            |s| s.dock_clock_clips = true,
            |s| s.dock_side_tall = true,
            |s| s.dock_merge_left = true,
            |s| s.dock_side_same = false,
            |s| s.dock_side_size = 125,
            |s| s.dock_other_same = false,
            |s| s.dock_other_size = 125,
            |s| s.dock_position = crate::settings::DockPosition::Right,
            |s| s.dock_hide_recycle_bin = true,
            |s| s.dock_hide_downloads = true,
            |s| s.dock_places_main_only = true,
            |s| s.desktop_live_wallpaper = true,
            |s| s.dock_autohide_keep_room = true,
            |s| s.dock_autohide_shown_on.push("screen".into()),
            // the pointer motion blur's helper runs in the dock's process while the Dock is on
            |s| s.cursor_blur = true,
            |s| s.cursor_blur_opacity = 80,
            |s| s.cursor_blur_length = 20,
            |s| s.cursor_blur_speed = 60,
            |s| s.cursor_blur_hide = false,
            |s| s.cursor_shake = true,
            |s| s.cursor_shake_size = 80,
            |s| s.app_icon = Some(r"C:\icons\rf.ico".into()),
            |s| s.dock_hypertask = !s.dock_hypertask,
            |s| s.dock_task_manager_program = r"C:\Argus\argus.exe".into(),
        ];
        for change in changes {
            let mut changed = base.clone();
            change(&mut changed);
            let mut told = Some(k.clone());
            assert!(needs_reload(&mut told, Keys::of(&changed)), "{:?}", Keys::of(&changed));
        }
        // the surface wash is the app's own business: the dock has none
        let mut told = Some(k.clone());
        assert!(!needs_reload(&mut told, Keys::of(&Settings { hg_surface: 99, ..base.clone() })));
        // The One bar and the input panel can each need the app theme.
        let themed = |s: Settings| [
            Settings { theme: crate::settings::ThemePref::Dark, ..s.clone() },
            Settings { theme_folder: "custom".into(), ..s.clone() },
            Settings { accent_color: "#0078D4".into(), ..s.clone() },
            Settings { backdrop: crate::settings::BackdropPref::Solid, ..s },
        ];
        for change in themed(base.clone()) {
            let mut told = Some(k.clone());
            assert!(!needs_reload(&mut told, Keys::of(&change)), "{:?}", Keys::of(&change));
        }
        for panel in [Settings { emoji_panel: true, ..base.clone() }, Settings { shell_clip_panel: true, ..base.clone() }] {
            for change in themed(panel.clone()) {
                let mut told = Some(Keys::of(&panel));
                assert!(needs_reload(&mut told, Keys::of(&change)));
            }
        }
        let mut bar = base;
        bar.set_dock_backdrop_always(true);
        bar.dock_bar_app_theme = true;
        let mut told = Some(Keys::of(&Settings { dock_bar_app_theme: false, ..bar.clone() }));
        assert!(needs_reload(&mut told, Keys::of(&bar)), "the switch itself");
        for change in themed(bar.clone()) {
            let mut told = Some(Keys::of(&bar));
            assert!(needs_reload(&mut told, Keys::of(&change)), "{:?}", Keys::of(&change));
        }
    }

    /// On its own: the list of the test above is as long as the stack of a test thread allows.
    #[test]
    fn keeping_the_pinned_clipboard_entries_is_the_docks_to_follow() {
        let base = Settings::default();
        let mut told = Some(Keys::of(&base));
        assert!(needs_reload(&mut told, Keys::of(&Settings { clip_keep_pins: true, ..base })));
    }

    /// The five parts follow the ONE switch and their own values: a change in what runs must reach the running dock at once, and a
    /// change that leaves what runs as it was (an override of a part while the switch is off) need not.
    #[test]
    fn the_dock_reads_the_file_again_when_what_runs_changes_and_not_otherwise() {
        use super::super::parts::Part;
        let base = Settings { dock_enabled: true, ..Default::default() };
        let mut told = Some(Keys::of(&base));
        assert!(!needs_reload(&mut told, Keys::of(&base)));
        // the switch moves all six at once
        let mut told = Some(Keys::of(&base));
        assert!(needs_reload(&mut told, Keys::of(&Settings { dock_enabled: false, ..base.clone() })));
        assert_eq!(Keys::of(&Settings { dock_enabled: false, ..base.clone() }).shell, [false; 6]);
        assert_eq!(Keys::of(&base).shell, [true; 6]);
        // each part's own value moves its own flag while the switch is on
        for (i, p) in Part::ALL.into_iter().enumerate() {
            let mut s = base.clone();
            p.set_own_value(&mut s, false);
            let mut told = Some(Keys::of(&base));
            assert!(needs_reload(&mut told, Keys::of(&s)), "{p:?}");
            let mut want = [true; 6];
            want[i] = false;
            assert_eq!(Keys::of(&s).shell, want);
            // with the switch off the override changes nothing that runs: no reload
            let off = Settings { dock_enabled: false, ..Default::default() };
            let mut off_held = off.clone();
            p.set_own_value(&mut off_held, false);
            let mut told = Some(Keys::of(&off));
            assert!(!needs_reload(&mut told, Keys::of(&off_held)), "{p:?}: nothing runs either way");
        }
    }

    #[test]
    fn the_keys_are_trimmed_like_the_dock_trims_them() {
        let s = Settings { dock_weather_city: "  Erzincan ".into(), dock_reserve: false, ..Default::default() };
        assert_eq!(Keys::of(&s), keys(false, "Erzincan"));
    }

    #[test]
    fn a_dock_just_started_may_not_have_a_pipe_yet() {
        let t0 = Instant::now();
        assert!(!may_still_be_starting(None, t0));
        assert!(may_still_be_starting(Some(t0), t0 + Duration::from_secs(1)));
        assert!(!may_still_be_starting(Some(t0), t0 + Duration::from_secs(9)));
        // a clock that went back is not "starting for ever"
        assert!(may_still_be_starting(Some(t0 + Duration::from_secs(5)), t0));
    }
}
