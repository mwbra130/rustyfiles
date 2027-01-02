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
//! Which page resets a field is not a list of its own any more: it is the field's one home in the settings registry
//! (`settings_spec::PLACEMENT`, design 4.1 and step M25), on the sub-page that draws that home today (`settings_nav::drawn_on`).
//! WHY: the hand-kept lists drifted from the pages in every inventory of the redesign (a field reset by two pages, by none, or by
//! a page that no longer drew it). A field kept with its page without a control of its own (the sidebar's width, the bookmarks
//! bar's height, a migrated switch) is reset by that page too; the reset-all reaches every field a page resets.
//!
//! DirectLook's pages draw most of their settings from a file of its own (`directlook.toml`, [`LookSettings`]): [`look_changed_on`]
//! and [`reset_look_fields`] do for it what the rest does for [`Settings`].
//!
//! This module is pure: it names fields and copies values. The page applies the result through `settings::update`, so the saved
//! file, the dock process, DirectLook's reload and the icon caches all follow the usual path.

use crate::look::config::LookSettings;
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
/// - `disk_list_width`: the disk usage page's divider, as it was last dragged.
/// - `dock_one_switch`: set once a build with the one switch has read the file; the parts it held off are `migrate`'s business.
/// - `dock_bar_before`: the one bar's look, put aside while the Dock has no bar.
/// - `sidebar_devices_split`: the devices hidden with the drives were given their own switch, once.
/// - `parts_unnamed_in_old_file`: serde-skipped, the migration's working set; never in the file to begin with.
pub(crate) const KEEP_ALWAYS: &[&str] = &[
    "disk_list_width",

    "strip_answered_ms", "discord_shown_ms", "discord_answered_ms", "discord_next_ms",
    "review_shown_ms", "review_answered_ms", "review_next_ms",
    "adaptive_offered", "background_notice_due", "background_offered", "dock_bar_before", "dock_one_switch", "flight_offered", 
    "donate_never", "donate_next_ms", "donate_seen", "first_start_ms", "live_wallpaper_notice_due", 
    "live_wallpaper_offered", "parts_unnamed_in_old_file", "quick_setup_clicked", 
    "seasonal_notice", "seasonal_strip_seen", "star_asked", "starts", "tip_answered_ms", 
    "tips_done", "tips_waiting", "whats_new_seen", 
    "seasonal_reset_done", "sidebar_devices_split",
];

/// Fields no reset touches: this machine's own history, the same ones an export leaves out
/// (`settings_transfer::PRIVATE_KEYS`): the last session's tabs and panes, the searches typed, the folders the dialogs last
/// opened in, the weather city, Ferry's name and inbox, the recent-items clearing moment, the window's placement — and the
/// picker dialogs' remembered size and pane, the last search's globe position, and the sidebar click's own memory
/// (`sidebar_folded`: "not a choice of Settings", the struct says so) — and what the user removed from Recent
/// (`recent_hidden`, `recent_removed`, paths of this PC, kept out of an export too).
/// `sidebar_groups` is kept by resets but still exported: the user's own groups are no setting a reset should take away.
pub(crate) const KEEP_PRIVATE: &[&str] = &[
    "start_search_history",

    "dialog_folders", "dialog_last_folders", "dock_weather_city", "ferry_inbox", "ferry_name", 
    "picker_place", "picker_preview_open", "picker_search_everywhere", "picker_size", "props_size", 
    "recent_cleared_ms", "saved_sessions", "search_history", "session_active", "session_panes", 
    "session_tab_marks", "session_tab_used", "session_tabs", "sidebar_folded", "window", "window_display", "archive_window_size",
    "recent_hidden", "recent_removed", "sidebar_groups",
    // (the projects are the user's own as the groups are)
    "projects", "project_open", "projects_outside_pinned", "projects_outside_groups",
    // (what Settings itself remembers, M26: the changes the Overview can undo would undo the reset itself, and the page it opens on
    // is no setting)
    "settings_recent", "settings_page",
];

/// DirectLook's own settings, in `directlook.toml` (look/config.rs: a file of its own, so the two processes do not write over each
/// other's changes): the fields each of its pages puts back, by the rule of [`fields_on`] (what the page draws, and the state kept
/// with no control of its own). WHY: the DirectLook pages' "Reset to defaults" reset nothing of this file (design 1.7, inventory-d
/// §6); only the three switches kept in `settings.toml` went back.
pub(crate) const LOOK_FIELDS_ON: &[(Sub, &[&str])] = &[
    (Sub::LookWindow, &["look_auto_reload", "look_backdrop", "look_backdrop_color", "look_close_on_lost_focus", "look_fit_each_file", "look_focus_on_open", "look_hold_to_close", "look_ignore_quicklook", "look_keys_from_list", "look_show_in_taskbar", "look_show_reload", "look_software_render", "look_svg_web", "look_system_wide", "look_text_detect_format", "look_topmost", "look_transition", "look_tray_icon"]),
    (Sub::LookContent, &["look_ext_allow_mode", "look_ext_allowlist", "look_ext_blocklist", "look_f3d", "look_image_theme", "look_loop", "look_muted", "look_pdf_borderless", "look_text_font", "look_text_font_size", "look_text_line_numbers", "look_text_wrap"]),
];

/// DirectLook's bookkeeping, which no reset touches: `look_topmost_settled`, the one-time turn of "Always on top" off was made
/// (`LookSettings::load`); a reset would make it again. And `look_volume`, the volume its player was left at. (Named for the coverage test, which holds the lists against the struct.)
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const LOOK_KEEP: &[&str] = &["look_topmost_settled", "look_volume"];

/// The DirectLook fields a reset of `sub` puts back (none for a page that is not DirectLook's).
pub fn look_fields_on(sub: Sub) -> Vec<&'static str> {
    LOOK_FIELDS_ON.iter().find(|(s, _)| *s == sub).map(|(_, fields)| fields.to_vec()).unwrap_or_default()
}

/// The DirectLook fields of `look` that a reset of `sub` would put back (for the confirmation).
pub fn look_changed_on(look: &LookSettings, sub: Sub) -> Vec<&'static str> {
    let mine = toml::Table::try_from(look.clone()).unwrap_or_default();
    let theirs = toml::Table::try_from(LookSettings::default()).unwrap_or_default();
    look_fields_on(sub).into_iter().filter(|f| mine.get(*f) != theirs.get(*f)).collect()
}

/// Whether `field` is one of DirectLook's own file that a reset puts back (`look_pictures_open` is not: it is in `settings.toml`).
pub(crate) fn is_look_field(field: &str) -> bool {
    LOOK_FIELDS_ON.iter().any(|(_, fields)| fields.contains(&field))
}

/// Puts these DirectLook fields back to [`LookSettings::default`]'s values, leaving the rest of the file as it is.
pub fn reset_look_fields(look: &mut LookSettings, fields: &[&str]) {
    let defaults = toml::Table::try_from(LookSettings::default()).unwrap_or_default();
    let mut table = toml::Table::try_from(look.clone()).unwrap_or_default();
    for &field in fields {
        // (a field whose default writes no key, "no colour": its key goes)
        match defaults.get(field) {
            Some(value) => {
                table.insert(field.to_string(), value.clone());
            }
            None => {
                table.remove(field);
            }
        }
    }
    match toml::Value::Table(table).try_into::<LookSettings>() {
        Ok(back) => *look = back,
        Err(e) => log::warn!("directlook settings: the reset could not be read back: {e}"),
    }
}

/// Whether a page reset may touch a placed field: a setting of a page, not bookkeeping and not this PC's own history.
fn reset_by_a_page(place: &crate::settings_spec::Place) -> bool {
    place.role != crate::settings_spec::Role::Bookkeeping && !KEEP_PRIVATE.contains(&place.field)
}

/// The sub-page whose reset puts `field` back: the one that draws its home today. `None` for bookkeeping, this PC's own
/// history and a name that is no field.
pub(crate) fn sub_of_field(field: &str) -> Option<Sub> {
    let place = crate::settings_spec::place_of(field).filter(|p| reset_by_a_page(p))?;
    place.page.map(crate::settings_nav::drawn_on)
}

/// The fields drawn on a sub-page: resetting that page puts exactly these back to their defaults.
///
/// Read from the registry (each field's one home, on the sub-page that draws that page), so it is what the page draws, including
/// the settings kept there without a control of their own (the sidebar's pinned folders and hidden sections are set from the
/// sidebar itself, the bookmarks bar's height from its own menu). A link to another page's setting is not its field.
pub fn fields_on(sub: Sub) -> Vec<&'static str> {
    crate::settings_spec::PLACEMENT
        .iter()
        .filter(|p| reset_by_a_page(p) && p.page.map(crate::settings_nav::drawn_on) == Some(sub))
        .map(|p| p.field)
        .collect()
}

/// The fields a reset of `sub` puts back to their defaults in `settings`, leaving everything else as it is. `language` is kept
/// even on the language page (the issue asks for it).
pub fn reset_fields(settings: &mut Settings, sub: Sub) {
    let defaults = Settings::default();
    // (the pinned folders of an open project are the project's: it is put away first, so the reset does not empty it)
    if fields_on(sub).contains(&"pinned") {
        crate::projects::open(settings, None);
    }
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
    crate::projects::open(settings, None);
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
    // (every field a page resets: since the resets come from the registry no setting is left to the reset-all alone)
    crate::settings_spec::PLACEMENT
        .iter()
        .filter(|p| reset_by_a_page(p) && p.field != "language" && mine.get(p.field) != theirs.get(p.field))
        .map(|p| p.field)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every field is accounted for once: reset by exactly one page (its home's), or kept always, or kept private. A new field
    /// of `Settings` fails here (and in `settings_spec`'s placement test) until it is placed. The kept lists name only fields,
    /// and the file's keys are the struct's fields, so a serde rename fails loudly instead of silently resetting nothing.
    #[test]
    fn every_field_is_on_one_page_or_kept() {
        let in_struct = crate::settings_spec::struct_fields();
        let subs: Vec<Sub> = crate::settings_nav::SUBS.iter().map(|i| i.sub).collect();
        for f in &in_struct {
            let kept = KEEP_ALWAYS.contains(f) || KEEP_PRIVATE.contains(f);
            let pages: Vec<Sub> = subs.iter().copied().filter(|s| fields_on(*s).contains(f)).collect();
            assert!(kept != (pages.len() == 1), "{f}: kept {kept}, reset by {pages:?} (exactly one of the two)");
            assert_eq!(sub_of_field(f), pages.first().copied(), "{f}");
        }
        for f in KEEP_ALWAYS.iter().chain(KEEP_PRIVATE.iter()) {
            assert!(in_struct.contains(f), "{f} is kept but is no field of Settings (a serde rename?)");
        }
        let table = toml::Table::try_from(Settings::default()).unwrap();
        let renamed: Vec<&str> = table.keys().map(String::as_str).filter(|k| !in_struct.contains(k)).collect();
        assert!(renamed.is_empty(), "keys of the default's table that are no field of struct Settings (a serde rename?): {renamed:?}");
    }

    /// What the reset-all lists as changed is what it puts back: every field a page resets, and nothing it keeps.
    #[test]
    fn the_reset_all_lists_every_page_field() {
        let mut s = Settings::default();
        s.vertical_tabs = !s.vertical_tabs;
        s.dock_hyperisland = !s.dock_hyperisland;
        s.starts = 7;
        s.search_history = vec!["x".into()];
        s.language = crate::i18n::Lang::En;
        let mut changed = changed_all(&s);
        changed.sort();
        assert_eq!(changed, ["dock_hyperisland", "vertical_tabs"]);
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
    fn a_reset_keeps_the_folders_of_an_open_project() {
        let reset_page = |s: &mut Settings| reset_fields(s, sub_of_field("pinned").unwrap());
        for reset in [&reset_page as &dyn Fn(&mut Settings), &reset_all_fields] {
            let mut s = Settings { projects_on: true, ..Default::default() };
            crate::projects::add(&mut s, "Farm", Some("C:/farm".into()));
            reset(&mut s);
            assert_eq!(s.projects[0].pinned, [std::path::PathBuf::from("C:/farm")]);
            assert_eq!((s.project_open, s.pinned), (None, Settings::default().pinned));
        }
    }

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
        s.sidebar_groups = vec![crate::settings::SidebarGroup { name: "Work".into(), ..Default::default() }];
        s.recent_removed = vec![("C:\\x".into(), 1)];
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
        assert_eq!(s.sidebar_groups.len(), 1, "the user's own sidebar groups stayed");
        assert_eq!(s.recent_removed.len(), 1, "what was taken off Recent stayed");
        let table = toml::Table::try_from(&s).unwrap();
        assert_eq!(table.get("delete_to_bin"), Some(&toml::Value::Boolean(true)), "a reset field goes back to its default in the file");
    }

    /// Every field of DirectLook's file is reset by one of its pages or kept, once (read from the struct's source, so a new field
    /// fails here until it is placed); and a page's reset puts its own fields back and leaves the other page's.
    #[test]
    fn directlooks_pages_reset_its_own_file() {
        let src = include_str!("look/config.rs");
        let body = src.split_once("pub struct LookSettings {").unwrap().1.split_once("\n}").unwrap().0;
        let fields: Vec<&str> = body.lines().filter_map(|l| l.trim().strip_prefix("pub ")?.split_once(':').map(|(n, _)| n.trim())).collect();
        assert!(fields.len() >= 27, "the source scan found too little: {fields:?}");
        let mut named: Vec<&str> = LOOK_FIELDS_ON.iter().flat_map(|(_, f)| f.iter().copied()).chain(LOOK_KEEP.iter().copied()).collect();
        named.sort();
        let mut want = fields.clone();
        want.sort();
        assert_eq!(named, want, "each field of LookSettings on one page's list or kept, once");
        let mut l = LookSettings { look_loop: true, look_topmost: true, look_backdrop_color: Some(0x123456), look_topmost_settled: false, ..LookSettings::default() };
        assert_eq!(look_changed_on(&l, Sub::LookContent), vec!["look_loop"]);
        assert_eq!(look_changed_on(&l, Sub::LookWindow), vec!["look_backdrop_color", "look_topmost"]);
        reset_look_fields(&mut l, &look_fields_on(Sub::LookContent));
        assert!(!l.look_loop, "the page's own field went back");
        assert!(l.look_topmost, "the other page's stayed");
        reset_look_fields(&mut l, &look_fields_on(Sub::LookWindow));
        assert!(!l.look_topmost);
        assert_eq!(l.look_backdrop_color, None, "a field whose default writes no key goes back too");
        assert!(!l.look_topmost_settled, "the bookkeeping stays");
        assert!(look_fields_on(Sub::FilesView).is_empty(), "no other page touches the file");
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
