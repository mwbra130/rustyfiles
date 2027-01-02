//! Settings › Advanced › Export / Import settings: the settings file made to travel to another PC (issue 432).
//!
//! Two things a plain copy of `settings.toml` got wrong there:
//! - "rustyfiles in Open / Save dialogs" lives in Windows' registry, not in the file, so an export left it out and the other PC kept
//!   its own (on). The export writes it as `open_save_dialogs`, the import sets it.
//! - Paths of the user's own profile (`C:\Users\me\Downloads`, the pinned folders above all) named a folder only this PC has. The
//!   export writes them as `%USERPROFILE%\Downloads`, and the import puts the profile of the PC it runs on back in.

/// The key the Open / Save dialog choice is written under in an exported file.
pub const DIALOGS_KEY: &str = "open_save_dialogs";

/// Settings that name a program rustyfiles starts, or a file or folder it loads from wherever the value points: a settings file from
/// someone else must not change them without the user saying so (a private security report: an imported file set the Git program,
/// which runs as soon as a Git folder is browsed). [`changed_programs`] finds them in a file; the import asks first.
///
/// The picture behind the window and the Dock's Start icon are files read from wherever their value points (a path on another
/// computer makes Windows sign in there), and Ferry's switches open a listener on the network and say whose files are taken without
/// asking: the same kind of setting, added after the list was made (a second private report, 2026-12-15).
pub const PROGRAM_KEYS: &[&str] = &[
    "git_path",
    "ide_path",
    "terminal_path",
    // (the profile names what the terminal starts)
    "terminal_profile",
    "terminal_arguments",
    "text_editor_path",
    "docx_template",
    "quicklook_path",
    "open_rules",
    "toolbar_commands",
    "app_icon",
    "theme_folder",
    "background_image",
    "dock_start_icon",
    "dock_task_manager_program",
    "ferry_enabled",
    "ferry_visibility",
    "ferry_auto_accept_trusted",
    // (any program may then ask which folders are open)
    "state_api",
];

/// Settings that hold folders. One on another computer makes Windows sign in there as soon as the folder is looked at, so the import
/// asks first when the file brings an address this PC's settings do not have (reported privately). The folders of projects, of sidebar
/// groups and of the Drives section are folders of the sidebar like the pinned ones.
pub const FOLDER_KEYS: &[&str] = &[
    "pinned",
    "startup_pages",
    "new_tab_folder",
    "folder_aliases",
    "drive_places",
    "sidebar_groups",
    "projects",
    "projects_outside_pinned",
    "projects_outside_groups",
    "index_let_in",
    "index_drives",
];

/// Which releases the updater takes: a file from someone who follows the test builds must not move this PC to them without a word.
const CHANNEL_KEY: &str = "beta_updates";

/// What this PC keeps to itself: the history of searches and of the folders open, the sessions, the folders apps' dialogs start in,
/// the weather city, and Ferry's name and inbox. Left out of an export (a private security report: an exported file shared with others
/// carried them), and kept as they are at an import.
pub const PRIVATE_KEYS: &[&str] = &[
    "before_bundle",
    "search_history",
    "start_search_history",
    "session_tabs",
    "session_panes",
    "session_tab_marks",
    "session_tab_used",
    "session_active",
    "saved_sessions",
    "dialog_folders",
    "dialog_last_folders",
    "dock_weather_city",
    // (whether this PC's location may be read is a yes given on this PC)
    "dock_weather_location",
    // (a calendar feed's address often carries the account's private token: it must not travel in a file meant to be shared)
    "dock_calendar_url",
    "ferry_name",
    "ferry_inbox",
    // (where the HyperDownload add-on saves what browsers hand it: a file must not send later downloads somewhere else)
    "hd_downloads",
    "recent_cleared_ms",
    "recent_hidden",
    "recent_removed",
    "window",
    "archive_window_size",
    // (an update put off on this PC)
    "dismissed_update",
    // (Settings' own memory: what was changed on this PC and where Settings stood, design 6.8)
    "settings_recent",
    "settings_page",
];

/// The keys of [`PROGRAM_KEYS`] whose value in `imported` is another than in `current` (missing counts as empty), and those of
/// [`FOLDER_KEYS`] that bring an address on another computer, and the update channel when the file's takes more test builds.
pub fn changed_programs(imported: &toml::Table, current: &toml::Table) -> Vec<&'static str> {
    let programs = PROGRAM_KEYS.iter().copied().filter(|k| imported.get(*k).is_some_and(|v| Some(v) != current.get(*k)));
    let folders = FOLDER_KEYS.iter().copied().filter(|k| {
        let of = |t: &toml::Table| t.get(*k).map(network_addresses).unwrap_or_default();
        let ours = of(current);
        of(imported).iter().any(|a| !ours.contains(a))
    });
    let channel = |t: &toml::Table| crate::settings::Settings::update_choices(t).1;
    let tests = (channel(imported) as u8 > channel(current) as u8).then_some(CHANNEL_KEY);
    programs.chain(folders).chain(tests).collect()
}

/// The texts in `v` that name a place on another computer (`\\server\share`, with either slash).
fn network_addresses(v: &toml::Value) -> Vec<String> {
    match v {
        toml::Value::String(s) => {
            let slash = |c: Option<char>| matches!(c, Some('\\' | '/'));
            let mut c = s.trim_start().chars();
            if slash(c.next()) && slash(c.next()) { vec![s.to_lowercase()] } else { Vec::new() }
        }
        toml::Value::Array(a) => a.iter().flat_map(network_addresses).collect(),
        toml::Value::Table(t) => t.values().flat_map(network_addresses).collect(),
        _ => Vec::new(),
    }
}
const PROFILE_VAR: &str = "%USERPROFILE%";

/// `value` with a leading `profile` (any letter case, followed by the end or a separator) written as `%USERPROFILE%`.
fn to_portable(value: &str, profile: &str) -> String {
    let p = profile.trim_end_matches(['\\', '/']);
    if p.is_empty() || value.len() < p.len() || !value.is_char_boundary(p.len()) {
        return value.to_string();
    }
    let (head, rest) = value.split_at(p.len());
    if head.eq_ignore_ascii_case(p) && (rest.is_empty() || rest.starts_with(['\\', '/'])) { format!("{PROFILE_VAR}{rest}") } else { value.to_string() }
}

/// `value` with a leading `%USERPROFILE%` (any letter case) replaced by `profile`.
fn from_portable(value: &str, profile: &str) -> String {
    let n = PROFILE_VAR.len();
    // (the variable as a whole path part: "%USERPROFILE%x" is no profile path)
    if value.len() >= n && value.is_char_boundary(n) && value[..n].eq_ignore_ascii_case(PROFILE_VAR) && (value.len() == n || value[n..].starts_with(['\\', '/'])) {
        format!("{}{}", profile.trim_end_matches(['\\', '/']), &value[n..])
    } else {
        value.to_string()
    }
}

/// Every string in `v`, at any depth, passed through `f`.
fn map_strings(v: &mut toml::Value, f: &dyn Fn(&str) -> String) {
    match v {
        toml::Value::String(s) => *s = f(s),
        toml::Value::Array(a) => a.iter_mut().for_each(|x| map_strings(x, f)),
        toml::Value::Table(t) => t.iter_mut().for_each(|(_, x)| map_strings(x, f)),
        _ => {}
    }
}

/// The text of an exported settings file: the settings with the profile's paths made portable, and the Open / Save dialog choice.
pub fn export_text(settings: &toml::Table, dialogs_on: bool, profile: &str) -> Result<String, toml::ser::Error> {
    let mut t = settings.clone();
    for k in PRIVATE_KEYS {
        t.remove(*k);
    }
    let mut v = toml::Value::Table(t);
    map_strings(&mut v, &|s| to_portable(s, profile));
    let toml::Value::Table(mut t) = v else { unreachable!() };
    t.insert(DIALOGS_KEY.into(), toml::Value::Boolean(dialogs_on));
    toml::to_string_pretty(&t)
}

/// An exported file read back: the settings text with this PC's profile put in, and the Open / Save dialog choice when the file has
/// one (files exported before 1.0.5 do not).
pub fn import_text(text: &str, profile: &str) -> Result<(String, Option<bool>), String> {
    let mut t: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
    let dialogs = t.remove(DIALOGS_KEY).and_then(|v| v.as_bool());
    for k in PRIVATE_KEYS {
        t.remove(*k);
    }
    let mut v = toml::Value::Table(t);
    map_strings(&mut v, &|s| from_portable(s, profile));
    // (a file that cannot be written back is an error the user hears about and not an empty text that imports as defaults: issue 2635)
    Ok((toml::to_string(&v).map_err(|e| e.to_string())?, dialogs))
}

/// This PC's profile folder (`%USERPROFILE%`, `$HOME` on Linux and macOS), or nothing to replace when it is not set.
pub fn profile() -> String {
    std::env::var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).unwrap_or_default()
}

/// Puts an imported settings text in place. `take_programs` false keeps this PC's programs ([`PROGRAM_KEYS`]) and leaves the Open /
/// Save dialogs off when they are off. This PC's window, session and private things always stay.
///
/// [`PROGRAM_KEYS`]: crate::settings_transfer::PROGRAM_KEYS
/// False when the text could not be read as settings at all so the caller can say so instead of leaving the old settings in
/// place without a word (issue 2635).
pub fn apply_import(text: String, dialogs: Option<bool>, take_programs: bool, cx: &mut gpui::App) -> bool {
    let classes = rf_win::dialog_reg::CLASSES;
    // the file's Open / Save dialog choice, when it has one (issue 432); switching them on only when the programs were taken
    if let Some(want) = dialogs
        && want != rf_win::dialog_reg::is_enabled(classes)
        && (!want || take_programs)
    {
        let r = crate::set_file_dialogs(want);
        if let Err(e) = r {
            log::warn!("import: Open / Save dialogs: {e:#}");
        }
        crate::FILE_DIALOGS.store(rf_win::dialog_reg::is_enabled(classes), std::sync::atomic::Ordering::Relaxed);
    }
    match crate::settings::Settings::parse_lenient_pub(&text) {
        Err(e) => {
            log::warn!("import settings: the file could not be read as settings: {e}");
            false
        }
        Ok(new) => {
            crate::settings::update(cx, |s| {
                let old = s.clone();
                *s = new;
                // this machine's window placement, session and private things
                s.window = old.window;
                s.archive_window_size = old.archive_window_size;
                s.session_tabs = old.session_tabs.clone();
                s.session_panes = old.session_panes.clone();
                s.session_tab_marks = old.session_tab_marks.clone();
                s.session_tab_used = old.session_tab_used.clone();
                s.session_active = old.session_active;
                s.saved_sessions = old.saved_sessions.clone();
                s.search_history = old.search_history.clone();
                s.start_search_history = old.start_search_history.clone();
                s.dialog_folders = old.dialog_folders.clone();
                s.dialog_last_folders = old.dialog_last_folders.clone();
                s.dock_weather_city = old.dock_weather_city.clone();
                s.dock_weather_location = old.dock_weather_location;
                s.dock_calendar_url = old.dock_calendar_url.clone();
                s.ferry_name = old.ferry_name.clone();
                s.ferry_inbox = old.ferry_inbox.clone();
                s.hd_downloads = old.hd_downloads.clone();
                s.recent_cleared_ms = old.recent_cleared_ms;
                s.recent_removed = old.recent_removed.clone();
                s.dismissed_update = old.dismissed_update.clone();
                s.settings_recent = old.settings_recent.clone();
                s.settings_page = old.settings_page.clone();
s.recent_hidden = old.recent_hidden.clone();
                if !take_programs {
                    s.git_path = old.git_path.clone();
                    s.ide_path = old.ide_path.clone();
                    s.terminal_path = old.terminal_path.clone();
                    // (the profile goes with its terminal)
                    s.terminal_profile = old.terminal_profile.clone();
                    s.terminal_arguments = old.terminal_arguments.clone();
                    s.text_editor_path = old.text_editor_path.clone();
                    s.docx_template = old.docx_template.clone();
                    s.quicklook_path = old.quicklook_path.clone();
                    s.open_rules = old.open_rules.clone();
                    s.toolbar_commands = old.toolbar_commands.clone();
                    s.app_icon = old.app_icon.clone();
                    s.theme_folder = old.theme_folder.clone();
                    s.before_bundle = old.before_bundle.clone();
                    s.background_image = old.background_image.clone();
                    s.dock_start_icon = old.dock_start_icon.clone();
                    s.dock_task_manager_program = old.dock_task_manager_program.clone();
                    s.ferry_enabled = old.ferry_enabled;
                    s.ferry_visibility = old.ferry_visibility;
                    s.ferry_auto_accept_trusted = old.ferry_auto_accept_trusted;
                    s.state_api = old.state_api;
                    s.pinned = old.pinned.clone();
                    s.startup_pages = old.startup_pages.clone();
                    s.new_tab_folder = old.new_tab_folder.clone();
                    s.folder_aliases = old.folder_aliases.clone();
                    s.drive_places = old.drive_places.clone();
                    s.sidebar_groups = old.sidebar_groups.clone();
                    s.projects = old.projects.clone();
                    s.projects_outside_pinned = old.projects_outside_pinned.clone();
                    s.projects_outside_groups = old.projects_outside_groups.clone();
                    // (which of these projects the pinned folders belong to)
                    s.project_open = old.project_open.clone();
                    s.index_let_in = old.index_let_in.clone();
                    s.index_drives = old.index_drives.clone();
                    s.beta_updates = old.beta_updates;
                }
            });
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_are_found_and_private_things_neither_leave_nor_arrive() {
        let current: toml::Table = toml::from_str("git_path = \"\"\nterminal_path = \"wt.exe\"\n").unwrap();
        let imported: toml::Table = toml::from_str("git_path = \"\\\\\\\\host\\\\x.exe\"\nterminal_path = \"wt.exe\"\nshow_hidden = true\n").unwrap();
        assert_eq!(changed_programs(&imported, &current), ["git_path"]);
        let mut s = toml::Table::new();
        s.insert("search_history".into(), toml::Value::Array(vec!["secret".into()]));
        s.insert("start_search_history".into(), toml::Value::Array(vec!["secret-start".into()]));
        s.insert("recent_hidden".into(), toml::Value::Array(vec!["secret-path".into()]));
        s.insert("show_hidden".into(), true.into());
        let text = export_text(&s, false, r"C:\Users\Me").unwrap();
        assert!(!text.contains("secret") && !text.contains("secret-path") && text.contains("show_hidden"));
        let (back, _) = import_text("search_history = [\"theirs\"]\nrecent_hidden = [\"theirs-path\"]\nshow_hidden = true\n", r"C:\Users\Me").unwrap();
        assert!(!back.contains("theirs") && !back.contains("theirs-path"));
        assert_eq!(from_portable("%USERPROFILE%x", r"C:\Users\Me"), "%USERPROFILE%x", "only as a whole path part");
        assert_eq!(from_portable(r"%USERPROFILE%\Docs", r"C:\Users\Me"), r"C:\Users\Me\Docs");
    }

    #[test]
    fn every_private_setting_is_kept_from_this_pc_on_import() {
        // a key left out of the file arrives as its default: without this line the import emptied it (the calendar feed did)
        let src = include_str!("settings_transfer.rs");
        for k in PRIVATE_KEYS {
            let kept = [format!("s.{k} = old.{k}.clone();"), format!("s.{k} = old.{k};")];
            assert!(kept.iter().any(|l| src.contains(l.as_str())), "{k} is not kept from this PC on import");
        }
    }

    /// The second private report (2026-12-15): settings of the kind the question is for were added and not listed, so the file set
    /// them even after "Keep mine". Every listed key has to be kept when the programs are not taken.
    #[test]
    fn every_program_setting_is_kept_from_this_pc_when_the_programs_are_not_taken() {
        let src = include_str!("settings_transfer.rs");
        for k in PROGRAM_KEYS.iter().chain(FOLDER_KEYS).chain(&[CHANNEL_KEY, "project_open"]) {
            let kept = [format!("s.{k} = old.{k}.clone();"), format!("s.{k} = old.{k};")];
            assert!(kept.iter().any(|l| src.contains(l.as_str())), "{k} is not kept from this PC when the programs are not taken");
        }
        for k in ["background_image", "dock_start_icon", "dock_task_manager_program", "ferry_enabled", "ferry_visibility", "ferry_auto_accept_trusted"] {
            assert!(PROGRAM_KEYS.contains(&k), "{k}");
        }
        assert!(PRIVATE_KEYS.contains(&"hd_downloads"));
        // and the question is asked for them
        let current: toml::Table = toml::from_str("ferry_enabled = false").unwrap();
        let imported: toml::Table = toml::from_str(
            r"ferry_enabled = true
background_image = '\\host\share\a.png'
show_hidden = true",
        )
        .unwrap();
        assert_eq!(changed_programs(&imported, &current), ["background_image", "ferry_enabled"]);
        // the download folder neither leaves nor arrives
        let (back, _) = import_text(
            r"hd_downloads = 'C:\Users\Me\AppData\Startup'
show_hidden = true",
            r"C:\Users\Me",
        )
        .unwrap();
        assert!(!back.contains("Startup"));
    }

    #[test]
    fn a_folder_on_another_computer_is_asked_about_unless_this_pc_has_it() {
        let current: toml::Table = toml::from_str(r"pinned = ['\\nas\films', 'C:\Work']").unwrap();
        let asks = |text: &str| changed_programs(&toml::from_str(text).unwrap(), &current);
        assert!(asks(r"pinned = ['D:\Other', '\\NAS\films']").is_empty(), "nothing new on another computer");
        assert_eq!(asks(r"pinned = ['\\elsewhere\x']"), ["pinned"]);
        assert_eq!(asks(r"new_tab_folder = '//elsewhere/x'"), ["new_tab_folder"]);
        assert_eq!(asks("[folder_aliases]\nx = '\\\\elsewhere\\x'"), ["folder_aliases"]);
        // (folders below a project or a sidebar group, and beside the drives, are opened and looked at just as the pinned ones)
        assert_eq!(asks("[[projects]]\nname = 'a'\npinned = ['\\\\elsewhere\\x']"), ["projects"]);
        assert_eq!(asks("[[projects]]\nname = 'a'\n[[projects.groups]]\nname = 'g'\nfolders = ['\\\\elsewhere\\x']"), ["projects"]);
        assert_eq!(asks("[[sidebar_groups]]\nname = 'g'\nfolders = ['\\\\elsewhere\\x']"), ["sidebar_groups"]);
        assert_eq!(asks("drive_places = ['//elsewhere/x']"), ["drive_places"]);
        assert!(asks("[[projects]]\nname = 'a'\npinned = ['D:\\Work']").is_empty());
    }

    #[test]
    fn a_file_never_moves_this_pc_to_test_builds_without_asking() {
        let t = |s: &str| toml::from_str::<toml::Table>(s).unwrap();
        for (file, here, asks) in [
            ("beta_updates = 'nightly'", "", true),
            ("update_channel = 'nightly'", "beta_updates = true", true),
            ("beta_updates = true", "beta_updates = false", true),
            ("beta_updates = 'canary'", "beta_updates = true", false),
            ("beta_updates = false", "beta_updates = 'nightly'", false),
            ("theme = 'dark'", "beta_updates = true", false),
        ] {
            assert_eq!(changed_programs(&t(file), &t(here)) == [CHANNEL_KEY], asks, "{file} over {here:?}");
        }
    }

    #[test]
    fn the_calendar_feed_address_neither_leaves_nor_arrives() {
        let mut s = toml::Table::new();
        s.insert("dock_calendar_url".into(), "https://calendar.example/private-token/basic.ics".into());
        let text = export_text(&s, false, r"C:\Users\Me").unwrap();
        assert!(!text.contains("private-token"));
        let (back, _) = import_text("dock_calendar_url = \"https://x.example/t.ics\"\n", r"C:\Users\Me").unwrap();
        assert!(!back.contains("x.example"));
    }

    #[test]
    fn other_terminal_arguments_require_import_confirmation() {
        let imported: toml::Table = toml::from_str("terminal_arguments = '-d . some-program'").unwrap();
        assert_eq!(changed_programs(&imported, &toml::Table::new()), ["terminal_arguments"]);
        let current = toml::Table::try_from(crate::settings::Settings::default()).unwrap();
        assert_eq!(changed_programs(&imported, &current), ["terminal_arguments"]);
        // "Keep mine" keeps them
        assert!(include_str!("settings_transfer.rs").lines().any(|l| l.trim() == "s.terminal_arguments = old.terminal_arguments.clone();"));
    }

    #[test]
    fn a_different_quicklook_executable_requires_import_confirmation() {
        let current = toml::Table::new();
        let imported: toml::Table = toml::from_str(r"quicklook_path = 'C:\Portable\QuickLook\QuickLook.exe'").unwrap();
        assert_eq!(changed_programs(&imported, &current), ["quicklook_path"]);
    }

    #[test]
    fn a_home_folder_of_linux_travels_too() {
        for (here, there) in [("/home/me/Downloads", "/home/you/Downloads"), ("/home/me", "/home/you"), ("/home/me2/x", "/home/me2/x"), ("/srv", "/srv")] {
            assert_eq!(from_portable(&to_portable(here, "/home/me"), "/home/you/"), there);
        }
        #[cfg(unix)]
        assert_eq!(profile(), std::env::var("HOME").unwrap());
    }

    #[test]
    fn profile_paths_travel_as_the_variable_and_come_back_as_this_pcs() {
        let mut t = toml::Table::new();
        t.insert(
            "pinned".into(),
            toml::Value::Array(vec![
                r"C:\Users\Myself\Downloads".into(),
                r"c:\users\myself".into(),
                r"C:\Users\Myselfie\Desktop".into(),
                r"D:\Work".into(),
            ]),
        );
        t.insert("theme".into(), "dark".into());
        let text = export_text(&t, false, r"C:\Users\Myself").unwrap();
        assert!(text.contains(r"%USERPROFILE%\Downloads"), "{text}");
        assert!(text.contains(r"C:\Users\Myselfie\Desktop"), "another user's folder is not the profile");
        assert!(text.contains(r"D:\Work"));
        assert!(text.contains("open_save_dialogs = false"));
        let (back, dialogs) = import_text(&text, r"C:\Users\Other\").unwrap();
        assert_eq!(dialogs, Some(false));
        let t: toml::Table = toml::from_str(&back).unwrap();
        let pinned: Vec<&str> = t["pinned"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
        assert_eq!(pinned, [r"C:\Users\Other\Downloads", r"C:\Users\Other", r"C:\Users\Myselfie\Desktop", r"D:\Work"]);
        assert!(!t.contains_key(DIALOGS_KEY), "not a setting of the file");
    }

    #[test]
    fn a_file_that_is_not_toml_is_an_error_not_an_empty_import() {
        // issue 2635: the caller tells the user instead of the import ending without a word
        assert!(import_text("theme = ", r"C:\Users\x").is_err());
    }

    #[test]
    fn an_older_export_has_no_dialog_choice() {
        let (_, dialogs) = import_text("theme = \"dark\"", r"C:\Users\x").unwrap();
        assert_eq!(dialogs, None);
    }
}
