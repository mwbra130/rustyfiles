//! "Reset to default" (issue 2143): a settings page's own button, and a "reset all" on the backup page.
//!
//! A page's reset puts the fields drawn on that page back to [`Settings::default`]'s values and leaves every other field as it
//! is; the reset-all does the same for every field of every page. Two groups of fields are never touched by either, because
//! they are not settings of the pages at all:
//! - [`KEEP_ALWAYS`]: the run's own bookkeeping (what was offered or answered already, how often rustyfiles started, what the
//!   tips have shown) and one-time migrations. Resetting them would only make a one-time notice or migration happen again.
//! - [`KEEP_PRIVATE`]: this machine's own history (the last session's tabs and panes, the searches typed, the folders the
//!   dialogs last opened in, the weather city, Ferry's name and inbox, the window placement). These are the fields
//!   `settings_transfer::PRIVATE_KEYS` keeps out of an export for the same reason. The issue asks the saved tabs and panes to
//!   stay; the rest of the group would be a worse surprise than a reset: a reset is for a setting that misbehaves, and none of
//!   these is a setting a page draws (the size and placement the windows keep, the searches already run).
//! The interface language is kept too (the issue asks for it), so resetting the language page leaves the language as it is and
//! resets the date format and the size format drawn there with it.
//!
//! Where a field is drawn on more than one page it is reset by each of those pages (and by the reset-all): `menu` and `columns`
//! are whole groups drawn on two pages each, and they go back to `MenuPrefs::default()` / `ColumnPrefs::default()` as a whole.
//! A field that no page draws (the picker dialogs' remembered size and pane, the sidebar's folded sections, the bookmarks
//! bar's height) is reset only by the reset-all — except the picker and window placements, which are in [`KEEP_PRIVATE`] here
//! too.
//!
//! This module is pure: it names fields and copies values. The page applies the result through `settings::update`, so the saved
//! file, the dock process, DirectLook's reload and the icon caches all follow the usual path.

use crate::settings::Settings;
use crate::settings_nav::Sub;

/// Fields no reset touches, on any page: the run's bookkeeping and one-time migrations.
///
/// - `adaptive_offered`: the one-time move from "details" to "adaptive" was made; resetting it would offer the move again.
/// - `background_offered`, `background_notice_due`: the one-time turn of background mode on was looked at, and its notice is due.
/// - `flight_offered`: the one-time turn of the minimize flight on was looked at.
/// - `live_wallpaper_offered`, `live_wallpaper_notice_due`: the same for the live-wallpaper turn-on.
/// - `donate_never`, `donate_next_ms`, `donate_seen`: the coffee strip's own schedule and "never again".
/// - `strip_answered_ms`: the day kept for the star or coffee strip.
/// - `discord_shown_ms`, `discord_answered_ms`, `discord_next_ms`: the invitation and its one possible reminder.
/// - `review_shown_ms`, `review_answered_ms`, `review_next_ms`: the review request and its one possible reminder.
/// - `first_start_ms`, `star_asked`, `starts`: when this copy first ran, whether the star strip was answered, how often it ran.
/// - `quick_setup_clicked`: the setup suggestions a hand already clicked.
/// - `seasonal_notice`, `seasonal_strip_seen`: the seasons whose notice was already answered or sent.
/// - `tip_answered_ms`, `tips_done`, `tips_waiting`: the tips already shown or answered.
/// - `whats_new_seen`: the version whose "What's new" page was already decided on; resetting it would show the page again.
/// - `dock_one_switch`: set once a build with the one switch has read the file; the parts it held off are `migrate`'s business.
/// - `parts_unnamed_in_old_file`: serde-skipped, the migration's working set; never in the file to begin with.
const KEEP_ALWAYS: &[&str] = &[

    "strip_answered_ms", "discord_shown_ms", "discord_answered_ms", "discord_next_ms",
    "review_shown_ms", "review_answered_ms", "review_next_ms",
    "adaptive_offered", "background_notice_due", "background_offered", "dock_one_switch", "flight_offered", 
    "donate_never", "donate_next_ms", "donate_seen", "first_start_ms", "live_wallpaper_notice_due", 
    "live_wallpaper_offered", "parts_unnamed_in_old_file", "quick_setup_clicked", 
    "seasonal_notice", "seasonal_strip_seen", "star_asked", "starts", "tip_answered_ms", 
    "tips_done", "tips_waiting", "whats_new_seen", 
    "seasonal_reset_done",
];

/// Fields no reset touches: this machine's own history, the same ones an export leaves out
/// (`settings_transfer::PRIVATE_KEYS`): the last session's tabs and panes, the searches typed, the folders the dialogs last
/// opened in, the weather city, Ferry's name and inbox, the recent-items clearing moment, the window's placement — and the
/// picker dialogs' remembered size and pane, the last search's globe position, and the sidebar click's own memory
/// (`sidebar_folded`: "not a choice of Settings", the struct says so).
const KEEP_PRIVATE: &[&str] = &[

    "dialog_folders", "dialog_last_folders", "dock_weather_city", "ferry_inbox", "ferry_name", 
    "picker_preview_open", "picker_search_everywhere", "picker_size", "props_size", 
    "recent_cleared_ms", "saved_sessions", "search_history", "session_active", "session_panes", 
    "session_tab_marks", "session_tabs", "sidebar_folded", "window", "window_display", 
];

/// Fields that belong to no page: only the reset-all puts them back (the legacy switches are migrated on load, so the file
/// already reads them as defaults and they hold nothing to reset), plus the state a control sets from elsewhere (the sidebar's
/// width, the preview pane's size) and the drives' own places and icons, which the sidebar draws itself.
/// Newer fields whose page is not mapped above yet: until a page lists them, only the reset-all puts them back.
const ONLY_RESET_ALL: &[&str] = &[

    "dock_hide_places", "drive_place_icons", "drive_places", "explorer_sidebar_width", 
    "hd_pinned_top", "own_thumbnails", "restore_session", "sidebar_bin_in_list", 
    "accent_active_tab", "accent_address_bar", "accent_commandbar", "archive_choices", "details_name_only", "dialog_placement", "dock_backdrop_hide_maximized", "dock_bar_app_theme", "dock_hyperisland", "dock_hyperisland_lock_keys", "dock_icon_shadow", "dock_keep_thin_on_hover", "dock_middle_low", "dock_language_hint", "dock_left_centre", "dock_left_centre_space", "dock_reveal_delay", "dock_show_task_manager", "dock_start_app_overview", "dock_start_icon", "dock_tray_all_icons", "dock_volume_mixer", "dock_win_search", "dock_window_titles", "double_click_closes_tab", "folder_animations", "folder_size_on_hover", "heatmap_style", "hg_flat_maximized", "home_drives_list", "new_tabs_beside", "paste_image_format", "preview_autoplay_video", "preview_compare", "preview_narrow_mode", "quicklook_path", "shell_volume_keys", "sidebar_groups_on", "sidebar_recent", "snip_sound", "space_seer", "usb_stop_hotkey", "usb_stop_hotkey_keys", "vertical_tabs", "vertical_tabs_collapsed", "vertical_tabs_width",
];

/// The fields drawn on a sub-page: resetting that page puts exactly these back to their defaults.
///
/// The list is what the page draws, including the settings drawn there without a control of their own (the sidebar's pinned
/// folders and hidden sections are set from the sidebar itself, the bookmarks bar's height from its own menu), and the
/// settings of another page that this page also draws (the related rows are links, not controls, so they do not count).
pub fn fields_on(sub: Sub) -> Vec<&'static str> {
    FIELDS_ON
        .iter()
        .find(|(s, _)| *s == sub)
        .map(|(_, fields)| fields.to_vec())
        .unwrap_or_default()
}

/// The fields a reset of `sub` puts back to their defaults in `settings`, leaving everything else as it is. `language` is kept
/// even on the language page (the issue asks for it).
pub fn reset_fields(settings: &mut Settings, sub: Sub) {
    let defaults = Settings::default();
    for field in fields_on(sub) {
        if field != "language" {
            copy_field(settings, &defaults, field);
        }
    }
    // (what a theme bundle replaced is put back when the theme goes: after a reset of the theme page it would bring old values back)
    if fields_on(sub).contains(&"theme_folder") {
        settings.before_bundle = None;
    }
}

/// The reset-all (issue 2143): every field that belongs to a page, plus the few that belong to none, back to its default —
/// except the language (kept, as the issue asks) and the [`KEEP_ALWAYS`] / [`KEEP_PRIVATE`] fields above.
pub fn reset_all_fields(settings: &mut Settings) {
    let mut target = Settings::default();
    target.language = settings.language;
    for field in KEEP_ALWAYS.iter().chain(KEEP_PRIVATE.iter()) {
        copy_field(&mut target, settings, field);
    }
    *settings = target;
}

fn copy_field(to: &mut Settings, from: &Settings, field: &str) {
    let from_table = toml::Table::try_from(from.clone()).unwrap_or_default();
    let mut table = toml::Table::try_from(to.clone()).unwrap_or_default();
    match from_table.get(field) {
        Some(value) => {
            table.insert(field.to_string(), value.clone());
        }
        None => {
            table.remove(field);
        }
    }
    if let Ok(restored) = Settings::parse_lenient_pub(&toml::to_string(&table).unwrap_or_default()) {
        *to = restored;
    }
}

/// The fields of `settings` that a reset of `sub` would put back — shown in the confirmation, so the user sees what resets.
/// (The language is not among them even on its own page: it stays.)
pub fn changed_on(settings: &Settings, sub: Sub) -> Vec<&'static str> {
    let defaults = Settings::default();
    let mine = toml::Table::try_from(settings.clone()).unwrap_or_default();
    let theirs = toml::Table::try_from(&defaults).unwrap_or_default();
    fields_on(sub)
        .into_iter()
        .filter(|f| *f != "language" && mine.get(*f) != theirs.get(*f))
        .collect()
}

/// The fields the reset-all would put back in `settings` (for the confirmation).
pub fn changed_all(settings: &Settings) -> Vec<&'static str> {
    let defaults = Settings::default();
    let mine = toml::Table::try_from(settings.clone()).unwrap_or_default();
    let theirs = toml::Table::try_from(&defaults).unwrap_or_default();
    let mut out: Vec<&'static str> = Vec::new();
    for sub in FIELDS_ON.iter().map(|(s, _)| *s) {
        for f in fields_on(sub) {
            if f != "language" && !out.contains(&f) && mine.get(f) != theirs.get(f) {
                out.push(f);
            }
        }
    }
    for f in ONLY_RESET_ALL {
        if mine.get(*f) != theirs.get(*f) {
            out.push(f);
        }
    }
    out
}

/// The names of every field of `Settings` as the file knows them, in declaration order — the list the coverage test checks
/// [`fields_on`], [`KEEP_ALWAYS`], [`KEEP_PRIVATE`] and [`ONLY_RESET_ALL`] against, so a new field cannot slip in unlisted.
/// Kept by hand because a struct field that serialises to nothing at its default leaves no key in the default's table to
/// discover it from; the test also holds it against the default's table, so a serde rename fails loudly instead of silently.
const FIELD_NAMES: &[&str] = &[

    "theme", "language", "default_view", "default_row_size", "default_grid_size", "show_hidden", 
    "preview_open", "picker_preview_open", "picker_sidebar_rail", "picker_see_through", 
    "picker_size", "sidebar_open", "sidebar_rail", "sidebar_width", "explorer_sidebar_width", 
    "sidebar_hidden", "sidebar_folded", "sidebar_text_percent", "sidebar_compact", 
    "sidebar_medium", "sidebar_extra_compact", "drive_places", "drive_place_icons", "home_hidden", 
    "home_split_drives", "recent_cleared_ms", "search_history", "toolbar_hidden", "toolbar_extra", 
    "toolbar_order", "toolbar_right_order", "toolbar_look", "toolbar_icon_size", 
    "toolbar_windows_icons", "sidebar_windows_icons", "toolbar_accent_icons", "menu_windows_icons", 
    "toolbar_commands", "preview_width", "preview_position", "props_size", "app_icon", 
    "preview_height", "preview_picture_height", "preview_details", "renderer", "restore_session", "session_tabs", 
    "session_active", "session_panes", "session_tab_marks", "saved_sessions", "pinned", 
    "folder_aliases", "hidden_drives", "hidden_places", "accent_color", "open_rules", 
    "open_packaged_alone", "run_in_background", "show_perf_info", "notify_long_ops", 
    "sound_long_ops", "auto_update", "beta_updates", "first_start_ms", "starts", "star_asked", 
    "donate_next_ms", "donate_never", "donate_seen",
    "strip_answered_ms", "discord_shown_ms", "discord_answered_ms", "discord_next_ms",
    "review_shown_ms", "review_answered_ms", "review_next_ms",
    "quick_setup_closed", "quick_setup_clicked",
    "tips_off", "tips_done", "tips_waiting", "tip_answered_ms", "adaptive_offered", 
    "background_offered", "background_notice_due", "flight_offered", "show_extensions", "hide_shortcut_extensions", "hide_shortcut_arrows", 
    "keybindings", "dialog_folders", "dialog_last_folders", "dialog_windows_apps", "window", 
    "window_display", "date_format", "startup", "startup_pages", "focus_new_tab", "reuse_existing_tab", "new_tab_opens", 
    "new_tab_folder", "last_tab_close", "tab_close_buttons", "tabs_reach_top", "menu_side_buttons", 
    "menu_show_all", "new_tab_address", "backspace_to_parent", "tc_keys", "tc_confirm_ops", "tc_arrows_unmark", "this_pc_opens_home", "ctrl_number_tabs", 
    "ctrl_9_last_tab", "pages_in_new_tab", "item_hover_details", "launch_in_new_window", "reuse_window_on_launch", 
    "sessions_in_this_window", "dual_pane_new_tabs", "reveal_single_pane", "dual_pane_close", 
    "dual_pane_vertical", "dual_pane_paths", "pane_nav_buttons", "dual_pane_tab_titles", "dual_pane_tab_card", "dual_pane_split", "menu",
    "convert_defaults", "smooth_scroll", "show_scrollbar", "scrollbar_always", "icon_theme", 
    "icon_theme_pack", "animations", "windows_file_explorer_theme", "menu_material", 
    "compact_window", "explorer_metrics", "compact_menus", "commandbar_over_list", 
    "commandbar_on_home", "commandbar_on_home_explorer_look", "picker_search_everywhere", 
    "command_bar_height", "compact_items", "alternating_rows", "heatmap", "tile_name_lines", 
    "tile_size_line", "video_badge", "video_badge_corner", "thumb_app_badge", "backdrop", 
    "solid_cleartype", "tint", "background_image", "background_opacity", "hg_frost", "hg_tint", 
    "hg_refraction", "hg_saturation", "hg_surface", "hg_freeze_behind", "font", "text_percent", 
    "seasonal_decor", "seasonal_desktop_snow", "seasonal_snow_density", "seasonal_snow_amount", "seasonal_snow_size", "seasonal_snow_speed", "seasonal_snow_sway", "seasonal_notice", "seasonal_strip_seen", "show_toolbar", "show_statusbar", 
    "statusbar_media_duration", "sync_layout", "default_sort", "default_sort_desc", "default_sort_then", 
    "default_group", "folders_first", "files_first", "columns", "show_system_files", 
    "show_dot_files", "show_thumbnails", "list_thumbnails", "windows_placeholder_icons", 
    "windows_preview_icons", "bookmarks_bar", "bookmarks_live_drag", "bookmarks_bar_tab_height", 
    "show_overlays", "show_checkboxes", "state_api", "single_click", "open_folders_in_new_tab", 
    "confirm_delete", "delete_to_bin", "warn_extension_change", "fix_name_characters", 
    "rename_several_in_place", "rename_new_item", "select_on_hover", "tabs_fit_names", "list_columns_first", 
    "list_item_width", "ctrl_wheel_layouts", "ctrl_wheel_scrolls", "pinch_zoom", "recent_arrivals", "tab_shows_path", 
    "catch_explorer_windows", "theme_folder", "tab_terminal_button", "type_to_filter", 
    "filter_arrow_navigation", "type_to_search", "double_click_up", "ctrl_double_new_tab", "parent_row", "row_selection_box",
    "select_previous_on_up", "decimal_sizes", "binary_prefixes", "calculate_folder_sizes", 
    "preview_folder_size_on_request", "folder_sizes_on_network", "folder_sizes_everything", 
    "duplicates_min_mb", "folder_size_on_disk", "fast_file_ops", "copy_disk_kinds", "fast_recycle", 
    "copy_verify", "wsl_drop_zone", "copy_speed_limit", "copy_queue_one", "transfer_progress", "status_clear_hours", 
    "thumb_cache_mb", "thumb_disk_cache", "thumb_disk_mb", "show_libraries", 
    "sidebar_user_folders", "hd_pinned_top", "hd_own_window", "hyperdrive_enabled", "hyperdrive_letters", "sidebar_bin_in_list",
    "sidebar_recycle_place", "recycle_pin_position", "addons_auto_update", "sidebar_drive_space", 
    "sidebar_drive_bars", "sidebar_drive_free", "sidebar_network_drives_apart", "sidebar_tree", 
    "sidebar_tree_follow", "address_commands", "address_real_names", "browse_archives", "archive_remember_passwords", 
    "archives_open_in", "quick_compress", "quick_extract", "plain_drag", "spring_folders", 
    "own_thumbnails", "open_after_extract", "extract_taken", "search_index", "name_index", "index_excluded", 
    "index_hard_drives", "index_drives", "index_clouds", "ide_button", "ide_path", "terminal_path", 
    "terminal_profile", "terminal_arguments", "text_editor_path", "git_path", "git_integration", "show_flatten",
    "directlook_enabled", "space_quicklook", "look_pictures_open", "quick_search", 
    "quick_search_keys", "web_search", "quick_search_bookmarks", "quick_search_file_limit", 
    "quick_search_recent", "quick_search_bar", "quick_search_bar_moved", "palette_folder_history", "tab_focus_cycle", "emoji_panel", "dock_enabled", "dock_reserve",
    "dock_maximized_backdrop", "dock_backdrop_always", "dock_position", "dock_weather_city", 
    "dock_weather_location", "dock_own_start", "dock_own_control_centre", 
    "dock_volume_preview_sound", "dock_volume_right_click_menu", "dock_cc_hidden", "dock_own_calendar", "dock_own_notifications", 
    "dock_status_order", "dock_status_hidden", "dock_side_tall", "dock_side_same", 
    "dock_side_size", "dock_autohide", "dock_autohide_windows", "dock_autohide_delay", 
    "dock_autohide_slide", "dock_start_main_only", "dock_calendar_url", "dock_opaque", 
    "dock_adaptive_tone", "dock_performance", "dock_show_desktop", "dock_hypertask", "hypertask_key", "hypersnip_snip", 
    "dock_clock_seconds", "dock_clock_hide_date", "dock_battery_level", "dock_battery_block", "dock_labels", "dock_text_color", "dock_pins_left", "dock_apps_left", 
    "dock_hide_places", "dock_hide_recycle_bin", "dock_hide_downloads", "dock_running_divider", "dock_recent_apps", 
    "dock_switcher_hover_selects", "dock_switcher_leave_grave", "dock_app_badges", "dock_attention_bounce", "dock_lively", "dock_lock_icons", 
    "dock_corner_radius", "dock_preview_size", "dock_ignored_apps", "dock_search", 
    "dock_search_hypersearch", "dock_tray_compact", "dock_tray_two_rows", "dock_scroll_volume", "dock_scroll_volume_overall", 
    "dock_magnify", "dock_hover_previews", "dock_preview_middle_close", "dock_app_menu", 
    "dock_gap_menu", "dock_edge_gap", "dock_thin_when_maximized", "dock_compact_when_thin", "dock_window_title_size", "dock_pins_main_only", 
    "dock_start_recommended", "dock_power_skip_confirmation", "dock_start_grow", "dock_start_size", "dock_size", "dock_all_monitors", "shell_clip_panel", 
    "dock_apps_where", "shell_desktop_cover", "shell_win_key", "shell_own_switcher", 
    "shell_tray_host", "shell_hide_taskbar", "shell_taskbar_fully_hidden", "dock_minimize_flight", 
    "snip_autosave", "dock_one_switch", "parts_unnamed_in_old_file", "desktop_icon_this_pc", 
    "desktop_icon_user_files", "desktop_icon_network", "desktop_icon_recycle_bin", 
    "desktop_icon_control_panel", "desktop_show_icons", "desktop_corner_radius", 
    "desktop_live_wallpaper", "live_wallpaper_offered", "live_wallpaper_notice_due", 
    "desktop_copy_windows", "ferry_enabled", "ferry_visibility", "ferry_name", "ferry_inbox", 
    "hd_downloads", "ferry_auto_accept_trusted", "show_whats_new", "whats_new_seen", 
    "accent_active_tab", "accent_address_bar", "accent_commandbar", "archive_choices", "cursor_blur", "cursor_blur_hide", "cursor_blur_length", "cursor_blur_opacity", "cursor_blur_speed", "cursor_shake", "details_name_only", "dialog_placement", "dock_backdrop_hide_maximized", "dock_bar_app_theme", "dock_hyperisland", "dock_hyperisland_lock_keys", "dock_icon_shadow", "dock_keep_thin_on_hover", "dock_middle_low", "dock_language_hint", "dock_left_centre", "dock_left_centre_space", "dock_reveal_delay", "dock_show_task_manager", "dock_start_app_overview", "dock_start_icon", "dock_tray_all_icons", "dock_volume_mixer", "dock_win_search", "dock_window_titles", "double_click_closes_tab", "folder_animations", "folder_size_on_hover", "heatmap_style", "hg_flat_maximized", "home_drives_list", "new_tabs_beside", "paste_image_format", "preview_autoplay_video", "preview_compare", "preview_narrow_mode", "quicklook_path", "seasonal_decor_no_dock", "seasonal_reset_done", "shell_volume_keys", "sidebar_groups_on", "sidebar_recent", "snip_sound", "space_seer", "usb_stop_hotkey", "usb_stop_hotkey_keys", "vertical_tabs", "vertical_tabs_collapsed", "vertical_tabs_width",
];

/// The fields each sub-page draws (see the module doc). Fields drawn on no page are in [`ONLY_RESET_ALL`] (reset by the
/// reset-all alone) or kept ([`KEEP_ALWAYS`] / [`KEEP_PRIVATE`]).
const FIELDS_ON: &[(Sub, &[&str])] = &[

    (Sub::GeneralLanguage, &["binary_prefixes", "date_format", "decimal_sizes", "language", "quick_setup_closed", "startup", "tips_off"]),
    (Sub::GeneralStartup, &["quick_setup_closed", "run_in_background", "startup", "startup_pages", "tips_off"]),
    (Sub::GeneralOps, &["notify_long_ops", "sound_long_ops", "status_clear_hours", "transfer_progress"]),
    (Sub::GeneralBackup, &[]),
    (Sub::GeneralSeasonal, &["seasonal_decor", "seasonal_decor_no_dock", "seasonal_desktop_snow", "seasonal_snow_density", "seasonal_snow_amount", "seasonal_snow_size", "seasonal_snow_speed", "seasonal_snow_sway"]),
    (Sub::AppearanceTheme, &["accent_color", "app_icon", "backdrop", "background_image", "background_opacity", "font", "hg_freeze_behind", "hg_frost", "hg_refraction", "hg_saturation", "hg_surface", "hg_tint", "icon_theme", "icon_theme_pack", "menu_material", "solid_cleartype", "text_percent", "theme", "theme_folder", "tint"]),
    (Sub::AppearanceWindow, &["animations", "compact_menus", "compact_window", "explorer_metrics", "scrollbar_always", "show_scrollbar", "show_statusbar", "statusbar_media_duration", "windows_file_explorer_theme"]),
    (Sub::AppearanceBars, &["bookmarks_bar", "bookmarks_bar_tab_height", "bookmarks_live_drag", "command_bar_height", "commandbar_on_home", "commandbar_on_home_explorer_look", "commandbar_over_list", "show_toolbar", "toolbar_accent_icons", "toolbar_commands", "toolbar_extra", "toolbar_hidden", "toolbar_icon_size", "toolbar_look", "toolbar_order", "toolbar_right_order", "toolbar_windows_icons"]),
    (Sub::AppearanceSidebar, &["hidden_drives", "hidden_places", "pinned", "recycle_pin_position", "show_libraries", "sidebar_compact", "sidebar_drive_bars", "sidebar_drive_free", "sidebar_drive_space", "sidebar_extra_compact", "sidebar_hidden", "sidebar_medium", "sidebar_network_drives_apart", "sidebar_open", "sidebar_rail", "sidebar_recycle_place", "sidebar_text_percent", "sidebar_tree", "sidebar_tree_follow", "sidebar_user_folders", "sidebar_width", "sidebar_windows_icons"]),
    (Sub::AppearanceHome, &["home_hidden", "home_split_drives", "recent_arrivals"]),
    (Sub::Tabs, &["ctrl_9_last_tab", "ctrl_number_tabs", "focus_new_tab", "last_tab_close", "launch_in_new_window", "reuse_window_on_launch", "new_tab_address", "new_tab_folder", "new_tab_opens", "pages_in_new_tab", "reuse_existing_tab", "sessions_in_this_window", "tab_close_buttons", "tab_shows_path", "tab_terminal_button", "tabs_fit_names", "tabs_reach_top"]),
    (Sub::TwinPane, &["dual_pane_close", "dual_pane_new_tabs", "dual_pane_paths", "pane_nav_buttons", "dual_pane_split", "dual_pane_tab_card", "dual_pane_tab_titles", "dual_pane_vertical", "reveal_single_pane"]),
    (Sub::FilesView, &["alternating_rows", "columns", "compact_items", "files_first", "heatmap", "hide_shortcut_arrows", "hide_shortcut_extensions", "list_columns_first", "list_item_width", "list_thumbnails", "parent_row", "show_checkboxes", "show_dot_files", "show_extensions", "show_hidden", "show_overlays", "show_system_files", "show_thumbnails", "thumb_app_badge", "tile_name_lines", "tile_size_line", "video_badge", "video_badge_corner", "windows_placeholder_icons", "windows_preview_icons"]),
    (Sub::FilesLayout, &["columns", "ctrl_wheel_layouts", "ctrl_wheel_scrolls", "pinch_zoom", "default_grid_size", "default_group", "default_row_size", "default_sort", "default_sort_desc", "default_sort_then", "default_view", "files_first", "folders_first", "list_columns_first", "list_item_width", "sync_layout"]),
    (Sub::FilesBehaviour, &["address_commands", "address_real_names", "backspace_to_parent", "ctrl_double_new_tab", "double_click_up", "filter_arrow_navigation", "item_hover_details", "open_folders_in_new_tab", "row_selection_box", "select_on_hover", "select_previous_on_up", "show_hidden", "single_click", "tc_keys", "tc_confirm_ops", "tc_arrows_unmark", "this_pc_opens_home", "type_to_filter", "type_to_search"]),
    (Sub::FilesDelete, &["confirm_delete", "delete_to_bin", "fast_recycle", "fix_name_characters", "rename_new_item", "rename_several_in_place", "warn_extension_change"]),
    (Sub::FilesCopy, &["copy_disk_kinds", "copy_queue_one", "copy_speed_limit", "copy_verify", "fast_file_ops", "plain_drag", "spring_folders", "wsl_drop_zone"]),
    (Sub::FilesArchives, &["archive_remember_passwords", "archives_open_in", "browse_archives", "convert_defaults", "extract_taken", "open_after_extract", "quick_compress", "quick_extract"]),
    (Sub::FilesSizes, &["calculate_folder_sizes", "duplicates_min_mb", "folder_size_on_disk", "folder_sizes_everything", "folder_sizes_on_network"]),
    (Sub::FilesPreview, &["preview_details", "preview_folder_size_on_request", "preview_height", "preview_open", "preview_picture_height", "preview_position", "preview_width"]),
    (Sub::Tags, &[]),
    (Sub::Aliases, &["folder_aliases"]),
    (Sub::FileTypes, &["open_packaged_alone", "open_rules"]),
    (Sub::ContextMenu, &["menu", "menu_show_all", "menu_side_buttons", "menu_windows_icons", "show_flatten"]),
    (Sub::Shortcuts, &["shell_clip_panel", "emoji_panel", "keybindings", "palette_folder_history", "snip_autosave", "tab_focus_cycle"]),
    (Sub::Scrolling, &["smooth_scroll"]),
    // (the HyperMouse page had no row here: its "Reset to defaults" changed nothing, reported on Discord for 1.3.0)
    (Sub::HyperMouse, &["cursor_blur", "cursor_blur_hide", "cursor_blur_length", "cursor_blur_opacity", "cursor_blur_speed", "cursor_shake"]),
    (Sub::HyperSearch, &["quick_search", "quick_search_bar", "quick_search_bar_moved", "quick_search_bookmarks", "quick_search_file_limit", "quick_search_keys", "quick_search_recent", "web_search"]),
    (Sub::FileSearch, &["index_clouds", "index_drives", "index_excluded", "index_hard_drives", "name_index", "search_index"]),
    (Sub::DockGeneral, &["dock_adaptive_tone", "dock_all_monitors", "dock_apps_left", "dock_autohide", "dock_autohide_delay", "dock_autohide_slide", "dock_autohide_windows", "dock_backdrop_always", "dock_corner_radius", "dock_edge_gap", "dock_enabled", "dock_gap_menu", "dock_hypertask", "dock_labels", "dock_text_color", "dock_lively", "dock_lock_icons", "dock_magnify", "dock_maximized_backdrop", "dock_minimize_flight", "dock_opaque", "dock_performance", "dock_pins_left", "dock_position", "dock_preview_size", "dock_reserve", "dock_scroll_volume", "dock_scroll_volume_overall", "dock_show_desktop", "dock_side_same", "dock_side_size", "dock_side_tall", "dock_size", "dock_start_grow", "dock_switcher_hover_selects", "dock_switcher_leave_grave", "dock_tray_compact", "dock_tray_two_rows", "dock_weather_location", "shell_desktop_cover", "shell_hide_taskbar", "shell_own_switcher", "shell_taskbar_fully_hidden", "shell_tray_host", "shell_win_key"]),
    (Sub::DockLeft, &["dock_own_start", "dock_power_skip_confirmation", "dock_search", "dock_search_hypersearch", "dock_start_main_only", "dock_start_recommended", "dock_start_size", "dock_weather_location"]),
    (Sub::DockMiddle, &["dock_app_badges", "dock_app_menu", "dock_apps_where", "dock_attention_bounce", "dock_compact_when_thin", "dock_hide_downloads", "dock_hide_recycle_bin", "dock_hover_previews", "dock_ignored_apps", "dock_middle_low", "dock_pins_main_only", "dock_preview_middle_close", "dock_recent_apps", "dock_running_divider", "dock_thin_when_maximized", "dock_window_title_size"]),
    (Sub::DockRight, &["dock_battery_block", "dock_battery_level", "dock_calendar_url", "dock_cc_hidden", "dock_clock_hide_date", "dock_clock_seconds", "dock_own_calendar", "dock_own_control_centre", "dock_own_notifications", "dock_status_hidden", "dock_status_order", "dock_volume_preview_sound", "dock_volume_right_click_menu"]),
    (Sub::Desktop, &["desktop_copy_windows", "desktop_corner_radius", "desktop_icon_control_panel", "desktop_icon_network", "desktop_icon_recycle_bin", "desktop_icon_this_pc", "desktop_icon_user_files", "desktop_live_wallpaper", "desktop_show_icons", "shell_desktop_cover"]),
    (Sub::Integration, &["catch_explorer_windows", "dialog_windows_apps", "picker_see_through", "picker_sidebar_rail"]),
    (Sub::LookWindow, &["directlook_enabled", "look_pictures_open", "space_quicklook"]),
    (Sub::LookContent, &[]),
    (Sub::LookTypes, &[]),
    (Sub::Addons, &["addons_auto_update", "hd_downloads", "hd_own_window", "hypertask_key", "hypersnip_snip", "hyperdrive_enabled", "hyperdrive_letters"]),
    (Sub::Ferry, &["ferry_auto_accept_trusted", "ferry_enabled", "ferry_visibility"]),
    (Sub::Organizer, &[]),
    (Sub::Performance, &["renderer", "show_perf_info", "thumb_cache_mb", "thumb_disk_cache", "thumb_disk_mb"]),
    (Sub::Admin, &[]),
    (Sub::Developer, &["git_integration", "git_path", "ide_button", "ide_path", "state_api", "terminal_path", "terminal_profile", "terminal_arguments", "text_editor_path"]),
    (Sub::Diagnostics, &[]),
    (Sub::Speed, &[]),
    (Sub::About, &["auto_update", "beta_updates", "show_whats_new"]),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Every field is accounted for exactly as named: on a page, kept always, kept private, or reset-all only. A new field of
    /// `Settings` fails here until it is put in one of the lists (and, where it belongs, on its page).
    #[test]
    fn every_field_is_on_a_page_or_kept_or_named() {
        let mut named: Vec<&str> = Vec::new();
        for (_, fields) in FIELDS_ON.iter() {
            named.extend(fields.iter().copied());
        }
        named.extend(KEEP_ALWAYS.iter().copied());
        named.extend(KEEP_PRIVATE.iter().copied());
        named.extend(ONLY_RESET_ALL.iter().copied());
        let mut missing: Vec<&str> = FIELD_NAMES.iter().copied().filter(|f| !named.contains(f)).collect();
        let mut extra: Vec<&str> = named.iter().copied().filter(|f| !FIELD_NAMES.contains(f)).collect();
        missing.sort(); extra.sort(); missing.dedup(); extra.dedup();
        assert!(missing.is_empty(), "fields on no list (put each on its page, or in KEEP_ALWAYS / KEEP_PRIVATE / ONLY_RESET_ALL): {missing:?}");
        assert!(extra.is_empty(), "names that are not fields of Settings (a serde rename?): {extra:?}");
        // the hand-kept names agree with the default's table wherever the default writes a key
        let table = toml::Table::try_from(Settings::default()).unwrap();
        let renamed: Vec<&str> = table.keys().map(String::as_str).filter(|k| !FIELD_NAMES.contains(k)).collect();
        assert!(renamed.is_empty(), "keys of the default's table that FIELD_NAMES does not name (a serde rename?): {renamed:?}");
    }

    /// A reset puts a page's fields back and leaves the rest: a field of another page, and the language, stay.
    #[test]
    fn a_pages_reset_puts_its_fields_back_and_keeps_the_rest() {
        let mut s = Settings::default();
        s.delete_to_bin = false;
        s.theme = crate::settings::ThemePref::Dark;
        s.language = crate::i18n::Lang::En;
        reset_fields(&mut s, Sub::FilesDelete);
        assert!(s.delete_to_bin, "the page's own field went back");
        assert_eq!(s.theme, crate::settings::ThemePref::Dark, "another page's field stayed");
        assert_eq!(s.language, crate::i18n::Lang::En, "the language stays (issue 2143)");
        reset_fields(&mut s, Sub::AppearanceTheme);
        assert_eq!(s.theme, crate::settings::ThemePref::System, "the theme page resets the theme");
        assert_eq!(s.language, crate::i18n::Lang::En, "the language still stays");
    }

    /// The reset-all puts every page's fields back, keeps the language (issue 2143) and the kept groups, and leaves no key
    /// for what it reset (the file is a fresh install's for those fields).
    #[test]
    fn the_reset_all_keeps_the_language_the_bookkeeping_and_the_history() {
        let mut s = Settings::default();
        s.delete_to_bin = false;
        s.language = crate::i18n::Lang::En;
        s.starts = 42;
        s.strip_answered_ms = 100;
        s.discord_shown_ms = 200;
        s.discord_answered_ms = 300;
        s.discord_next_ms = 400;
        s.review_shown_ms = 500;
        s.review_answered_ms = 600;
        s.review_next_ms = 700;
        s.tips_done = vec!["x".into()];
        s.search_history = vec!["secret".into()];
        s.session_tabs = vec!["C:\\".into()];
        s.dock_weather_city = "Erzincan".into();
        reset_all_fields(&mut s);
        assert!(s.delete_to_bin);
        assert_eq!(s.language, crate::i18n::Lang::En);
        assert_eq!(s.starts, 42, "the bookkeeping stayed");
        assert_eq!(s.strip_answered_ms, 100);
        assert_eq!((s.discord_shown_ms, s.discord_answered_ms, s.discord_next_ms), (200, 300, 400));
        assert_eq!((s.review_shown_ms, s.review_answered_ms, s.review_next_ms), (500, 600, 700));
        assert_eq!(s.tips_done, vec![String::from("x")]);
        assert_eq!(s.search_history, vec![String::from("secret")], "the history stayed");
        assert_eq!(s.session_tabs, vec![String::from("C:\\")], "the saved tabs stayed (issue 2143)");
        assert_eq!(s.dock_weather_city, "Erzincan");
        let table = toml::Table::try_from(&s).unwrap();
        assert_eq!(table.get("delete_to_bin"), Some(&toml::Value::Boolean(true)), "a reset field goes back to its default in the file");
    }

    /// A page with no fields of its own (the tags page: the tags live in `tags.json`, not in Settings) resets nothing.
    #[test]
    fn a_page_without_fields_resets_nothing() {
        let mut s = Settings::default();
        s.delete_to_bin = false;
        let before = s.clone();
        reset_fields(&mut s, Sub::Tags);
        assert_eq!(toml::Table::try_from(&s).unwrap(), toml::Table::try_from(&before).unwrap());
    }
}
